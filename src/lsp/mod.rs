//! `prom lsp`: a Language Server Protocol server over stdio.
//!
//! The protocol is spoken in prom (`selfhost/lsp_server.prom`, spec/typed.md
//! §6.98): it reads the editor's messages from standard input (their
//! `Content-Length` headers and JSON bodies), answers on standard output,
//! waits for the editor to pause after an edit, and tells the editor the
//! problems that changed. What a message asks is answered here, on a
//! thread of the host's ([`Host`]): the open files, their projects and
//! what was last found of them.
//!
//! Every open `.prom` file is checked as part of its project, with the
//! editor's unsaved text in place of the file on disk. Without `prom.toml`
//! the lone-file rule of spec §2.1 applies: a file is reported on together
//! with the modules it uses, not with the whole folder.
//!
//! The front end written in prom does the reading and checking
//! ([`analyze_selfhost`]): diagnostics come from the prom checker, the
//! same as `prom check` prints, and trees from the prom parser. Go to
//! definition, hover, document symbols and completion are worked out in
//! prom too (`selfhost/lsp.prom`, run by [`answers`]), on the trees and
//! tokens of the last check. This module keeps what is loaded and checked
//! (which the project loader and the front end's session do in Rust),
//! and turns byte offsets into the editor's lines and UTF-16 columns and
//! back ([`pos`]). The setting `"selfhost"` in the client's
//! `initializationOptions`, which once chose the Rust front end with
//! `false`, is ignored.

pub mod answers;
pub mod pos;

use crate::cache::ParseCache;
use crate::diag::{self, Severity};
use crate::project::{self, CONFIG_FILE, Project};
use crate::selfhost::{self, Session};
use crate::span::FileId;
use crate::value::{Channel, Received, Value};
use answers::Target;
use pos::{LineIndex, Position, Range};
use serde_json::{Value as Json, json};
use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Serves the editor on stdin and stdout until it says `exit`, or stdin
/// ends; the exit code (1 when the messages were not as the protocol
/// says, which `selfhost/lsp_server.prom` has said on stderr).
pub fn run() -> Result<u8, String> {
    // What the server written in prom asks, answered one at a time.
    let asks = Channel::new(None);
    let host_asks = asks.clone();
    let host = selfhost::spawn_large("prom-lsp-host", move || {
        Host::default().answer_all(&host_asks)
    })
    .map_err(|e| format!("cannot start a thread: {e}"))?;
    let given = selfhost::record(vec![
        ("name", Value::text("prom")),
        ("version", Value::text(env!("CARGO_PKG_VERSION"))),
    ]);
    let served = selfhost::lsp_server_run(
        "serve",
        vec![("given", given), ("asks", Value::Channel(asks.clone()))],
    );
    asks.close();
    let _ = host.join();
    match served? {
        Value::Int(code) => Ok(u8::try_from(code).unwrap_or(1)),
        _ => Ok(1),
    }
}

/// The host of the server written in prom: what it keeps, and what it
/// answers each question with (`lsp_server.asked`, `lsp_server.answered`).
#[derive(Default)]
struct Host {
    server: Server,
}

/// What the host answers.
#[derive(Default)]
struct Answered {
    dirty: bool,
    checked: Option<Vec<Published>>,
    /// A request's answer; `null` when there is none.
    result: Json,
}

