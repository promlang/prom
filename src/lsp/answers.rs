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
use super::pos::LineIndex;
use crate::project::Project;
use crate::selfhost;
use crate::span::SourceFile;
use crate::value::Value;
use lsp_types::{
    CompletionItem, CompletionItemKind, DocumentSymbol, MarkupContent, MarkupKind, SymbolKind,
};
use std::path::PathBuf;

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
pub fn symbols(a: &Analysis, m: usize, ix: &LineIndex) -> Result<Vec<DocumentSymbol>, String> {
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
) -> Result<Vec<CompletionItem>, String> {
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
        .map(|(t, n)| CompletionItem {
            label: t[0].to_string(),
            kind: Some(completion_kind(n[0])),
            detail: (n[1] == 1).then(|| t[1].to_string()),
            ..Default::default()
        })
        .collect())
}

pub fn markdown(value: String) -> MarkupContent {
    MarkupContent {
        kind: MarkupKind::Markdown,
        value,
    }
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
) -> DocumentSymbol {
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
    #[allow(deprecated)]
    DocumentSymbol {
        name: texts[k * 2].to_string(),
        detail: (n[1] == 1).then(|| texts[k * 2 + 1].to_string()),
        kind: symbol_kind(n[0]),
        tags: None,
        deprecated: None,
        range: range(n[2], n[3]),
        selection_range: range(n[4], n[5]),
        children,
    }
}

/// A symbol's kind by its number (`lsp.symbol`).
fn symbol_kind(n: i64) -> SymbolKind {
    match n {
        1 => SymbolKind::FILE,
        2 => SymbolKind::MODULE,
        6 => SymbolKind::METHOD,
        8 => SymbolKind::FIELD,
        10 => SymbolKind::ENUM,
        12 => SymbolKind::FUNCTION,
        22 => SymbolKind::ENUM_MEMBER,
        23 => SymbolKind::STRUCT,
        _ => SymbolKind::EVENT,
    }
}

/// An item's kind by its number (`lsp.item`).
fn completion_kind(n: i64) -> CompletionItemKind {
    match n {
        3 => CompletionItemKind::FUNCTION,
        5 => CompletionItemKind::FIELD,
        6 => CompletionItemKind::VARIABLE,
        9 => CompletionItemKind::MODULE,
        13 => CompletionItemKind::ENUM,
        17 => CompletionItemKind::FILE,
        20 => CompletionItemKind::ENUM_MEMBER,
        21 => CompletionItemKind::CONSTANT,
        22 => CompletionItemKind::STRUCT,
        25 => CompletionItemKind::TYPE_PARAMETER,
        _ => CompletionItemKind::KEYWORD,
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
