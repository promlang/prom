//! `prom check --selfhost`: check a project with the checker written in prom.
//!
//! The lexer, the parser and the checker written in prom (`selfhost/`) are
//! built into the binary, with their syntax trees: `build.rs` reads them
//! with the Rust lexer and parser when prom is built, so loading them
//! (once per process, from memory) decodes those trees instead of reading
//! 7,000 lines again ([`ParseCache::prebuilt`]). They run on the
//! interpreter: `parser.read_of` reads each file of the
//! project (tokens, tree and syntax errors), and `checker.check` gives the
//! whole document of `prom check --json` (`spec/diagnostics.md`).
//!
//! Loading the project (finding its root, reading `prom.toml`, listing its
//! files) stays in Rust: the problems found there (E0200, E0205, E0209) are
//! given to the prom checker as `earlier`. Everything else, the syntax
//! errors included, comes from prom.
//!
//! The Rust checker (`src/check.rs`) is still what `prom check` runs; this
//! module is how the two are compared on real projects
//! (`prom check --selfhost=compare`).

use crate::cache::{self, ParseCache, SelfhostCache};
use crate::check_json;
use crate::diag::{Diagnostic, Severity};
use crate::project::{self, Project};
use crate::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use crate::span::{FileId, SourceFile, Span};
use crate::value::Value;
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::OnceLock;

/// The selfhost project, as it is in `selfhost/`.
const SOURCES: &[(&str, &str)] = &[
    ("prom.toml", include_str!("../selfhost/prom.toml")),
    ("calls.prom", include_str!("../selfhost/calls.prom")),
    ("checker.prom", include_str!("../selfhost/checker.prom")),
    ("lexer.prom", include_str!("../selfhost/lexer.prom")),
    ("offline.prom", include_str!("../selfhost/offline.prom")),
    ("parser.prom", include_str!("../selfhost/parser.prom")),
    ("places.prom", include_str!("../selfhost/places.prom")),
    (
        "statements.prom",
        include_str!("../selfhost/statements.prom"),
    ),
    ("values.prom", include_str!("../selfhost/values.prom")),
];

/// The trees and syntax errors of the `.prom` files of [`SOURCES`], read
/// by `build.rs` when prom was built, each with the text it was read from.
const PREBUILT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/selfhost.ast"));

/// How much stack the prom lexer, parser and checker get: they recurse
/// deeply, and so does the interpreter running them.
pub const STACK_BYTES: usize = 512 * 1024 * 1024;

/// The selfhost project, loaded from the sources built into the binary, and
/// where its lexer, parser and checker are.
pub struct Selfhost {
    pub project: Project,
    pub lexer: usize,
    pub parser: usize,
    pub checker: usize,
    /// The problems the Rust loader, lexer and parser found in the embedded
    /// sources: none (`tests/selfhost_checker.rs` checks them with the Rust
    /// checker too).
    pub problems: Vec<Diagnostic>,
}

static LOADED: OnceLock<Selfhost> = OnceLock::new();

/// The selfhost project, loaded on first use and kept for the rest of the
/// process. Its trees are the ones built into prom ([`PREBUILT`]); a file
/// whose text is not the one they were read from (never, in a binary built
/// by cargo) is read again with the Rust lexer and parser.
pub fn selfhost() -> &'static Selfhost {
    LOADED.get_or_init(|| load_selfhost(&ParseCache::prebuilt(PREBUILT)))
}

fn load_selfhost(cache: &ParseCache) -> Selfhost {
    let (project, problems) = project::from_memory_cached(SOURCES, cache, Path::new(""));
    let at = |rel: &str| {
        project
            .modules
            .iter()
            .position(|m| m.rel == rel)
            .unwrap_or_else(|| panic!("the selfhost project has no module {rel}"))
    };
    let (lexer, parser, checker) = (at("/lexer"), at("/parser"), at("/checker"));
    Selfhost {
        project,
        lexer,
        parser,
        checker,
        problems,
    }
}

/// The AI of the selfhost programs: they never ask, so a question is an
/// error.
struct NoAi;

impl Ai for NoAi {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        Err(Halt::Error(format!(
            "the prom checker asked the AI ({}); it never should",
            req.key.step
        )))
    }
}

