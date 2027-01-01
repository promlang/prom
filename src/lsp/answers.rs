//! What the language server answers: where a name is defined, what it is
//! (hover), the symbols of a file and what can be typed at a position.
//!
//! The answers are worked out in prom, by `selfhost/lsp.prom` (spec/typed.md
//! §6.68), on what the prom parser read of each file of the project as it
//! was last checked: its tree and its tokens. This module gives it that
//! project ([`workspace`]), runs its flows, and turns the places it gives
//! back (a line and a column in characters, as one number) into offsets and
//! the editor's ranges. Nothing here reports a problem: `check` stays the
//! only source of diagnostics, and when a name does not resolve the answer
//! is "nothing here".

use super::Analysis;
use super::pos::{LineIndex, Range, write_json_text};
use crate::project::Project;
use crate::selfhost;
use crate::span::SourceFile;
use crate::value::Value;
use std::path::PathBuf;

/// A symbol of a file, for the editor's outline (the protocol's
/// `DocumentSymbol`).
#[derive(Debug, Clone, PartialEq)]
pub struct Symbol {
    pub name: String,
    pub detail: Option<String>,
    /// The protocol's number for its kind (`SymbolKind`).
    pub kind: i64,
    pub range: Range,
    pub selection_range: Range,
    pub children: Option<Vec<Symbol>>,
}

impl Symbol {
    /// The protocol's `DocumentSymbol` written as JSON text at the end of
    /// `out`, as `lsp-types` wrote it: its names in order, what is not
    /// there left out.
    pub fn write_json(&self, out: &mut String) {
        out.push('{');
        if let Some(c) = &self.children {
            out.push_str("\"children\":");
            write_all(out, c, Symbol::write_json);
            out.push(',');
        }
        if let Some(d) = &self.detail {
            out.push_str("\"detail\":");
            write_json_text(out, d);
            out.push(',');
        }
        out.push_str("\"kind\":");
        out.push_str(&self.kind.to_string());
        out.push_str(",\"name\":");
        write_json_text(out, &self.name);
        out.push_str(",\"range\":");
        self.range.write_json(out);
        out.push_str(",\"selectionRange\":");
        self.selection_range.write_json(out);
        out.push('}');
    }
}

/// `all` as a JSON array at the end of `out`, each written by `one`.
pub fn write_all<T>(out: &mut String, all: &[T], one: fn(&T, &mut String)) {
    out.push('[');
    for (k, x) in all.iter().enumerate() {
        if k > 0 {
            out.push(',');
        }
        one(x, out);
    }
    out.push(']');
}

/// What can be written at a place (the protocol's `CompletionItem`).
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub label: String,
    /// The protocol's number for its kind (`CompletionItemKind`).
    pub kind: i64,
    pub detail: Option<String>,
}

impl Item {
    /// The protocol's `CompletionItem` written as JSON text at the end of
    /// `out`, as `lsp-types` wrote it.
    pub fn write_json(&self, out: &mut String) {
        out.push('{');
        if let Some(d) = &self.detail {
            out.push_str("\"detail\":");
            write_json_text(out, d);
            out.push(',');
        }
        out.push_str("\"kind\":");
        out.push_str(&self.kind.to_string());
        out.push_str(",\"label\":");
        write_json_text(out, &self.label);
        out.push('}');
    }
}

/// Where "go to definition" leads.
#[derive(Debug, PartialEq)]
pub enum Target {
    /// A place in module `module` of the project, as byte offsets.
    Place {
        module: usize,
        start: usize,
        end: usize,
    },
    /// A whole file that is not a module (a document such as `faq.md`).
    File(PathBuf),
}

