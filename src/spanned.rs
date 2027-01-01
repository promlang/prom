//! The tokens of a file as the lexer written in prom gives them
//! (`lexer.tokens_of`, the `prom tokens` format of spec/tokens.md), with
//! where each starts and ends in the file's text, in bytes: what the
//! browser playground colors a file by (spec/typed.md §6.59). The format
//! has where each token starts (`line`, `col`); where it ends is measured
//! in the text.

use crate::span::SourceFile;
use crate::value::Value;
use unicode_normalization::char::is_combining_mark;

/// A token of a file, with where it starts and ends in the file's text.
pub struct Spanned {
    /// `keyword`, `symbol`, `name`, `text`, `integer`, `number`, `prompt`,
    /// `newline`, `indent`, `dedent` or `eof`.
    pub kind: &'static str,
    /// What the token means (the `text` of the format).
    pub text: String,
    pub start: usize,
    pub end: usize,
}

const KINDS: [&str; 11] = [
    "keyword", "symbol", "name", "text", "integer", "number", "prompt", "newline", "indent",
    "dedent", "eof",
];

/// The `tokens` of `source` (the prom lexer's) with their places in its
/// text.
pub fn spanned(source: &SourceFile, tokens: &Value) -> Result<Vec<Spanned>, String> {
    let text = source.text();
    let field = |t: &Value, name: &str| match t {
        Value::Record(r) => r.get(name).cloned(),
        _ => None,
    };
    let int = |t: &Value, name: &str| match field(t, name) {
        Some(Value::Int(n)) => Ok(n as usize),
        _ => Err(format!("`{name}` is not an integer")),
    };
    let string = |t: &Value, name: &str| match field(t, name) {
        Some(Value::Text(s) | Value::Choice(s)) => Ok(s.as_str().to_string()),
        _ => Err(format!("`{name}` is not a text")),
    };
    let Value::List(tokens) = tokens else {
        return Err("the tokens are not a list".into());
    };
    let mut all: Vec<Spanned> = vec![];
    for t in tokens.iter() {
        let kind = string(t, "kind")?;
        let kind = KINDS
            .iter()
            .find(|k| **k == kind)
            .ok_or_else(|| format!("a token of an unknown kind `{kind}`"))?;
        let start = source.offset(int(t, "line")?, int(t, "col")?);
        all.push(Spanned {
            kind,
            text: string(t, "text")?,
            start,
            end: start,
        });
    }
    for i in 0..all.len() {
        let start = all[i].start;
        all[i].end = match all[i].kind {
            "keyword" | "name" => name_end(text, start),
            "symbol" => start + all[i].text.len(),
            "integer" | "number" => number_end(text, start),
            "text" => text_end(text, start),
            // A prompt runs to the end of its last line, where the end of
            // line after it is.
            "prompt" => all.get(i + 1).map_or(text.len(), |t| t.start),
            "newline" => {
                let after_prompt = i > 0 && all[i - 1].kind == "prompt";
                if !after_prompt && text.as_bytes().get(start) == Some(&b'\n') {
                    start + 1
                } else {
                    start
                }
            }
            "indent" => {
                let bytes = text.as_bytes();
                let mut end = start;
                while matches!(bytes.get(end), Some(b' ' | b'\t' | b'\r')) {
                    end += 1;
                }
                end
            }
            _ => start,
        };
    }
    Ok(all)
}

/// Just after a name (or a keyword) that starts at `start`: letters,
/// digits, `_` and combining marks.
fn name_end(text: &str, start: usize) -> usize {
    let mut end = start;
    for ch in text[start..].chars() {
        if ch == '_' || ch.is_alphanumeric() || is_combining_mark(ch) {
            end += ch.len_utf8();
        } else {
            break;
        }
    }
    end
}

/// Just after a number: digits and `_`, and one `.` followed by a digit.
fn number_end(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let (mut end, mut dotted) = (start, false);
    while end < bytes.len() {
        let c = bytes[end];
        if c.is_ascii_digit() || c == b'_' {
            end += 1;
        } else if c == b'.' && !dotted && bytes.get(end + 1).is_some_and(u8::is_ascii_digit) {
            dotted = true;
            end += 1;
        } else {
            break;
        }
    }
    end
}

/// Just after a text in quotes: its closing `"`, or the end of the line or
/// of the file for a text left open.
fn text_end(text: &str, start: usize) -> usize {
    let mut pos = start + 1;
    loop {
        let Some(ch) = text[pos..].chars().next() else {
            return pos;
        };
        match ch {
            '"' => return pos + 1,
            '\n' => return pos,
            '\\' => {
                let esc = text[pos + 1..].chars().next();
                if esc == Some('u')
                    && let Some(len) = unicode_escape(&text[pos + 2..])
                {
                    pos += 2 + len;
                } else {
                    pos += 1 + esc.map_or(0, char::len_utf8);
                }
            }
            _ => pos += ch.len_utf8(),
        }
    }
}

/// How long `{1F600}` is after `\u`, when it is a character's escape.
fn unicode_escape(rest: &str) -> Option<usize> {
    let body = rest.strip_prefix('{')?;
    let close = body.find('}')?;
    let digits = &body[..close];
    if digits.is_empty() || digits.len() > 6 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    char::from_u32(u32::from_str_radix(digits, 16).ok()?)?;
    Some(close + 2)
}