/// Run `f` on a thread with [`STACK_BYTES`] of stack, and give its result.
pub fn on_large_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        let run = std::thread::Builder::new()
            .name("prom-selfhost".into())
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, f)
            .expect("cannot start a thread for the prom checker");
        match run.join() {
            Ok(v) => v,
            Err(e) => std::panic::resume_unwind(e),
        }
    })
}

/// A hash of the selfhost sources built into prom: part of the key of what
/// `prom check --selfhost` keeps in `.prom-cache/selfhost/`.
pub fn sources_hash() -> u64 {
    static HASH: OnceLock<u64> = OnceLock::new();
    *HASH.get_or_init(|| {
        let parts: Vec<&[u8]> = SOURCES
            .iter()
            .flat_map(|(path, text)| [path.as_bytes(), text.as_bytes()])
            .collect();
        cache::hash128(&parts) as u64
    })
}

/// Runs the selfhost programs, and keeps what `parser.read_of` gives for
/// each distinct source, so a file met again is read once. With a
/// [`SelfhostCache`], what it gives is also kept on disk, and a file read
/// by an earlier `prom check --selfhost` is not read again.
#[derive(Default)]
pub struct Session {
    read: HashMap<String, Value>,
    disk: Option<SelfhostCache>,
}

impl Session {
    pub fn new() -> Self {
        Session::default()
    }

    /// A session that keeps what the prom parser gives in `disk`.
    pub fn with_cache(disk: SelfhostCache) -> Self {
        Session {
            read: HashMap::new(),
            disk: Some(disk),
        }
    }

    /// Forget what was read of the sources `keep` does not keep, so an
    /// editor's old versions of a file do not pile up (`prom lsp
    /// --selfhost`).
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.read.retain(|source, _| keep(source));
    }

    /// The on-disk cache of this session, if it has one.
    pub fn cache(&self) -> Option<&SelfhostCache> {
        self.disk.as_ref()
    }

    /// Run the flow `flow` of the selfhost module `m` (see [`Selfhost`]).
    pub fn run(&self, m: usize, flow: &str, inputs: Vec<(&str, Value)>) -> Result<Value, String> {
        let sh = selfhost();
        let mut rt = Runtime::new(&sh.project, &NoAi);
        let f = rt
            .flow(m, flow)
            .ok_or_else(|| format!("the selfhost project has no flow {flow}"))?;
        let inputs = inputs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<HashMap<_, _>>();
        rt.run(m, f, inputs).map_err(|h| match h {
            Halt::Stop(m) | Halt::Error(m) | Halt::NeedsAi(m) => m,
        })
    }

    /// What `parser.read_of` gives for `source`: its `tokens`, its `tree`
    /// and its syntax errors (`problems`).
    pub fn read(&mut self, source: &str) -> Result<Value, String> {
        if let Some(v) = self.read.get(source) {
            return Ok(v.clone());
        }
        if let Some(v) = self.disk.as_ref().and_then(|d| d.get(source)) {
            self.read.insert(source.to_string(), v.clone());
            return Ok(v);
        }
        let out = self.run(
            selfhost().parser,
            "read_of",
            vec![("source", Value::text(source))],
        )?;
        if let Some(d) = &self.disk {
            d.put(source, &out);
        }
        self.read.insert(source.to_string(), out.clone());
        Ok(out)
    }

    /// The project as the prom checker takes it (`project` in
    /// `selfhost/checker.prom`). `earlier` are the problems found while
    /// loading it; `shown_root` is how the report shows its folder.
    pub fn project_value(
        &mut self,
        p: &Project,
        earlier: &[Diagnostic],
        shown_root: &str,
    ) -> Result<Value, String> {
        let mut modules = vec![];
        for m in &p.modules {
            let src = &p.sources.get(m.file).text;
            let read = self.read(src)?;
            let field = |name: &str| match &read {
                Value::Record(r) => r.get(name).cloned().unwrap_or(Value::Missing),
                _ => Value::Missing,
            };
            modules.push(record(vec![
                ("name", Value::text(m.rel.as_str())),
                ("short", Value::text(m.short.as_str())),
                ("file", Value::text(relative(&p.root, &m.path))),
                ("source", Value::text(src.as_str())),
                ("tree", field("tree")),
                ("tokens", field("tokens")),
                ("problems", field("problems")),
            ]));
        }
        let documents = p
            .knowledge
            .iter()
            .map(|k| {
                record(vec![
                    ("key", Value::text(k.key.as_str())),
                    ("file", Value::text(k.rel.as_str())),
                ])
            })
            .collect();
        let entry = match p.entry {
            Some(i) => Value::text(p.modules[i].rel.as_str()),
            None => Value::Missing,
        };
        let models = p
            .config
            .models
            .keys()
            .map(|k| Value::text(k.as_str()))
            .collect();
        let earlier = earlier
            .iter()
            .map(|d| Value::from_json(&check_json::diagnostic_json(p, d)))
            .collect();
        Ok(record(vec![
            ("shown_root", Value::text(shown_root)),
            ("earlier", Value::list(earlier)),
            ("root", Value::text(p.root.display().to_string())),
            ("has_config", Value::Bool(p.has_config)),
            ("entry", entry),
            ("modules", Value::list(modules)),
            ("documents", Value::list(documents)),
            ("files", Value::list(all_files(p))),
            ("models", Value::list(models)),
        ]))
    }

    /// The document of `prom check --json` for a loaded project, from the
    /// prom lexer, parser and checker.
    pub fn check(
        &mut self,
        p: &Project,
        earlier: &[Diagnostic],
        shown_root: &str,
    ) -> Result<Json, String> {
        let input = self.project_value(p, earlier, shown_root)?;
        let out = self.run(selfhost().checker, "check", vec![("project", input)])?;
        Ok(out.to_json())
    }
}

