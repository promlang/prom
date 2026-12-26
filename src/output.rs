//! What `prom check` prints, written in prom (`selfhost/output.prom`,
//! spec/typed.md §6.71): the problems, each in the layout compilers use,
//! the summary of the modules and the counts, and the `--json` document.
//!
//! What stays here is what prom has no words for, or what is not printing:
//! how each file's path is shown (relative to the current folder, as the
//! system writes paths), whether the terminal wants colors (the callers
//! say), and the writing of the texts to standard output and error.

use crate::diag::{Diagnostic, Severity};
use crate::project::Project;
use crate::selfhost::{self, record};
use crate::span::SourceMap;
use crate::value::Value;
use std::path::Path;

/// What `prom check` prints of a report (`output.printed`).
#[derive(Debug, Default)]
pub struct Printed {
    /// Each problem, then an empty line: for standard error.
    pub problems: String,
    /// The project, its modules and their flows, then the counts: for
    /// standard output.
    pub summary: String,
    pub errors: usize,
    pub warnings: usize,
}

/// What `prom check` prints of `report` (the checker's `report`, as
/// `checker.check_sources` gives it) on project `p`: the problems in the
/// order `prom check` shows them, each file's path shown from `cwd`, in
/// terminal colors with `colour`. `failed` is why the checker gave no
/// report, when it gave none (the browser playground shows it first).
pub fn check_text(
    p: &Project,
    report: Value,
    cwd: &Path,
    colour: bool,
    failed: &str,
) -> Result<Printed, String> {
    let files = files_named(p, &report, cwd);
    let out = selfhost::output_run(
        "check_text",
        vec![
            ("report", report),
            ("files", files),
            ("colour", Value::Bool(colour)),
            ("failed", Value::text(failed)),
        ],
    )?;
    Ok(printed_of(&out))
}

/// An `output.printed` record, read.
pub(crate) fn printed_of(out: &Value) -> Printed {
    Printed {
        problems: text(out, "problems").to_string(),
        summary: text(out, "summary").to_string(),
        errors: int(out, "errors"),
        warnings: int(out, "warnings"),
    }
}

/// The report as `prom check --json` prints it (spec/diagnostics.md),
/// with its final newline.
pub fn json_text(report: Value) -> Result<String, String> {
    match selfhost::output_run("json_text", vec![("report", report)])? {
        Value::Text(t) => Ok(t.to_string()),
        _ => Err("json_text gives a text".into()),
    }
}

/// The diagnostics of one file (`sources` holds it alone), in the order
/// given, as `prom check` shows each, then an empty line: what `prom
/// tokens` and `prom ast` print of the problems they find.
pub fn problems_text(
    sources: &SourceMap,
    diags: &[Diagnostic],
    cwd: &Path,
    colour: bool,
) -> Result<String, String> {
    if diags.is_empty() {
        return Ok(String::new());
    }
    let mut files = vec![];
    if let Some((_, f)) = sources.files().next() {
        files.push(record(vec![
            ("file", Value::text("")),
            ("path", Value::text(shown_path(&f.path, cwd))),
            ("source", Value::text(f.text())),
        ]));
    }
    let diagnostics = diags
        .iter()
        .map(|d| {
            let placed = sources.files().any(|(id, _)| id == d.span.file);
            let int = |n: usize| Value::Int(n as i64);
            let (file, line, col, end_line, end_col) = match placed {
                true => {
                    let f = sources.get(d.span.file);
                    let (line, col) = f.line_col(d.span.start as usize);
                    let (end_line, end_col) = f.line_col(d.span.end as usize);
                    (
                        Value::text(""),
                        int(line),
                        int(col),
                        int(end_line),
                        int(end_col),
                    )
                }
                false => (
                    Value::Missing,
                    Value::Missing,
                    Value::Missing,
                    Value::Missing,
                    Value::Missing,
                ),
            };
            record(vec![
                ("severity", Value::text(severity(d.severity))),
                ("code", Value::text(d.code)),
                ("message", Value::text(d.message.as_str())),
                ("file", file),
                ("line", line),
                ("col", col),
                ("end_line", end_line),
                ("end_col", end_col),
                (
                    "label",
                    d.label
                        .as_deref()
                        .map(Value::text)
                        .unwrap_or(Value::Missing),
                ),
                (
                    "notes",
                    Value::list(d.notes.iter().map(|n| Value::text(n.as_str())).collect()),
                ),
            ])
        })
        .collect();
    let out = selfhost::output_run(
        "problems_text",
        vec![
            ("diagnostics", Value::list(diagnostics)),
            ("files", Value::list(files)),
            ("colour", Value::Bool(colour)),
        ],
    )?;
    match out {
        Value::Text(t) => Ok(t.to_string()),
        _ => Err("problems_text gives a text".into()),
    }
}

fn severity(s: Severity) -> &'static str {
    match s {
        Severity::Error => "error",
        Severity::Warning => "warning",
    }
}

/// Every file of `p`, in the order the project loaded them, as
/// `output.check_text` takes them: as the report names it, as a problem
/// shows it, and its text when a problem of `report` is in it.
fn files_named(p: &Project, report: &Value, cwd: &Path) -> Value {
    // The files named are few: a list is enough.
    let named: Vec<&str> = items(field(report, "diagnostics"))
        .iter()
        .map(|d| text(d, "file"))
        .collect();
    files_of(p, cwd, |file, _| named.contains(&file))
}

/// Every file of `p`, as `output.check_shown` takes them, before the
/// check: the text of those that are not modules (`prom.toml`), the
/// check having the modules' own.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn shown_files(p: &Project, cwd: &Path) -> Value {
    let mut module = vec![false; p.sources.files().count()];
    for m in &p.modules {
        if let Some(is) = module.get_mut(m.file.0 as usize) {
            *is = true;
        }
    }
    files_of(p, cwd, |_, id| {
        !module.get(id.0 as usize).copied().unwrap_or(false)
    })
}

/// Every file of `p`, its text where `with_text` says so.
fn files_of(
    p: &Project,
    cwd: &Path,
    with_text: impl Fn(&str, crate::span::FileId) -> bool,
) -> Value {
    let files = p
        .sources
        .files()
        .map(|(id, f)| {
            let file = selfhost::relative(&p.root, &f.path);
            let source = match with_text(file.as_str(), id) {
                true => Value::text(f.text()),
                false => Value::text(""),
            };
            record(vec![
                ("path", Value::text(shown_path(&f.path, cwd))),
                ("file", Value::text(file)),
                ("source", source),
            ])
        })
        .collect();
    Value::list(files)
}

/// A file's path as a problem shows it: from `cwd` when it is inside it.
fn shown_path(path: &Path, cwd: &Path) -> String {
    path.strip_prefix(cwd).unwrap_or(path).display().to_string()
}

fn field<'v>(v: &'v Value, name: &str) -> &'v Value {
    match v {
        Value::Record(r) => r.get(name).unwrap_or(&Value::Missing),
        _ => &Value::Missing,
    }
}

fn items(v: &Value) -> &[Value] {
    match v {
        Value::List(items) => items,
        _ => &[],
    }
}

fn text<'v>(v: &'v Value, name: &str) -> &'v str {
    match field(v, name) {
        Value::Text(t) | Value::Choice(t) => t,
        _ => "",
    }
}

fn int(v: &Value, name: &str) -> usize {
    match field(v, name) {
        Value::Int(n) => *n as usize,
        _ => 0,
    }
}
