//! `prom lsp`: a Language Server Protocol server over stdio.
//!
//! Every open `.prom` file is checked as part of its project, with the
//! editor's unsaved text in place of the file on disk. Without `prom.toml`
//! the lone-file rule of spec §2.1 applies: a file is reported on together
//! with the modules it uses, not with the whole folder.
//!
//! Diagnostics come from `check`, unchanged. Go to definition, hover,
//! document symbols and completion come from [`analysis`], which reads the
//! syntax tree of the last check.
//!
//! The front end written in prom does the reading and checking
//! ([`analyze_selfhost`], the default since spec/typed.md §6.55):
//! diagnostics come from the prom checker and trees from the prom parser.
//! `prom lsp --rust-frontend`, `PROM_FRONTEND=rust` or `"selfhost": false`
//! in the client's `initializationOptions` use the Rust lexer, parser and
//! checker instead ([`analyze_cached`]), kept for one release.

pub mod analysis;
pub mod pos;

use crate::cache::ParseCache;
use crate::check;
use crate::diag::{self, Severity};
use crate::project::{self, CONFIG_FILE, Project};
use crate::selfhost::{self, Session};
use crate::span::FileId;
use analysis::{Index, Target};
use lsp_server::{Connection, Message, Notification, Request, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, DidSaveTextDocument,
    Notification as _, PublishDiagnostics,
};
use lsp_types::request::{
    Completion, DocumentSymbolRequest, GotoDefinition, HoverRequest, Request as _,
};
use lsp_types::{
    CompletionResponse, DiagnosticSeverity, DocumentSymbolResponse, GotoDefinitionResponse, Hover,
    HoverContents, Location, NumberOrString, Position, PublishDiagnosticsParams, Range, Uri,
};
use pos::LineIndex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Duration;

macro_rules! to_json {
    ($v:expr) => {
        serde_json::to_value($v).map_err(|e| e.to_string())
    };
}

/// How long to wait after the last edit before checking again.
const DEBOUNCE: Duration = Duration::from_millis(80);

/// Run the server on stdin and stdout until the client says `exit`. The
/// front end written in prom reads and checks the files when `flag` says
/// so (`--selfhost`, or not: `--rust-frontend`), else when the client's
/// setting `"selfhost"` does, else when `standard` (the default front end,
/// `crate::cli::Front::standard`) is that one.
pub fn run(flag: Option<bool>, standard: bool) -> Result<(), String> {
    let (connection, io_threads) = Connection::stdio();
    serve(&connection, flag, standard).map_err(|e| e.to_string())?;
    drop(connection);
    io_threads.join().map_err(|e| e.to_string())
}

/// What the server can do. Written as JSON rather than with `lsp_types`,
/// which keeps the binary smaller.
fn capabilities() -> Value {
    json!({
        "textDocumentSync": {"openClose": true, "change": 1, "save": true},
        "definitionProvider": true,
        "hoverProvider": true,
        "documentSymbolProvider": true,
        "completionProvider": {"triggerCharacters": ["."]},
    })
}

fn serve(
    connection: &Connection,
    flag: Option<bool>,
    standard: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let init = json!({
        "capabilities": capabilities(),
        "serverInfo": {"name": "prom", "version": env!("CARGO_PKG_VERSION")},
    });
    let (id, params) = connection.initialize_start()?;
    connection.initialize_finish(id, init)?;

    // The setting `"selfhost"` in `initializationOptions`: `true` does what
    // `--selfhost` does, `false` what `--rust-frontend` does.
    let setting = params["initializationOptions"]["selfhost"].as_bool();
    let selfhost = flag.or(setting).unwrap_or(standard);
    let mut server = Server {
        cache: ParseCache::memory().rust(),
        selfhost: selfhost.then(Session::new),
        ..Server::default()
    };
    loop {
        let msg = if server.dirty {
            match connection.receiver.recv_timeout(DEBOUNCE) {
                Ok(m) => m,
                Err(crossbeam_timeout) if crossbeam_timeout.is_timeout() => {
                    send_all(connection, server.recheck())?;
                    continue;
                }
                Err(_) => return Ok(()),
            }
        } else {
            match connection.receiver.recv() {
                Ok(m) => m,
                Err(_) => return Ok(()),
            }
        };
        match msg {
            Message::Request(req) => {
                if connection.handle_shutdown(&req)? {
                    return Ok(());
                }
                let (resp, notes) = server.request(req);
                send_all(connection, notes)?;
                connection.sender.send(Message::Response(resp))?;
            }
            Message::Notification(n) => {
                let notes = server.notification(n);
                send_all(connection, notes)?;
            }
            Message::Response(_) => {}
        }
    }
}