/// The project as `selfhost/lsp.prom` takes it (`lsp.workspace`): each
/// module with what the prom parser read of it (`reads`, in order), whether
/// its tree reads and the signatures of its flows (`lsp.prepared_of`, once
/// a check), the project's documents and its models. The same value is
/// given to every request until the next check, so it is made typed once.
pub fn workspace(p: &Project, reads: &[Value]) -> Result<Value, String> {
    let modules: Vec<Value> = p
        .modules
        .iter()
        .zip(reads)
        .map(|(m, read)| {
            let text = p.sources.get(m.file).text();
            selfhost::record(vec![
                ("rel", Value::text(m.rel.as_str())),
                ("short", Value::text(m.short.as_str())),
                ("source", Value::text(text)),
                // Its lines, which where a name ends is measured in.
                (
                    "lines",
                    Value::list(text.split('\n').map(Value::text).collect()),
                ),
                ("read", read.clone()),
            ])
        })
        .collect();
    let documents = p
        .knowledge
        .iter()
        .map(|k| {
            selfhost::record(vec![
                ("key", Value::text(k.key.as_str())),
                ("rel", Value::text(k.rel.as_str())),
            ])
        })
        .collect();
    let models = p
        .config
        .models
        .iter()
        .map(|(name, m)| {
            selfhost::record(vec![
                ("name", Value::text(name.as_str())),
                ("model", Value::text(m.model.as_str())),
                ("provider", Value::text(m.provider.as_str())),
            ])
        })
        .collect();
    let mut fields = vec![
        ("modules", Value::list(modules)),
        ("readable", Value::list(vec![])),
        ("signatures", Value::list(vec![])),
        ("documents", Value::list(documents)),
        ("models", Value::list(models)),
    ];
    let unprepared = selfhost::record(fields.clone());
    let prepared = selfhost::lsp_run("prepared_of", vec![("w", unprepared)])?;
    for (name, value) in &mut fields {
        if let Some(v) = field(&prepared, name) {
            *value = v.clone();
        }
    }
    Ok(selfhost::record(fields))
}

/// The declaration of what is at byte `offset` of module `m`.
pub fn definition(a: &Analysis, m: usize, offset: usize) -> Result<Option<Target>, String> {
    let got = ask(a, "definition_at", m, offset, vec![])?;
    Ok(match text(&got, "kind") {
        "place" => {
            let module = int(&got, "module") as usize - 1;
            let file = a.project.sources.get(a.project.modules[module].file);
            Some(Target::Place {
                module,
                start: offset_of(file, int(&got, "start")),
                end: offset_of(file, int(&got, "end")),
            })
        }
        "document" => Some(Target::File(a.project.root.join(text(&got, "path")))),
        _ => None,
    })
}

/// Hover text for what is at byte `offset` of module `m`, and the bytes it
/// covers.
pub fn hover(
    a: &Analysis,
    m: usize,
    offset: usize,
) -> Result<Option<(String, usize, usize)>, String> {
    let got = ask(a, "hover_at", m, offset, vec![])?;
    if !matches!(field(&got, "found"), Some(Value::Bool(true))) {
        return Ok(None);
    }
    let file = source(a, m);
    Ok(Some((
        text(&got, "text").to_string(),
        offset_of(file, int(&got, "start")),
        offset_of(file, int(&got, "end")),
    )))
}

/// The symbols of module `m`.
pub fn symbols(a: &Analysis, m: usize, ix: &LineIndex) -> Result<Vec<Symbol>, String> {
    let got = selfhost::lsp_run(
        "symbols_of",
        vec![("w", a.workspace.clone()), ("m", Value::Int(m as i64 + 1))],
    )?;
    let file = source(a, m);
    let (texts, numbers) = (texts(&got), numbers(&got));
    let mut at = 0;
    let mut out = vec![];
    while at * 7 < numbers.len() {
        out.push(symbol(&texts, &numbers, &mut at, file, ix));
    }
    Ok(out)
}

/// What can be written at byte `offset` of module `m`, given the text of
/// its line before it.
pub fn completion(
    a: &Analysis,
    m: usize,
    offset: usize,
    before: &str,
) -> Result<Vec<Item>, String> {
    let got = ask(
        a,
        "completion_at",
        m,
        offset,
        vec![("before", Value::text(before))],
    )?;
    let (texts, numbers) = (texts(&got), numbers(&got));
    Ok(texts
        .chunks(2)
        .zip(numbers.chunks(2))
        .map(|(t, n)| Item {
            label: t[0].to_string(),
            kind: completion_kind(n[0]),
            detail: (n[1] == 1).then(|| t[1].to_string()),
        })
        .collect())
}

