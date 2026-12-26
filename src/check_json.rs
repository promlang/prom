//! `prom check --json`: what the checker reports, as one JSON document.
//!
//! The checker written in prom (`selfhost/checker.prom`) makes the
//! document, and `selfhost/output.prom` writes it out in the documented
//! order ([`write_document`]); this sorts diagnostics as `prom check`
//! prints them ([`sort`]), for `prom lsp` and the library's callers, and
//! gives a diagnostic found in Rust (loading the project) as the document
//! shows it ([`diagnostic_json`]). The format is documented in
//! `spec/diagnostics.md`; keep the three in sync.
//!
//! The document has the diagnostics `prom check` prints, sorted by file,
//! position and code, and the project summary: modules, their flows, the
//! questions each flow asks, whether it uses AI, and its test counts.

use crate::ast_dump::J;
use crate::diag::{Diagnostic, Severity};
use crate::project::Project;
use std::path::Path;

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

/// A document given as a JSON value (the one the checker written in prom
/// gives), written as `prom check --json` writes one, by
/// `selfhost/output.prom` ([`crate::output::json_text`]): the keys of each
/// object in the documented order, pretty-printed with an indent of two
/// spaces, and a final newline; `errors_elsewhere` is not printed.
pub fn write_document(doc: &serde_json::Value) -> String {
    let report = crate::value::Value::from_json(doc);
    crate::output::json_text(report)
        .unwrap_or_else(|e| panic!("output.json_text failed on a document of the checker: {e}"))
}