fn send_all(
    connection: &Connection,
    notes: Vec<Notification>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    for n in notes {
        connection.sender.send(Message::Notification(n))?;
    }
    Ok(())
}

/// An open editor buffer.
struct Doc {
    uri: Uri,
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
}

/// Load and check a project, reading `overlay` before the disk.
pub fn analyze(target: &Path, overlay: &dyn Fn(&Path) -> Option<String>) -> Analysis {
    analyze_cached(target, overlay, &ParseCache::off().rust())
}

/// [`analyze`], with the tree of each file whose text has not changed taken
/// from `cache` instead of lexing and parsing it again. The checker still
/// runs on the whole project: a change to one file can change what every
/// other file means (names are looked up across the project, spec §2.3).
pub fn analyze_cached(
    target: &Path,
    overlay: &dyn Fn(&Path) -> Option<String>,
    cache: &ParseCache,
) -> Analysis {
    let (project, mut diags) = project::load_cached(target, overlay, cache);
    let result = check::check(&project);
    let focus = result.focus(&project);
    diags.extend(result.diagnostics);
    diags.retain(|d| {
        let Some(focus) = &focus else { return true };
        if d.span.file.0 == u32::MAX {
            return true;
        }
        project
            .modules
            .iter()
            .position(|m| m.file == d.span.file)
            .is_none_or(|m| focus.contains(&m))
    });
    diags.sort_by_key(|d| (d.span.file, d.span.start));
    diags.dedup_by(|a, b| a.code == b.code && a.span == b.span && a.message == b.message);
    Analysis {
        project,
        diags,
        focus,
    }
}