/// Runs `flow` on the project, module `m` and the place of byte `offset`.
fn ask(
    a: &Analysis,
    flow: &str,
    m: usize,
    offset: usize,
    more: Vec<(&str, Value)>,
) -> Result<Value, String> {
    let (line, col) = source(a, m).line_col(offset);
    let mut inputs = vec![
        ("w", a.workspace.clone()),
        ("m", Value::Int(m as i64 + 1)),
        ("at", Value::Int(place(line, col))),
    ];
    inputs.extend(more);
    selfhost::lsp_run(flow, inputs)
}

fn source(a: &Analysis, m: usize) -> &SourceFile {
    a.project.sources.get(a.project.modules[m].file)
}

/// A line and a column as one number, as `lsp.place_of` makes it.
fn place(line: usize, col: usize) -> i64 {
    ((line as i64) << 32) + col as i64
}

/// The byte offset of a place of `selfhost/lsp.prom`.
fn offset_of(file: &SourceFile, place: i64) -> usize {
    file.offset((place >> 32) as usize, (place & 0xffff_ffff) as usize)
}

/// The symbol at `*at` of an outline (`lsp.outline`), and its children,
/// which follow it; `*at` is moved past them.
fn symbol(
    texts: &[&str],
    numbers: &[i64],
    at: &mut usize,
    file: &SourceFile,
    ix: &LineIndex,
) -> Symbol {
    let k = *at;
    let n = &numbers[k * 7..k * 7 + 7];
    let range = |start: i64, end: i64| ix.range(offset_of(file, start), offset_of(file, end));
    *at += 1;
    let children = match n[6] {
        -1 => None,
        count => Some(
            (0..count)
                .map(|_| symbol(texts, numbers, at, file, ix))
                .collect(),
        ),
    };
    Symbol {
        name: texts[k * 2].to_string(),
        detail: (n[1] == 1).then(|| texts[k * 2 + 1].to_string()),
        kind: symbol_kind(n[0]),
        range: range(n[2], n[3]),
        selection_range: range(n[4], n[5]),
        children,
    }
}

/// A symbol's kind by its number (`lsp.symbol`), which is the protocol's:
/// file 1, module 2, method 6, field 8, enum 10, function 12, enum member
/// 22, struct 23; any other is an event (24).
fn symbol_kind(n: i64) -> i64 {
    match n {
        1 | 2 | 6 | 8 | 10 | 12 | 22 | 23 => n,
        _ => 24,
    }
}

/// An item's kind by its number (`lsp.item`), which is the protocol's:
/// function 3, field 5, variable 6, module 9, enum 13, file 17, enum
/// member 20, constant 21, struct 22, type parameter 25; any other is a
/// keyword (14).
fn completion_kind(n: i64) -> i64 {
    match n {
        3 | 5 | 6 | 9 | 13 | 17 | 20 | 21 | 22 | 25 => n,
        _ => 14,
    }
}

/// The texts of an outline or of what completion offers.
fn texts(v: &Value) -> Vec<&str> {
    match field(v, "texts") {
        Some(Value::List(items)) => items
            .iter()
            .map(|t| match t {
                Value::Text(t) => t.as_str(),
                _ => "",
            })
            .collect(),
        _ => vec![],
    }
}

/// The numbers of an outline or of what completion offers.
fn numbers(v: &Value) -> Vec<i64> {
    match field(v, "numbers") {
        Some(Value::List(items)) => items
            .iter()
            .map(|n| match n {
                Value::Int(n) => *n,
                _ => 0,
            })
            .collect(),
        _ => vec![],
    }
}

fn field<'v>(v: &'v Value, name: &str) -> Option<&'v Value> {
    match v {
        Value::Record(r) => r.get(name),
        _ => None,
    }
}

fn text<'v>(v: &'v Value, name: &str) -> &'v str {
    match field(v, name) {
        Some(Value::Text(t) | Value::Choice(t)) => t.as_str(),
        _ => "",
    }
}

fn int(v: &Value, name: &str) -> i64 {
    match field(v, name) {
        Some(Value::Int(n)) => *n,
        _ => 0,
    }
}