/// Load the project of `target` as `prom check` does, and check it with the
/// prom lexer, parser and checker, on a thread with a large stack. Gives the
/// project (its sources, to show the problems) and the document of
/// `prom check --json`. `shown_root` says how to show the project's folder.
pub fn check(
    target: &Path,
    shown_root: impl Fn(&Project) -> String,
) -> (Project, Result<Json, String>) {
    check_cached(target, shown_root, false)
}

/// [`check`]; with `use_cache`, what the prom parser gives for each file is
/// kept in `.prom-cache/` under the project root and taken from there when
/// the file has not changed (`crate::cache`), and the native engine keeps
/// the machine code of flows there (`.prom-cache/native/`). The document is
/// the same either way.
pub fn check_cached(
    target: &Path,
    shown_root: impl Fn(&Project) -> String,
    use_cache: bool,
) -> (Project, Result<Json, String>) {
    let (project, out) = front_end(target, shown_root, use_cache, false);
    (project, out.map(|(doc, _)| doc))
}

/// Load the project of `target` with the front end written in prom, for
/// `prom run`, `prom test` and `prom serve` with `--selfhost`: the prom
/// lexer and parser read every file, the prom checker checks the project,
/// and the tree of every module is the prom parser's, read back into the
/// Rust tree ([`crate::ast_read`]), so the runtime runs it as it runs the
/// Rust parser's. Gives the project and the document of
/// `prom check --json`; the trees are there when the document has no
/// errors. The Rust lexer and parser read no file of the project.
pub fn load_cached(
    target: &Path,
    shown_root: impl Fn(&Project) -> String,
    use_cache: bool,
) -> (Project, Result<Json, String>) {
    let (mut project, out) = front_end(target, shown_root, use_cache, true);
    let doc = out.and_then(|(doc, trees)| {
        let errors = doc["errors"].as_u64().unwrap_or(0);
        for (m, tree) in project.modules.iter_mut().zip(trees) {
            match tree {
                Ok(tree) => m.ast = std::sync::Arc::new(tree),
                // A file with syntax errors may have a tree the Rust parser
                // would give otherwise; it is never run.
                Err(_) if errors > 0 => {}
                Err(e) => {
                    return Err(format!("cannot read the tree of {}: {e}", m.path.display()));
                }
            }
        }
        // The types of the new trees are worked out when a flow is first
        // lowered, by the Rust checker, its diagnostics left out
        // (spec/typed.md §2.1).
        project.shapes.clear_types();
        Ok(doc)
    });
    (project, doc)
}

/// The tree of each module of a project, in order.
type Trees = Vec<Result<crate::ast::File, String>>;