impl Host {
    /// Answers each question until the channel is closed.
    fn answer_all(&mut self, asks: &Channel) {
        loop {
            // With a time limit, so that the run's watch does not count the
            // host as waiting for one of its tasks.
            let asked = match asks.receive("prom lsp", Some(Duration::from_secs(3600))) {
                Ok(Received::Value(v)) => v,
                Ok(Received::TimedOut) => continue,
                Ok(Received::Closed) | Err(_) => return,
            };
            let Value::Record(r) = &asked else { continue };
            let text = |name: &str| match r.get(name) {
                Some(Value::Text(t)) => t.as_str().to_string(),
                _ => String::new(),
            };
            let int = |name: &str| match r.get(name) {
                Some(Value::Int(n)) => *n,
                _ => 0,
            };
            let Some(Value::Channel(back)) = r.get("back") else {
                continue;
            };
            let what = text("what");
            if what == "stop" {
                stop(int("line"));
            }
            let uri = text("uri");
            let s = &mut self.server;
            let answered = match what.as_str() {
                "open" => Answered {
                    checked: s.open(&uri, text("body")),
                    ..Default::default()
                },
                "change" => Answered {
                    dirty: s.change(&uri, text("body")),
                    ..Default::default()
                },
                "save" => Answered {
                    dirty: s.save(&uri),
                    ..Default::default()
                },
                "close" => Answered {
                    dirty: s.close(&uri),
                    ..Default::default()
                },
                "check" => Answered {
                    checked: Some(s.recheck()),
                    ..Default::default()
                },
                _ => {
                    let at = Position::new(int("line") as u32, int("character") as u32);
                    let answer = catch_unwind(AssertUnwindSafe(|| s.answer(&what, &uri, at)));
                    Answered {
                        result: answer.unwrap_or_default(),
                        ..Default::default()
                    }
                }
            };
            let _ = back.send(answered.value(), "prom lsp");
        }
    }
}

/// Ends the process with exit code `code` at once: the server written in
/// prom stops while its reader still waits for input, which cannot be
/// stopped from prom yet. What is kept for the next command is kept
/// first, as when a command ends.
fn stop(code: i64) -> ! {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    selfhost::wait_for_native_code();
    crate::cache::gc::finish();
    std::process::exit(i32::try_from(code).unwrap_or(1))
}

impl Answered {
    /// As `selfhost/lsp_server.prom` takes it (`lsp_server.answered`).
    fn value(&self) -> Value {
        selfhost::record(vec![
            ("dirty", Value::Bool(self.dirty)),
            ("checked", Value::Bool(self.checked.is_some())),
            (
                "published",
                Value::list(
                    self.checked
                        .iter()
                        .flatten()
                        .map(Published::value)
                        .collect(),
                ),
            ),
            ("result", Value::text(self.result.to_string())),
        ])
    }
}

/// The problems of a file after a check (`lsp_server.published`).
#[derive(Debug, Clone, PartialEq)]
pub struct Published {
    pub uri: String,
    pub diagnostics: Vec<Problem>,
}

/// A problem as the editor shows it (`lsp_server.diagnostic`).
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    pub range: Range,
    /// 1 for an error, 2 for a warning.
    pub severity: i64,
    pub code: String,
    pub message: String,
}

impl Published {
    /// As `selfhost/lsp_server.prom` takes it (`lsp_server.published`).
    fn value(&self) -> Value {
        let diagnostics: Vec<Json> = self.diagnostics.iter().map(Problem::json).collect();
        selfhost::record(vec![
            ("uri", Value::text(self.uri.as_str())),
            (
                "diagnostics",
                Value::text(Json::from(diagnostics).to_string()),
            ),
        ])
    }
}

impl Problem {
    /// The protocol's `Diagnostic`, as `lsp-types` wrote it.
    pub fn json(&self) -> Json {
        json!({
            "range": self.range.json(),
            "severity": self.severity,
            "code": self.code,
            "source": "prom",
            "message": self.message,
        })
    }
}

/// An open editor buffer.
struct Doc {
    uri: String,
    text: String,
}

/// How a file's project is loaded: from the folder with `prom.toml`, or
/// as a lone file (spec §2.1).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    Root(PathBuf),
    Lone(PathBuf),
}

