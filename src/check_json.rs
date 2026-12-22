//! `prom check --json`: what the checker reports, as one JSON document.
//!
//! This is the reference format for checking another checker (the checker
//! written in prom) against this one. The format is documented in
//! `spec/diagnostics.md`; keep the two in sync.
//!
//! The document has the diagnostics `prom check` prints, sorted by file,
//! position and code, and the project summary: modules, their flows, the
//! questions each flow asks, whether it uses AI, and its test counts.

use crate::ast_dump::J;
use crate::cache::ParseCache;
use crate::check::{self, CheckResult};
use crate::diag::{Diagnostic, Severity};
use crate::project::{self, Project};
use std::collections::HashSet;
use std::path::Path;

/// The diagnostics and summary of one `prom check`, before printing.
pub struct Report {
    pub project: Project,
    pub result: CheckResult,
    /// The modules reported on; `None` means all of them.
    pub focus: Option<HashSet<usize>>,
    /// In the order `prom check` prints them (by file id, then offset).
    pub diagnostics: Vec<Diagnostic>,
}

impl Report {
    pub fn errors(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }

    pub fn warnings(&self) -> usize {
        self.diagnostics.len() - self.errors()
    }
}

/// Load and check the project of `target`, as `prom check` does: with no
/// `prom.toml`, only the file and the modules it uses are reported on.
pub fn run(target: &Path) -> Report {
    run_cached(target, &ParseCache::off().rust())
}

/// [`run`], with the trees of files taken from `cache` when it has them.
/// The report is the same either way.
pub fn run_cached(target: &Path, cache: &ParseCache) -> Report {
    run_cached_then(target, cache, |_| {})
}

/// [`run_cached`], with `loaded` called on the project once it is read and
/// before it is checked (to start what can be done meanwhile).
pub fn run_cached_then(target: &Path, cache: &ParseCache, loaded: impl FnOnce(&Project)) -> Report {
    let (project, mut diags) = project::load_cached(target, &|_| None, cache);
    loaded(&project);
    let result = check::check(&project);
    let focus = result.focus(&project);
    diags.extend(result.diagnostics.iter().cloned());
    diags.retain(|d| in_focus(&project, focus.as_ref(), d));
    sort(&mut diags);
    Report {
        project,
        result,
        focus,
        diagnostics: diags,
    }
}

/// Put diagnostics in the order `prom check` prints them: by file (in the
/// order the project was loaded, a problem in no file last), position, code,
/// where they end and message; the same problem found twice (same code,
/// range and message) is kept once.
pub fn sort(diags: &mut Vec<Diagnostic>) {
    diags.sort_by(|a, b| {
        let key = |d: &Diagnostic| (d.span.file, d.span.start, d.code, d.span.end);
        key(a).cmp(&key(b)).then_with(|| a.message.cmp(&b.message))
    });
    diags.dedup_by(|a, b| a.code == b.code && a.span == b.span && a.message == b.message);
}

/// Whether a problem is in a module being reported on (see
/// `CheckResult::focus`). Problems with no file are always shown.
pub fn in_focus(p: &Project, focus: Option<&HashSet<usize>>, d: &Diagnostic) -> bool {
    let Some(focus) = focus else { return true };
    if d.span.file.0 == u32::MAX {
        return true;
    }
    p.modules
        .iter()
        .position(|m| m.file == d.span.file)
        .is_none_or(|m| focus.contains(&m))
}

/// One diagnostic, with its place resolved to a file and line/column.
struct Entry {
    severity: &'static str,
    code: &'static str,
    message: String,
    /// `None` for a problem that is not in a file (a file that cannot be read).
    file: Option<String>,
    /// `(line, col, end_line, end_col)`, 1-based, columns in characters.
    place: Option<(usize, usize, usize, usize)>,
    label: Option<String>,
    notes: Vec<String>,
}

impl Entry {
    fn sort_key(&self) -> impl Ord + '_ {
        (
            self.file.is_some(),
            self.file.as_deref(),
            self.place.map(|p| (p.0, p.1)),
            self.code,
            self.place.map(|p| (p.2, p.3)),
            &self.message,
            self.severity,
            &self.label,
            &self.notes,
        )
    }

    fn json(&self) -> J {
        let int = |n: Option<usize>| n.map(|n| J::Int(n as i64)).unwrap_or(J::Null);
        let p = self.place;
        J::Obj(vec![
            ("severity", J::Str(self.severity.into())),
            ("code", J::Str(self.code.into())),
            ("message", J::Str(self.message.clone())),
            ("file", self.file.clone().map(J::Str).unwrap_or(J::Null)),
            ("line", int(p.map(|p| p.0))),
            ("col", int(p.map(|p| p.1))),
            ("end_line", int(p.map(|p| p.2))),
            ("end_col", int(p.map(|p| p.3))),
            ("label", self.label.clone().map(J::Str).unwrap_or(J::Null)),
            (
                "notes",
                J::Arr(self.notes.iter().map(|n| J::Str(n.clone())).collect()),
            ),
        ])
    }
}