/// The modules a project's checker reported on, from the summary of its
/// document; `None`: all of them (a project with `prom.toml`, or a folder).
fn focus_of(project: &Project, doc: &Value) -> Option<HashSet<usize>> {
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

/// [`analyze`] with the front end written in prom (`prom lsp --selfhost`):
/// the prom lexer and parser read every file, the prom checker checks the
/// project, and the tree of every module is the prom parser's, read back
/// into the Rust tree. `session` keeps what the prom parser gave for each
/// text, so only the files that changed are read again; the checker runs
/// on the whole project, as [`analyze_cached`] does. The problems are the
/// ones `prom check --selfhost` prints.
pub fn analyze_selfhost(
    target: &Path,
    overlay: &dyn Fn(&Path) -> Option<String>,
    session: &mut Session,
) -> Result<Analysis, String> {
    // The files are loaded, not read: no Rust lexer or parser runs.
    let (mut project, earlier) = project::load_cached(target, overlay, &ParseCache::unread());
    let root = project.root.display().to_string();
    let (doc, trees) = selfhost::on_large_stack(|| {
        let (doc, reads) = session.check_reading(&project, &earlier, &root, true)?;
        let trees: Vec<_> = project
            .modules
            .iter()
            .zip(&reads)
            .map(|(m, r)| selfhost::tree_of(project.sources.get(m.file), m.file, r))
            .collect();
        Ok::<_, String>((doc, trees))
    })?;
    for (m, tree) in project.modules.iter_mut().zip(trees) {
        // A tree that cannot be read back (the file has syntax errors) is
        // left empty: its problems are reported, it has no names to show.
        if let Ok(tree) = tree {
            m.ast = std::sync::Arc::new(tree).into();
        }
    }
    let mut diags = selfhost::diagnostics(&project, &doc);
    diags.sort_by_key(|d| (d.span.file, d.span.start));
    let focus = focus_of(&project, &doc);
    Ok(Analysis {
        project,
        diags,
        focus,
    })
}

#[derive(Default)]
struct Server {
    docs: HashMap<PathBuf, Doc>,
    analyses: HashMap<Key, Analysis>,
    doc_key: HashMap<PathBuf, Key>,
    /// What was last published, by URI.
    published: HashMap<String, Vec<lsp_types::Diagnostic>>,
    /// An edit came in since the last check.
    dirty: bool,
    /// The trees of the files read by the last check, by their text.
    cache: ParseCache,
    /// The front end written in prom (the default), and what its parser
    /// gave for the files read by the last check; `None` with the Rust
    /// one (`--rust-frontend`).
    selfhost: Option<Session>,
}

impl Server {
    fn notification(&mut self, n: Notification) -> Vec<Notification> {
        let p = &n.params;
        let Some(uri) = doc_uri(p) else {
            return vec![];
        };
        let Some(path) = uri_to_path(&uri).map(|p| canonical(&p)) else {
            return vec![];
        };
        match n.method.as_str() {
            DidOpenTextDocument::METHOD => {
                let Some(text) = p["textDocument"]["text"].as_str() else {
                    return vec![];
                };
                let text = text.to_string();
                self.docs.insert(path, Doc { uri, text });
                // A file just opened is checked at once, not after a pause.
                return self.recheck();
            }
            DidChangeTextDocument::METHOD => {
                // Full sync: the last change holds the whole text.
                if let Some(text) = p["contentChanges"]
                    .as_array()
                    .and_then(|c| c.last())
                    .and_then(|c| c["text"].as_str())
                    && let Some(doc) = self.docs.get_mut(&path)
                {
                    doc.text = text.to_string();
                    self.dirty = true;
                }
            }
            DidSaveTextDocument::METHOD => self.dirty = true,
            DidCloseTextDocument::METHOD => {
                self.docs.remove(&path);
                self.dirty = true;
            }
            _ => {}
        }
        vec![]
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

    fn uri_for(&self, path: &Path) -> Option<Uri> {
        match self.docs.get(path) {
            Some(d) => Some(d.uri.clone()),
            None => path_to_uri(path),
        }
    }

    /// Check every project with an open `.prom` file again, and say which
    /// diagnostics changed.
    fn recheck(&mut self) -> Vec<Notification> {
        self.dirty = false;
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
            let cache = &self.cache;
            let session = &mut self.selfhost;
            let checked = catch_unwind(AssertUnwindSafe(|| match session {
                Some(s) => analyze_selfhost(target, &overlay, s),
                None => Ok(analyze_cached(target, &overlay, cache)),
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
        // Keep only the trees of the files as they are now.
        self.cache.sweep();
        if let Some(session) = &mut self.selfhost {
            let texts: HashSet<&str> = self
                .analyses
                .values()
                .flat_map(|a| a.project.sources.files().map(|(_, f)| f.text.as_ref()))
                .collect();
            session.retain(|source| texts.contains(source));
        }
        self.publish()
    }

    fn publish(&mut self) -> Vec<Notification> {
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

        let mut new: HashMap<String, (Uri, Vec<lsp_types::Diagnostic>)> = HashMap::new();
        for path in owner.keys() {
            if let Some(uri) = self.uri_for(path) {
                new.entry(uri.as_str().to_string()).or_insert((uri, vec![]));
            }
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
                        .or_insert_with(|| LineIndex::new(&file.text));
                    (
                        file.path.clone(),
                        ix.range(d.span.start as usize, d.span.end as usize),
                    )
                };
                if owner.get(&path).is_some_and(|o| o != key) {
                    continue;
                }
                let Some(uri) = self.uri_for(&path) else {
                    continue;
                };
                new.entry(uri.as_str().to_string())
                    .or_insert((uri, vec![]))
                    .1
                    .push(to_lsp(d, range));
            }
        }

        let mut out = vec![];
        let mut published = HashMap::new();
        for (key, (uri, diags)) in new {
            if self.published.get(&key) != Some(&diags) {
                out.push(publish_note(uri, diags.clone()));
            }
            published.insert(key, diags);
        }
        for (key, old) in &self.published {
            if !published.contains_key(key)
                && !old.is_empty()
                && let Ok(uri) = key.parse::<Uri>()
            {
                out.push(publish_note(uri, vec![]));
            }
        }
        self.published = published;
        out
    }

    fn request(&mut self, req: Request) -> (Response, Vec<Notification>) {
        let notes = if self.dirty { self.recheck() } else { vec![] };
        let id = req.id.clone();
        if ![
            GotoDefinition::METHOD,
            HoverRequest::METHOD,
            DocumentSymbolRequest::METHOD,
            Completion::METHOD,
        ]
        .contains(&req.method.as_str())
        {
            let msg = format!("prom lsp does not handle `{}`", req.method);
            let code = lsp_server::ErrorCode::MethodNotFound as i32;
            return (Response::new_err(id, code, msg), notes);
        }
        let result = catch_unwind(AssertUnwindSafe(|| self.answer(req)));
        let resp = match result {
            Ok(Ok(v)) => Response::new_ok(id, v),
            Ok(Err(msg)) => Response::new_err(id, lsp_server::ErrorCode::InternalError as i32, msg),
            Err(_) => Response::new_ok(id, Value::Null),
        };
        (resp, notes)
    }

    fn answer(&self, req: Request) -> Result<Value, String> {
        let null = Value::Null;
        let p = &req.params;
        let (Some(uri), pos) = (doc_uri(p), position(p)) else {
            return Ok(null);
        };
        let Some(at) = self.at(&uri, pos.unwrap_or_default()) else {
            return Ok(null);
        };
        let ix = Index::new(at.project);
        match req.method.as_str() {
            GotoDefinition::METHOD => {
                let Some(target) = ix.definition(at.module, at.offset) else {
                    return Ok(null);
                };
                let loc = match target {
                    Target::Span(s) => {
                        let file = at.project.sources.get(s.file);
                        let li = LineIndex::new(&file.text);
                        self.uri_for(&file.path).map(|uri| {
                            Location::new(uri, li.range(s.start as usize, s.end as usize))
                        })
                    }
                    Target::File(path) => self
                        .uri_for(&canonical(&path))
                        .map(|uri| Location::new(uri, Range::default())),
                };
                match loc {
                    Some(l) => to_json!(GotoDefinitionResponse::Scalar(l)),
                    None => Ok(null),
                }
            }
            HoverRequest::METHOD => {
                let Some((text, span)) = ix.hover(at.module, at.offset) else {
                    return Ok(null);
                };
                to_json!(Hover {
                    contents: HoverContents::Markup(analysis::markdown(text)),
                    range: Some(at.ix.range(span.start as usize, span.end as usize)),
                })
            }
            DocumentSymbolRequest::METHOD => {
                to_json!(DocumentSymbolResponse::Nested(
                    ix.symbols(at.module, &at.ix)
                ))
            }
            Completion::METHOD => {
                let before = at.ix.line_before(at.offset);
                to_json!(CompletionResponse::Array(
                    ix.completion(at.module, at.offset, before)
                ))
            }
            _ => Ok(null),
        }
    }

    /// The module and byte offset of a position in an open file.
    fn at(&self, uri: &Uri, pos: Position) -> Option<At<'_>> {
        let path = canonical(&uri_to_path(uri)?);
        let a = self.analyses.get(self.doc_key.get(&path)?)?;
        let file = a.project.sources.find(&path)?;
        let module = Index::new(&a.project).module_of(file)?;
        let ix = LineIndex::new(&a.project.sources.get(file).text);
        let offset = ix.offset(pos);
        Some(At {
            project: &a.project,
            module,
            offset,
            ix,
        })
    }
}

struct At<'a> {
    project: &'a Project,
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

fn to_lsp(d: &diag::Diagnostic, range: Range) -> lsp_types::Diagnostic {
    let mut message = d.message.clone();
    if let Some(l) = &d.label {
        message.push_str(&format!("\n{l}"));
    }
    for n in &d.notes {
        message.push_str(&format!("\nnote: {n}"));
    }
    lsp_types::Diagnostic {
        range,
        severity: Some(match d.severity {
            Severity::Error => DiagnosticSeverity::ERROR,
            Severity::Warning => DiagnosticSeverity::WARNING,
        }),
        code: Some(NumberOrString::String(d.code.to_string())),
        source: Some("prom".into()),
        message,
        ..Default::default()
    }
}

fn publish_note(uri: Uri, diagnostics: Vec<lsp_types::Diagnostic>) -> Notification {
    Notification::new(
        PublishDiagnostics::METHOD.to_string(),
        PublishDiagnosticsParams {
            uri,
            diagnostics,
            version: None,
        },
    )
}

/// `params.textDocument.uri`
fn doc_uri(params: &Value) -> Option<Uri> {
    params["textDocument"]["uri"].as_str()?.parse().ok()
}

/// `params.position`
fn position(params: &Value) -> Option<Position> {
    let p = &params["position"];
    Some(Position::new(
        p["line"].as_u64()? as u32,
        p["character"].as_u64()? as u32,
    ))
}

/// The path of a `file:` URI.
pub fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    let rest = uri.as_str().strip_prefix("file://")?;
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
pub fn path_to_uri(path: &Path) -> Option<Uri> {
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
    out.parse().ok()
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
