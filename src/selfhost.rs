//! `prom check --selfhost`: check a project with the checker written in prom.
//!
//! The lexer, the parser and the checker written in prom (`selfhost/`) are
//! built into the binary. They are loaded once per process, from memory,
//! and run on the interpreter: `parser.read_of` reads each file of the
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

use crate::check_json;
use crate::diag::Diagnostic;
use crate::project::{self, Project};
use crate::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use crate::value::Value;
use serde_json::Value as Json;
use std::collections::{BTreeMap, HashMap};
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

/// The selfhost project, loaded on first use and kept for the rest of the
/// process.
pub fn selfhost() -> &'static Selfhost {
    static LOADED: OnceLock<Selfhost> = OnceLock::new();
    LOADED.get_or_init(|| {
        let (project, problems) = project::from_memory(SOURCES);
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
    })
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

/// Runs the selfhost programs, and keeps what `parser.read_of` gives for
/// each distinct source, so a file met again is read once.
#[derive(Default)]
pub struct Session {
    read: HashMap<String, Value>,
}

impl Session {
    pub fn new() -> Self {
        Session::default()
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
        let out = self.run(
            selfhost().parser,
            "read_of",
            vec![("source", Value::text(source))],
        )?;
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
    let (project, earlier, _syntax) = project::load_apart(target);
    let root = shown_root(&project);
    let doc = on_large_stack(|| Session::new().check(&project, &earlier, &root));
    (project, doc)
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
        let path = entry.path();
        if path.is_dir() {
            files_under(root, &path, out);
        } else {
            out.push(Value::text(relative(root, &path)));
        }
    }
}