/// A checked project.
pub struct Analysis {
    pub project: Project,
    /// Problems to report, already limited to the files in focus.
    pub diags: Vec<diag::Diagnostic>,
    /// The modules reported on; `None`: all of them.
    pub focus: Option<HashSet<usize>>,
    /// What the prom parser read of each module (`parser.file_read`), in
    /// order.
    pub reads: Vec<Value>,
    /// The project as `selfhost/lsp.prom` takes it ([`answers::workspace`]).
    workspace: Value,
    /// Where the lines of each module start, worked out when first needed.
    starts: Vec<std::sync::OnceLock<Vec<usize>>>,
}

impl Analysis {
    /// The index of the lines of module `m`.
    pub fn line_index(&self, m: usize) -> LineIndex<'_> {
        let text = self
            .project
            .sources
            .get(self.project.modules[m].file)
            .text();
        let starts = self.starts[m].get_or_init(|| pos::line_starts(text));
        LineIndex::with_starts(text, starts)
    }
}

/// The modules a project's checker reported on, from the summary of its
/// document; `None`: all of them (a project with `prom.toml`, or a folder).
fn focus_of(project: &Project, doc: &serde_json::Value) -> Option<HashSet<usize>> {
    if project.has_config || project.entry.is_none() {
        return None;
    }
    let names: HashSet<&str> = doc["modules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["name"].as_str())
        .collect();
    Some(
        (0..project.modules.len())
            .filter(|&i| names.contains(project.modules[i].rel.as_str()))
            .collect(),
    )
}

/// Load and check a project, reading `overlay` before the disk: the prom
/// lexer and parser read every file and the prom checker checks the
/// project. `session` keeps what the prom parser gave for each text, so
/// only the files that changed are read again. The checker still runs on
/// the whole project: a change to one file can change what every other
/// file means (names are looked up across the project, spec §2.3). The
/// problems are the ones `prom check` prints.
pub fn analyze_selfhost(
    target: &Path,
    overlay: &dyn Fn(&Path) -> Option<String>,
    session: &mut Session,
) -> Result<Analysis, String> {
    // The files are loaded, not read: no Rust lexer or parser runs.
    let (project, earlier) = project::load_cached(target, overlay, &ParseCache::unread());
    analysis_of(project, &earlier, session)
}

/// Check a loaded project ([`analyze_selfhost`]); `earlier` are the
/// problems found while loading it.
pub fn analysis_of(
    project: Project,
    earlier: &[diag::Diagnostic],
    session: &mut Session,
) -> Result<Analysis, String> {
    let root = project.root.display().to_string();
    let mut checked = || {
        let (report, reads) = session.check_reading(&project, earlier, &root, true)?;
        let doc = report.to_json();
        let workspace = answers::workspace(&project, &reads)?;
        Ok::<_, String>((doc, reads, workspace))
    };
    let (doc, reads, workspace) = match selfhost::on_large_stack_now() {
        true => checked(),
        false => selfhost::on_large_stack(checked),
    }?;
    let mut diags = selfhost::diagnostics(&project, &doc);
    diags.sort_by_key(|d| (d.span.file, d.span.start));
    let focus = focus_of(&project, &doc);
    let starts = project.modules.iter().map(|_| Default::default()).collect();
    Ok(Analysis {
        project,
        diags,
        focus,
        reads,
        workspace,
        starts,
    })
}

#[derive(Default)]
struct Server {
    docs: HashMap<PathBuf, Doc>,
    analyses: HashMap<Key, Analysis>,
    doc_key: HashMap<PathBuf, Key>,
    /// What the prom parser gave for the files read by the last check.
    session: Session,
    /// The path of each open file, by its URI.
    paths: HashMap<String, PathBuf>,
}

impl Server {
    /// A file opened: kept, and checked at once, not after a pause, with
    /// every project with an open file (what each file's problems are
    /// now); `None` when the URI is not a file's.
    fn open(&mut self, uri: &str, text: String) -> Option<Vec<Published>> {
        let path = uri_to_path(uri).map(|p| canonical(&p))?;
        self.paths.insert(uri.to_string(), path.clone());
        let uri = uri.to_string();
        self.docs.insert(path, Doc { uri, text });
        Some(self.recheck())
    }

    /// An open file changed: whether it is to be checked again.
    fn change(&mut self, uri: &str, text: String) -> bool {
        let Some(path) = uri_to_path(uri).map(|p| canonical(&p)) else {
            return false;
        };
        match self.docs.get_mut(&path) {
            Some(doc) => {
                doc.text = text;
                true
            }
            None => false,
        }
    }

    /// A file saved: whether it is to be checked again.
    fn save(&mut self, uri: &str) -> bool {
        uri_to_path(uri).is_some()
    }

    /// A file closed: whether the rest are to be checked again.
    fn close(&mut self, uri: &str) -> bool {
        let Some(path) = uri_to_path(uri).map(|p| canonical(&p)) else {
            return false;
        };
        self.paths.remove(uri);
        self.docs.remove(&path);
        true
    }

    fn key_for(&self, path: &Path) -> Key {
        let dir = path.parent().unwrap_or(Path::new("."));
        for d in dir.ancestors() {
            let config = d.join(CONFIG_FILE);
            if config.is_file() || self.docs.contains_key(&config) {
                return Key::Root(d.to_path_buf());
            }
        }
        Key::Lone(path.to_path_buf())
    }

    fn uri_for(&self, path: &Path) -> String {
        match self.docs.get(path) {
            Some(d) => d.uri.clone(),
            None => path_to_uri(path),
        }
    }

    /// Check every project with an open `.prom` file again: the problems
    /// of every file reported on, by URI.
    fn recheck(&mut self) -> Vec<Published> {
        let mut keys: Vec<(PathBuf, Key)> = self
            .docs
            .keys()
            .filter(|p| p.extension().is_some_and(|e| e == "prom"))
            .map(|p| (p.clone(), self.key_for(p)))
            .collect();
        keys.sort_by(|a, b| a.0.cmp(&b.0));
        self.doc_key = keys.iter().cloned().collect();

        let wanted: HashSet<&Key> = keys.iter().map(|(_, k)| k).collect();
        let mut analyses = HashMap::new();
        for key in wanted {
            let target = match key {
                Key::Root(d) | Key::Lone(d) => d,
            };
            let docs = &self.docs;
            let overlay = |p: &Path| docs.get(p).map(|d| d.text.clone());
            let session = &mut self.session;
            let checked = catch_unwind(AssertUnwindSafe(|| {
                analyze_selfhost(target, &overlay, session)
            }));
            match checked {
                Ok(Ok(a)) => {
                    analyses.insert(key.clone(), a);
                }
                failed => {
                    match failed {
                        Ok(Err(e)) => eprintln!(
                            "prom lsp: the front end written in prom failed on {}: {e}",
                            target.display()
                        ),
                        _ => eprintln!("prom lsp: checking {} failed", target.display()),
                    }
                    if let Some(old) = self.analyses.remove(key) {
                        analyses.insert(key.clone(), old);
                    }
                }
            }
        }
        self.analyses = analyses;
        // Keep only what was read of the files as they are now.
        let texts: HashSet<&str> = self
            .analyses
            .values()
            .flat_map(|a| a.project.sources.files().map(|(_, f)| f.text()))
            .collect();
        self.session.retain(|source| texts.contains(source));
        self.published()
    }

    /// The problems of every file reported on, by URI, in the order of
    /// their URIs.
    fn published(&self) -> Vec<Published> {
        // Which analysis reports on each file. A lone file's own check wins.
        let mut owner: HashMap<PathBuf, &Key> = HashMap::new();
        let mut order: Vec<&Key> = self.analyses.keys().collect();
        order.sort_by_key(|k| format!("{k:?}"));
        for key in &order {
            let a = &self.analyses[*key];
            for path in reported_files(a) {
                if *key == &Key::Lone(path.clone()) {
                    owner.insert(path, key);
                } else {
                    owner.entry(path).or_insert(key);
                }
            }
        }

        let mut new: HashMap<String, Vec<Problem>> = HashMap::new();
        for path in owner.keys() {
            new.entry(self.uri_for(path)).or_default();
        }
        for key in &order {
            let a = &self.analyses[*key];
            let sources = &a.project.sources;
            let mut index_cache: HashMap<FileId, LineIndex> = HashMap::new();
            // Problems with no file go to the first open file of the project.
            let fallback = self
                .doc_key
                .iter()
                .filter(|(_, k)| k == key)
                .map(|(p, _)| p.clone())
                .min();
            for d in &a.diags {
                let (path, range) = if d.span.file.0 == u32::MAX {
                    let Some(p) = fallback.clone() else { continue };
                    (p, Range::default())
                } else {
                    let file = sources.get(d.span.file);
                    let ix = index_cache
                        .entry(d.span.file)
                        .or_insert_with(|| LineIndex::new(file.text()));
                    (
                        file.path.clone(),
                        ix.range(d.span.start as usize, d.span.end as usize),
                    )
                };
                if owner.get(&path).is_some_and(|o| o != key) {
                    continue;
                }
                new.entry(self.uri_for(&path))
                    .or_default()
                    .push(problem(d, range));
            }
        }
        let mut out: Vec<Published> = new
            .into_iter()
            .map(|(uri, diagnostics)| Published { uri, diagnostics })
            .collect();
        out.sort_by(|a, b| a.uri.cmp(&b.uri));
        out
    }

    /// The answer to a request (`definition`, `hover`, `symbols` or
    /// `completion`) at a position of a file.
    fn answer(&self, what: &str, uri: &str, pos: Position) -> Json {
        let Some(at) = self.at(uri, pos) else {
            return Json::Null;
        };
        let a = at.analysis;
        // What `selfhost/lsp.prom` could not answer (never, but for a bug)
        // is answered with nothing.
        let failed = |e: String| {
            eprintln!("prom lsp: {} failed: {e}", method_of(what));
            Json::Null
        };
        match what {
            "definition" => {
                let target = match answers::definition(a, at.module, at.offset) {
                    Ok(Some(t)) => t,
                    Ok(None) => return Json::Null,
                    Err(e) => return failed(e),
                };
                let (uri, range) = match target {
                    Target::Place { module, start, end } => {
                        let file = a.project.sources.get(a.project.modules[module].file);
                        let li = a.line_index(module);
                        (self.uri_for(&file.path), li.range(start, end))
                    }
                    Target::File(path) => (self.uri_for(&canonical(&path)), Range::default()),
                };
                // The protocol's `Location`.
                json!({"uri": uri, "range": range.json()})
            }
            "hover" => match answers::hover(a, at.module, at.offset) {
                // The protocol's `Hover`, with markdown.
                Ok(Some((text, start, end))) => json!({
                    "contents": {"kind": "markdown", "value": text},
                    "range": at.ix.range(start, end).json(),
                }),
                Ok(None) => Json::Null,
                Err(e) => failed(e),
            },
            "symbols" => match answers::symbols(a, at.module, &at.ix) {
                Ok(symbols) => symbols.iter().map(answers::Symbol::json).collect(),
                Err(e) => failed(e),
            },
            "completion" => {
                let before = at.ix.line_before(at.offset);
                match answers::completion(a, at.module, at.offset, before) {
                    Ok(items) => items.iter().map(answers::Item::json).collect(),
                    Err(e) => failed(e),
                }
            }
            _ => Json::Null,
        }
    }

    /// The module and byte offset of a position in an open file.
    fn at(&self, uri: &str, pos: Position) -> Option<At<'_>> {
        // An open file's path is known; another's is found on the disk.
        let path = match self.paths.get(uri) {
            Some(p) => p.clone(),
            None => canonical(&uri_to_path(uri)?),
        };
        let a = self.analyses.get(self.doc_key.get(&path)?)?;
        let file = a.project.sources.find(&path)?;
        let module = a.project.modules.iter().position(|m| m.file == file)?;
        let ix = a.line_index(module);
        let offset = ix.offset(pos);
        Some(At {
            analysis: a,
            module,
            offset,
            ix,
        })
    }
}