/// Load the project of `target` without reading its files with the Rust
/// lexer and parser, and check it with the prom lexer, parser and checker,
/// on a thread with a large stack; with `trees`, also read the prom
/// parser's tree of every module into the Rust tree.
fn front_end(
    target: &Path,
    shown_root: impl Fn(&Project) -> String,
    use_cache: bool,
    trees: bool,
) -> (Project, Result<(Json, Trees), String>) {
    let (project, earlier, _) = project::load_apart_cached(target, &ParseCache::unread());
    let root = shown_root(&project);
    if use_cache {
        // The native engine keeps the code of the checker's flows there
        // too (`crate::runtime::set_native_cache`).
        crate::runtime::set_native_cache(Some(&project.root));
    }
    let session = || match use_cache {
        true => Session::with_cache(SelfhostCache::new(&project.root, sources_hash())),
        false => Session::new(),
    };
    let out = on_large_stack(|| {
        let mut s = session();
        let doc = s.check(&project, &earlier, &root)?;
        let mut read = vec![];
        if trees {
            for m in &project.modules {
                let file = project.sources.get(m.file);
                read.push(s.read(&file.text).and_then(|r| tree_of(file, m.file, &r)));
            }
        }
        Ok((doc, read))
    });
    (project, out)
}

/// The tree of a file from what `parser.read_of` gives for it, as the Rust
/// tree, with its spans in the file `id`.
pub fn tree_of(source: &SourceFile, id: FileId, read: &Value) -> Result<crate::ast::File, String> {
    let field = |name: &str| match read {
        Value::Record(r) => r.get(name).cloned().unwrap_or(Value::Missing),
        _ => Value::Missing,
    };
    crate::ast_read::read(source, id, &field("tokens"), &field("tree"))
}

/// What differs between two trees of the file `id`, or `None` when they
/// are the same, span for span: the first line where they differ, written
/// with `{:#?}`, with the lines around it.
pub fn tree_differences(
    id: FileId,
    want: &crate::ast::File,
    got: &crate::ast::File,
) -> Option<String> {
    if cache::same_tree(id, want, got) {
        return None;
    }
    let (w, g) = (format!("{want:#?}"), format!("{got:#?}"));
    let (w, g): (Vec<&str>, Vec<&str>) = (w.lines().collect(), g.lines().collect());
    let at = (0..w.len().max(g.len()))
        .find(|&i| w.get(i) != g.get(i))
        .unwrap_or(0);
    let around = |lines: &[&str]| {
        let from = at.saturating_sub(6).min(lines.len());
        lines[from..(at + 3).min(lines.len())].join("\n")
    };
    Some(format!(
        "      rust:\n{}\n      prom:\n{}",
        around(&w),
        around(&g)
    ))
}

/// The diagnostics of a document, turned back into [`Diagnostic`]s with
/// spans in the project's files, to be shown the way `prom check` shows
/// them, in its order ([`check_json::sort`]). A diagnostic in no file (or
/// in a file the project does not have) gets the span of no file.
pub fn diagnostics(p: &Project, doc: &Json) -> Vec<Diagnostic> {
    let files: HashMap<String, FileId> = p
        .sources
        .files()
        .map(|(id, f)| (relative(&p.root, &f.path), id))
        .collect();
    let text = |d: &Json, k: &str| d[k].as_str().unwrap_or_default().to_string();
    let number = |d: &Json, k: &str| d[k].as_u64().unwrap_or(1) as usize;
    let mut out: Vec<Diagnostic> = doc["diagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            let span = match d["file"].as_str().and_then(|f| files.get(f)) {
                Some(&id) => {
                    let f = p.sources.get(id);
                    let start = f.offset(number(d, "line"), number(d, "col"));
                    let end = f.offset(number(d, "end_line"), number(d, "end_col"));
                    Span::new(id, start, end.max(start))
                }
                None => Span::new(FileId(u32::MAX), 0, 0),
            };
            Diagnostic {
                severity: if d["severity"] == "warning" {
                    Severity::Warning
                } else {
                    Severity::Error
                },
                code: crate::diag::static_code(&text(d, "code")),
                message: text(d, "message"),
                span,
                label: d["label"].as_str().map(String::from),
                notes: d["notes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|n| n.as_str().map(String::from))
                    .collect(),
            }
        })
        .collect();
    check_json::sort(&mut out);
    out
}

fn record(fields: Vec<(&str, Value)>) -> Value {
    Value::record(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<BTreeMap<_, _>>(),
    )
}

/// A path relative to the project's root, with `/` between its parts.
fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Every file under the project's root, relative to it, for `knowledge`
/// lines.
fn all_files(p: &Project) -> Vec<Value> {
    let mut out = vec![];
    files_under(&p.root, &p.root, &mut out);
    out
}

