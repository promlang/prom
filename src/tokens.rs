//! `prom tokens`: the lexer's output as JSON Lines.
//!
//! This is the reference format for checking another lexer (the planned
//! prom-in-prom lexer) token by token against this one. The format is
//! documented in `spec/tokens.md`; keep the two in sync.

use crate::lexer::{Tok, Token, punct};
use crate::span::SourceFile;

/// The `kind` field for a token. A small fixed vocabulary, see `spec/tokens.md`.
pub fn kind(tok: &Tok) -> &'static str {
    match tok {
        Tok::Kw(_) => "keyword",
        Tok::Ident(_) => "name",
        Tok::Str(_) => "text",
        Tok::Int(_) => "integer",
        Tok::Float(_) => "number",
        Tok::Prompt(_) => "prompt",
        Tok::Newline => "newline",
        Tok::Indent => "indent",
        Tok::Dedent => "dedent",
        Tok::Eof => "eof",
        _ => "symbol",
    }
}

/// The `text` field for a token: what the token means.
///
/// `raw` is the slice of source the token covers; it is only used for
/// numbers, which are reported as written (minus `_` separators) so that
/// `1.50` stays `1.50` instead of going through a float round-trip.
pub fn text(tok: &Tok, raw: &str) -> String {
    match tok {
        Tok::Kw(k) => k.as_str().to_string(),
        Tok::Ident(s) | Tok::Str(s) | Tok::Prompt(s) => s.clone(),
        Tok::Int(_) | Tok::Float(_) => raw.chars().filter(|&c| c != '_').collect(),
        Tok::Newline | Tok::Indent | Tok::Dedent | Tok::Eof => String::new(),
        other => punct(other).to_string(),
    }
}

/// One JSON object, keys in the fixed order `kind`, `text`, `line`, `col`.
pub fn json_line(file: &SourceFile, token: &Token) -> String {
    let (start, end) = (token.span.start as usize, token.span.end as usize);
    let (line, col) = file.line_col(start);
    let raw = &file.text[start..end];
    format!(
        "{{\"kind\":\"{}\",\"text\":{},\"line\":{line},\"col\":{col}}}",
        kind(&token.tok),
        serde_json::Value::String(text(&token.tok, raw)),
    )
}

/// All tokens of a file, one JSON object per line, each line ending in `\n`.
pub fn json_lines(file: &SourceFile, tokens: &[Token]) -> String {
    tokens.iter().map(|t| json_line(file, t) + "\n").collect()
}