/// The method of a request the host answers, for a message.
fn method_of(what: &str) -> &'static str {
    match what {
        "definition" => "textDocument/definition",
        "hover" => "textDocument/hover",
        "symbols" => "textDocument/documentSymbol",
        _ => "textDocument/completion",
    }
}

struct At<'a> {
    analysis: &'a Analysis,
    module: usize,
    offset: usize,
    ix: LineIndex<'a>,
}

/// The files an analysis reports on: the modules in focus and `prom.toml`.
fn reported_files(a: &Analysis) -> Vec<PathBuf> {
    let p = &a.project;
    let mut out: Vec<PathBuf> = p
        .modules
        .iter()
        .enumerate()
        .filter(|(i, _)| a.focus.as_ref().is_none_or(|f| f.contains(i)))
        .map(|(_, m)| m.path.clone())
        .collect();
    if p.has_config {
        out.push(p.root.join(CONFIG_FILE));
    }
    out
}

fn problem(d: &diag::Diagnostic, range: Range) -> Problem {
    let mut message = d.message.clone();
    if let Some(l) = &d.label {
        message.push_str(&format!("\n{l}"));
    }
    for n in &d.notes {
        message.push_str(&format!("\nnote: {n}"));
    }
    Problem {
        range,
        severity: match d.severity {
            Severity::Error => 1,
            Severity::Warning => 2,
        },
        code: d.code.to_string(),
        message,
    }
}