/// A path relative to the project root, with `/` between its parts.
fn relative(p: &Project, path: &Path) -> String {
    let rel = path.strip_prefix(&p.root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn entry(p: &Project, d: &Diagnostic) -> Entry {
    let (file, place) = if d.span.file.0 == u32::MAX {
        (None, None)
    } else {
        let f = p.sources.get(d.span.file);
        let (line, col) = f.line_col(d.span.start as usize);
        let (end_line, end_col) = f.line_col(d.span.end as usize);
        (
            Some(relative(p, &f.path)),
            Some((line, col, end_line, end_col)),
        )
    };
    Entry {
        severity: match d.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        },
        code: d.code,
        message: d.message.clone(),
        file,
        place,
        label: d.label.clone(),
        notes: d.notes.clone(),
    }
}

/// One diagnostic as the document shows it (`spec/diagnostics.md` §2.1).
pub fn diagnostic_json(p: &Project, d: &Diagnostic) -> serde_json::Value {
    let mut out = String::new();
    entry(p, d).json().write(&mut out, 0);
    serde_json::from_str(&out).expect("a diagnostic is valid JSON")
}

/// The JSON document of `prom check --json`, pretty-printed with an indent
/// of two spaces and a final newline. `root` is how the project's folder is
/// shown, as in the first line of `prom check`.
pub fn json(report: &Report, root: &str) -> String {
    let p = &report.project;
    let mut entries: Vec<Entry> = report.diagnostics.iter().map(|d| entry(p, d)).collect();
    entries.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));

    let errors = entries.iter().filter(|e| e.severity == "error").count();
    let warnings = entries.len() - errors;

    let modules = p
        .modules
        .iter()
        .enumerate()
        .filter(|(i, _)| report.focus.as_ref().is_none_or(|f| f.contains(i)))
        .map(|(_, m)| {
            let flows = report
                .result
                .flows
                .iter()
                .filter(|f| f.module == m.rel)
                .map(|f| {
                    J::Obj(vec![
                        ("name", J::Str(f.name.clone())),
                        ("uses_ai", J::Bool(f.uses_ai)),
                        (
                            "steps",
                            J::Arr(f.steps.iter().map(|s| J::Str(s.clone())).collect()),
                        ),
                        ("tests", J::Int(f.tests as i64)),
                        ("offline_tests", J::Int(f.offline_tests as i64)),
                    ])
                })
                .collect();
            J::Obj(vec![
                ("name", J::Str(m.rel.clone())),
                ("file", J::Str(relative(p, &m.path))),
                ("flows", J::Arr(flows)),
            ])
        })
        .collect();

    let doc = J::Obj(vec![
        ("root", J::Str(root.to_string())),
        ("has_config", J::Bool(p.has_config)),
        ("errors", J::Int(errors as i64)),
        ("warnings", J::Int(warnings as i64)),
        (
            "diagnostics",
            J::Arr(entries.iter().map(Entry::json).collect()),
        ),
        ("modules", J::Arr(modules)),
    ]);
    let mut out = String::new();
    doc.write(&mut out, 0);
    out.push('\n');
    out
}

/// The keys of the objects of the document, in an order that is the order
/// [`json`] writes them in for each kind of object (`spec/diagnostics.md`):
/// the document, a diagnostic, a module (`name`, `file`, `flows`) and a flow.
const KEY_ORDER: &[&str] = &[
    "root",
    "has_config",
    "errors",
    "warnings",
    "diagnostics",
    "modules",
    "severity",
    "code",
    "message",
    "name",
    "file",
    "line",
    "col",
    "end_line",
    "end_col",
    "label",
    "notes",
    "flows",
    "uses_ai",
    "steps",
    "tests",
    "offline_tests",
];

/// A document given as a JSON value (the one the checker written in prom
/// gives), written exactly as [`json`] writes one: the keys of each object
/// in the documented order, pretty-printed with an indent of two spaces, and
/// a final newline. A key the format does not have comes last.
pub fn write_document(doc: &serde_json::Value) -> String {
    let mut out = String::new();
    write_value(doc, &mut out, 0);
    out.push('\n');
    out
}

fn write_value(v: &serde_json::Value, out: &mut String, depth: usize) {
    use serde_json::Value as V;
    let newline = |out: &mut String, depth: usize| {
        out.push('\n');
        for _ in 0..depth {
            out.push_str("  ");
        }
    };
    match v {
        V::Array(items) if !items.is_empty() => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, depth + 1);
                write_value(item, out, depth + 1);
            }
            newline(out, depth);
            out.push(']');
        }
        V::Object(fields) if !fields.is_empty() => {
            let rank = |k: &str| KEY_ORDER.iter().position(|o| *o == k).unwrap_or(usize::MAX);
            let mut keys: Vec<&String> = fields.keys().collect();
            keys.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.cmp(b)));
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, depth + 1);
                out.push_str(&V::String(k.clone()).to_string());
                out.push_str(": ");
                write_value(&fields[k], out, depth + 1);
            }
            newline(out, depth);
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}
