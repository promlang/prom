//! Diagnostics and their terminal rendering.

use crate::span::{SourceMap, Span};
use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Warning,
    Error,
}

#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub severity: Severity,
    /// Stable code such as `E0201`, used by tests and docs.
    pub code: &'static str,
    pub message: String,
    pub span: Span,
    pub label: Option<String>,
    pub notes: Vec<String>,
}

impl Diagnostic {
    pub fn error(code: &'static str, span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            severity: Severity::Error,
            code,
            message: message.into(),
            span,
            label: None,
            notes: vec![],
        }
    }

    pub fn warning(code: &'static str, span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            severity: Severity::Warning,
            code,
            message: message.into(),
            span,
            label: None,
            notes: vec![],
        }
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }
}

/// A code as a [`Diagnostic`] holds it, from a code read back from
/// somewhere (the checker written in prom, the parse cache). Codes are few,
/// and each is kept once for the rest of the process.
pub fn static_code(c: &str) -> &'static str {
    use std::collections::BTreeSet;
    use std::sync::Mutex;
    static CODES: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    let mut codes = CODES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&known) = codes.get(c) {
        return known;
    }
    let kept: &'static str = Box::leak(c.to_string().into_boxed_str());
    codes.insert(kept);
    kept
}

pub struct Style {
    pub color: bool,
    /// Paths are shown relative to this directory when possible.
    pub root: std::path::PathBuf,
}

impl Style {
    fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
}

/// Render in the familiar compiler layout:
///
/// ```text
/// error[E0301]: match on `Category` is missing variant `other`
///   --> examples/support/support.prom:31:5
///    |
/// 31 |     match classify:
///    |     ^^^^^ add an arm for `other` or `_`
/// ```
pub fn render(d: &Diagnostic, sources: &SourceMap, style: &Style) -> String {
    let file = sources.get(d.span.file);
    let (line, col) = file.line_col(d.span.start as usize);
    let (end_line, end_col) = file.line_col(d.span.end as usize);

    let (kind, color) = match d.severity {
        Severity::Error => ("error", "1;31"),
        Severity::Warning => ("warning", "1;33"),
    };
    let gutter = line.to_string().len();
    let pad = " ".repeat(gutter);
    let bar = style.paint("1;34", "|");

    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}: {}",
        style.paint(color, &format!("{kind}[{}]", d.code)),
        style.paint("1", &d.message)
    );
    let _ = writeln!(
        out,
        "{pad}{} {}:{line}:{col}",
        style.paint("1;34", "-->"),
        file.path
            .strip_prefix(&style.root)
            .unwrap_or(&file.path)
            .display()
    );
    let _ = writeln!(out, "{pad} {bar}");

    let text = file.line_text(line);
    let _ = writeln!(
        out,
        "{} {bar} {text}",
        style.paint("1;34", &line.to_string())
    );

    // Underline: up to the end of the span, or end of line for multi-line spans.
    let width = if end_line == line {
        end_col.saturating_sub(col).max(1)
    } else {
        text.chars().count().saturating_sub(col - 1).max(1)
    };
    let marker = format!("{}{}", " ".repeat(col - 1), "^".repeat(width));
    let label = d
        .label
        .as_deref()
        .map(|l| format!(" {l}"))
        .unwrap_or_default();
    let _ = writeln!(
        out,
        "{pad} {bar} {}",
        style.paint(color, &format!("{marker}{label}"))
    );

    for note in &d.notes {
        let _ = writeln!(
            out,
            "{pad} {} {}: {note}",
            style.paint("1;34", "="),
            style.paint("1", "note")
        );
    }
    out
}