fn files_under(root: &Path, dir: &Path, out: &mut Vec<Value>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        // Hidden entries (`.prom-cache`, `.git`) are never project files:
        // the Rust front end skips them too (`project::scan`).
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        // The type the listing of the folder gives, without asking the file
        // system again; a link is followed, as `Path::is_dir` does.
        let is_dir = match entry.file_type() {
            Ok(t) if !t.is_symlink() => t.is_dir(),
            _ => path.is_dir(),
        };
        if is_dir {
            files_under(root, &path, out);
        } else {
            out.push(Value::text(relative(root, &path)));
        }
    }
}

/// One diagnostic as compared: the fields of spec/diagnostics.md §2.1.
fn line_of(d: &Json) -> String {
    let get = |k: &str| match &d[k] {
        Json::Null => "null".to_string(),
        v => v.to_string(),
    };
    [
        "severity", "code", "file", "line", "col", "end_line", "end_col", "message", "label",
        "notes",
    ]
    .iter()
    .map(|k| format!("{k}={}", get(k)))
    .collect::<Vec<_>>()
    .join(" ")
}

/// Every diagnostic of a document, one line each.
fn diagnostics_of(doc: &Json) -> Vec<String> {
    doc["diagnostics"]
        .as_array()
        .map(|d| d.iter().map(line_of).collect())
        .unwrap_or_default()
}

/// What differs between the document of the Rust checker (`want`) and the
/// one of the prom checker (`got`), or `None` when they are the same:
/// diagnostics missing or extra, then any other field, module by module.
pub fn differences(want: &Json, got: &Json) -> Option<String> {
    if want == got {
        return None;
    }
    let mut out = vec![];
    let (want_lines, got_lines) = (diagnostics_of(want), diagnostics_of(got));
    for w in &want_lines {
        if !got_lines.contains(w) {
            out.push(format!("    missing:  {w}"));
        }
    }
    for g in &got_lines {
        if !want_lines.contains(g) {
            out.push(format!("    extra:    {g}"));
        }
    }
    if out.is_empty() && want_lines != got_lines {
        out.push(format!(
            "    in another order:\n      rust: {want_lines:#?}\n      prom: {got_lines:#?}"
        ));
    }
    let keys: BTreeSet<&String> = [want, got]
        .iter()
        .filter_map(|d| d.as_object())
        .flat_map(|o| o.keys())
        .collect();
    for k in keys {
        if k == "diagnostics" || want.get(k) == got.get(k) {
            continue;
        }
        match (want[k].as_array(), got[k].as_array()) {
            (Some(a), Some(b)) if k == "modules" => {
                for i in 0..a.len().max(b.len()) {
                    if a.get(i) != b.get(i) {
                        let show = |m: Option<&Json>| m.map(Json::to_string).unwrap_or_default();
                        out.push(format!(
                            "    module {i}:\n      rust: {}\n      prom: {}",
                            show(a.get(i)),
                            show(b.get(i))
                        ));
                    }
                }
            }
            _ => out.push(format!(
                "    {k}: rust {}, prom {}",
                want.get(k).unwrap_or(&Json::Null),
                got.get(k).unwrap_or(&Json::Null)
            )),
        }
    }
    Some(out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `.prom` file of the selfhost project has its tree built into
    /// prom, and it is the tree the Rust parser gives for it now.
    #[test]
    fn the_prebuilt_trees_are_the_parsers() {
        let cache = ParseCache::prebuilt(PREBUILT);
        let (project, problems) = project::from_memory_cached(SOURCES, &cache, Path::new(""));
        assert!(problems.is_empty(), "{problems:?}");
        let files = SOURCES.iter().filter(|(p, _)| p.ends_with(".prom")).count();
        assert_eq!(cache.stats(), (files, 0), "a file was read again");
        for m in &project.modules {
            let (tree, diags) = cache::parse(m.file, &project.sources.get(m.file).text);
            assert!(diags.is_empty());
            assert!(cache::same_tree(m.file, &tree, &m.ast), "{}", m.rel);
        }
    }

    /// A text the trees were not read from is read by the parser.
    #[test]
    fn another_text_is_parsed() {
        let cache = ParseCache::prebuilt(PREBUILT);
        let text = "flow main\n  finish 1\n";
        let (tree, _) = cache.parse(Path::new(""), FileId(3), text);
        assert_eq!(cache.stats(), (0, 1));
        assert!(cache::same_tree(
            FileId(3),
            &tree,
            &cache::parse(FileId(3), text).0
        ));
    }
}