/// Whether `uri` is made of what RFC 3986 allows in a URI: unreserved
/// characters, `%` and two hex digits, the delimiters, at most one `#`,
/// and `[` `]` only around the host. The editor's URIs were read by
/// `lsp-types` (with `fluent-uri`) before prom 0.18, which turned away
/// one that is not a URI; this turns away the same ones, without reading
/// each part of the URI on its own.
fn valid_uri(uri: &str) -> bool {
    let bytes = uri.as_bytes();
    let authority_end = uri
        .strip_prefix("file://")
        .map(|rest| 7 + rest.find(['/', '?', '#']).unwrap_or(rest.len()))
        .unwrap_or(0);
    let mut fragment = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let ok = match b {
            b'%' => {
                let hex = |k: usize| bytes.get(k).is_some_and(u8::is_ascii_hexdigit);
                if !(hex(i + 1) && hex(i + 2)) {
                    return false;
                }
                i += 2;
                true
            }
            b'#' => !std::mem::replace(&mut fragment, true),
            b'[' | b']' => i < authority_end,
            _ => b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?".contains(&b),
        };
        if !ok {
            return false;
        }
        i += 1;
    }
    !uri.is_empty()
}

/// The path of a `file:` URI; `None` for another URI, or for a text that
/// is not one.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    if !valid_uri(uri) {
        return None;
    }
    let rest = uri.strip_prefix("file://")?;
    // `file://host/path`: only an empty host or `localhost` is local.
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let path = &rest[rest.find('/')?..];
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(out).ok()?;
    // `/C:/x` on Windows.
    if cfg!(windows) && path.len() > 2 && path.as_bytes()[2] == b':' {
        return Some(PathBuf::from(&path[1..]));
    }
    Some(PathBuf::from(path))
}

/// A `file:` URI for a path.
pub fn path_to_uri(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !s.starts_with('/') {
        out.push('/');
    }
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) || (b == b':' && cfg!(windows)) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The path the project loader will use for a file: symbolic links resolved,
/// even when the file itself does not exist yet.
fn canonical(path: &Path) -> PathBuf {
    if let Ok(p) = crate::project::canonicalize(path) {
        return p;
    }
    match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) => crate::project::canonicalize(dir)
            .map(|d| d.join(name))
            .unwrap_or_else(|_| path.to_path_buf()),
        _ => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests;
