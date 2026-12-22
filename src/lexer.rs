//! Lexer.
//!
//! Prom has two reading modes (spec §2.2):
//! - **structure**: normal tokens, `#` comments, indentation produces
//!   `Indent`/`Dedent` like Python, newlines inside brackets are ignored;
//! - **prompt**: the indented block right after an `ask ...:` header is taken
//!   verbatim as a single [`Tok::Prompt`] token. No comments, no escapes.

use crate::diag::Diagnostic;
use crate::span::{FileId, Span};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kw {
    Use,
    Flow,
    Ask,
    Set,
    Add,
    If,
    Else,
    When,
    Otherwise,
    For,
    Finish,
    Stop,
    Test,
    Pretend,
    Expect,
    Knowledge,
    And,
    Or,
    Not,
    Is,
    Yes,
    No,
    True,
    False,
    Missing,
    Together,
    Repeat,
    // Reserved for future use (spec/stability.md §4.3). Lexed as keywords so
    // that giving them a meaning later changes no token; the parser rejects
    // them wherever they appear (E0102).
    Break,
    Ensure,
    Wait,
}

/// Whether `s` is a keyword (or a word reserved for future use), which
/// cannot be a name.
pub fn is_keyword(s: &str) -> bool {
    Kw::from_str(s).is_some()
}

impl Kw {
    fn from_str(s: &str) -> Option<Kw> {
        Some(match s {
            "use" => Kw::Use,
            "flow" => Kw::Flow,
            "ask" => Kw::Ask,
            "set" => Kw::Set,
            "add" => Kw::Add,
            "if" => Kw::If,
            "else" => Kw::Else,
            "when" => Kw::When,
            "otherwise" => Kw::Otherwise,
            "for" => Kw::For,
            "finish" => Kw::Finish,
            "stop" => Kw::Stop,
            "test" => Kw::Test,
            "pretend" => Kw::Pretend,
            "expect" => Kw::Expect,
            "knowledge" => Kw::Knowledge,
            "and" => Kw::And,
            "or" => Kw::Or,
            "not" => Kw::Not,
            "is" => Kw::Is,
            "yes" => Kw::Yes,
            "no" => Kw::No,
            "true" => Kw::True,
            "false" => Kw::False,
            "missing" => Kw::Missing,
            "together" => Kw::Together,
            "repeat" => Kw::Repeat,
            "break" => Kw::Break,
            "ensure" => Kw::Ensure,
            "wait" => Kw::Wait,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kw::Use => "use",
            Kw::Flow => "flow",
            Kw::Ask => "ask",
            Kw::Set => "set",
            Kw::Add => "add",
            Kw::If => "if",
            Kw::Else => "else",
            Kw::When => "when",
            Kw::Otherwise => "otherwise",
            Kw::For => "for",
            Kw::Finish => "finish",
            Kw::Stop => "stop",
            Kw::Test => "test",
            Kw::Pretend => "pretend",
            Kw::Expect => "expect",
            Kw::Knowledge => "knowledge",
            Kw::And => "and",
            Kw::Or => "or",
            Kw::Not => "not",
            Kw::Is => "is",
            Kw::Yes => "yes",
            Kw::No => "no",
            Kw::True => "true",
            Kw::False => "false",
            Kw::Together => "together",
            Kw::Missing => "missing",
            Kw::Repeat => "repeat",
            Kw::Break => "break",
            Kw::Ensure => "ensure",
            Kw::Wait => "wait",
        }
    }

    /// A word kept free for a later version: no meaning yet, and not a name.
    pub fn is_reserved(self) -> bool {
        matches!(self, Kw::Break | Kw::Ensure | Kw::Wait)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    Kw(Kw),
    Str(String),
    Int(i64),
    Float(f64),
    /// Verbatim prompt block, common indentation removed.
    Prompt(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Colon,
    Dot,
    Arrow,
    Gt,
    Ge,
    Lt,
    Le,
    EqEq,
    Ne,
    Eq,
    Plus,
    Minus,
    Star,
    Slash,
    Question,
    Newline,
    Indent,
    Dedent,
    Eof,
}

impl Tok {
    pub fn describe(&self) -> String {
        match self {
            Tok::Ident(n) => format!("identifier `{n}`"),
            Tok::Kw(k) if k.is_reserved() => format!("reserved word `{}`", k.as_str()),
            Tok::Kw(k) => format!("keyword `{}`", k.as_str()),
            Tok::Str(_) => "string".into(),
            Tok::Int(_) | Tok::Float(_) => "number".into(),
            Tok::Prompt(_) => "prompt block".into(),
            Tok::Newline => "end of line".into(),
            Tok::Indent => "indented block".into(),
            Tok::Dedent => "end of block".into(),
            Tok::Eof => "end of file".into(),
            other => format!("`{}`", punct(other)),
        }
    }
}

pub fn punct(t: &Tok) -> &'static str {
    match t {
        Tok::LParen => "(",
        Tok::RParen => ")",
        Tok::LBracket => "[",
        Tok::RBracket => "]",
        Tok::LBrace => "{",
        Tok::RBrace => "}",
        Tok::Comma => ",",
        Tok::Colon => ":",
        Tok::Dot => ".",
        Tok::Arrow => "->",
        Tok::Gt => ">",
        Tok::Ge => ">=",
        Tok::Lt => "<",
        Tok::Le => "<=",
        Tok::EqEq => "==",
        Tok::Ne => "!=",
        Tok::Eq => "=",
        Tok::Plus => "+",
        Tok::Minus => "-",
        Tok::Star => "*",
        Tok::Slash => "/",
        Tok::Question => "?",
        _ => "?",
    }
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

pub fn lex(file: FileId, src: &str) -> (Vec<Token>, Vec<Diagnostic>) {
    #[cfg(prom_stage0)]
    crate::not_while_building("the Rust lexer");
    #[cfg(target_arch = "wasm32")]
    crate::not_in_the_browser("the Rust lexer");
    Lexer {
        file,
        src,
        bytes: src.as_bytes(),
        pos: 0,
        tokens: vec![],
        diags: vec![],
        indents: vec![0],
        depth: 0,
    }
    .run()
}

struct Lexer<'a> {
    file: FileId,
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    tokens: Vec<Token>,
    diags: Vec<Diagnostic>,
    indents: Vec<usize>,
    /// Nesting of `()[]{}`; newlines are ignored while > 0.
    depth: usize,
}

impl<'a> Lexer<'a> {
    fn span(&self, start: usize, end: usize) -> Span {
        Span::new(self.file, start, end)
    }

    fn push(&mut self, tok: Tok, start: usize, end: usize) {
        self.tokens.push(Token {
            tok,
            span: self.span(start, end),
        });
    }

    fn run(mut self) -> (Vec<Token>, Vec<Diagnostic>) {
        // Skip a UTF-8 BOM.
        if self.src.starts_with('\u{feff}') {
            self.pos = 3;
        }
        while self.pos < self.bytes.len() {
            if !self.line_start() {
                continue;
            }
            let line_first_tok = self.tokens.len();
            self.lex_line();
            self.maybe_prompt(line_first_tok);
        }
        let end = self.bytes.len();
        if !matches!(
            self.tokens.last().map(|t| &t.tok),
            None | Some(Tok::Newline)
        ) {
            self.push(Tok::Newline, end, end);
        }
        while self.indents.len() > 1 {
            self.indents.pop();
            self.push(Tok::Dedent, end, end);
        }
        self.push(Tok::Eof, end, end);
        (self.tokens, self.diags)
    }

    /// Handle indentation at the start of a physical line. Returns false if the
    /// line was blank or comment-only (and has been consumed).
    fn line_start(&mut self) -> bool {
        let start = self.pos;
        let mut width = 0;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' => width += 1,
                b'\t' => {
                    width += 4;
                    self.diags.push(
                        Diagnostic::error(
                            "E0003",
                            self.span(self.pos, self.pos + 1),
                            "tab used for indentation",
                        )
                        .with_note("prom uses spaces only for indentation"),
                    );
                }
                b'\r' => {}
                _ => break,
            }
            self.pos += 1;
        }
        let at = self.bytes.get(self.pos).copied();
        if matches!(at, None | Some(b'\n') | Some(b'#')) {
            self.skip_to_eol();
            if self.pos < self.bytes.len() {
                self.pos += 1;
            }
            return false;
        }
        let top = *self.indents.last().unwrap();
        if width > top {
            self.indents.push(width);
            self.push(Tok::Indent, start, self.pos);
        } else if width < top {
            while width < *self.indents.last().unwrap() {
                self.indents.pop();
                self.push(Tok::Dedent, self.pos, self.pos);
            }
            if width != *self.indents.last().unwrap() {
                self.diags.push(
                    Diagnostic::error(
                        "E0004",
                        self.span(start, self.pos),
                        "indentation does not match any outer block",
                    )
                    .with_label("this line is indented differently from the lines around it"),
                );
                // Recover by treating it as a new level.
                self.indents.push(width);
                self.push(Tok::Indent, start, self.pos);
            }
        }
        true
    }

    fn skip_to_eol(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
            self.pos += 1;
        }
    }

    /// Lex tokens up to and including the end of the logical line.
    fn lex_line(&mut self) {
        while self.pos < self.bytes.len() {
            let c = self.bytes[self.pos];
            let start = self.pos;
            match c {
                b'\n' => {
                    self.pos += 1;
                    if self.depth == 0 {
                        self.push(Tok::Newline, start, start + 1);
                        return;
                    }
                    // Inside brackets: skip leading whitespace of the next line.
                }
                b' ' | b'\t' | b'\r' => self.pos += 1,
                b'#' => self.skip_to_eol(),
                b'"' => self.string(),
                b'0'..=b'9' => self.number(),
                b'(' | b'[' | b'{' => {
                    self.depth += 1;
                    self.pos += 1;
                    let t = match c {
                        b'(' => Tok::LParen,
                        b'[' => Tok::LBracket,
                        _ => Tok::LBrace,
                    };
                    self.push(t, start, start + 1);
                }
                b')' | b']' | b'}' => {
                    self.depth = self.depth.saturating_sub(1);
                    self.pos += 1;
                    let t = match c {
                        b')' => Tok::RParen,
                        b']' => Tok::RBracket,
                        _ => Tok::RBrace,
                    };
                    self.push(t, start, start + 1);
                }
                _ if c == b'_' || c.is_ascii_alphabetic() => self.ident(),
                _ if c >= 0x80 => {
                    let ch = self.src[self.pos..].chars().next().unwrap();
                    if ch.is_alphabetic() {
                        self.ident();
                    } else {
                        self.pos += ch.len_utf8();
                        self.diags.push(Diagnostic::error(
                            "E0001",
                            self.span(start, self.pos),
                            format!("unexpected character `{ch}`"),
                        ));
                    }
                }
                _ => self.punct(),
            }
        }
    }

    fn punct(&mut self) {
        let start = self.pos;
        let c = self.bytes[self.pos];
        let next = self.bytes.get(self.pos + 1).copied();
        let (tok, len) = match (c, next) {
            (b'-', Some(b'>')) => (Tok::Arrow, 2),
            (b'>', Some(b'=')) => (Tok::Ge, 2),
            (b'<', Some(b'=')) => (Tok::Le, 2),
            (b'=', Some(b'=')) => (Tok::EqEq, 2),
            (b'!', Some(b'=')) => (Tok::Ne, 2),
            (b',', _) => (Tok::Comma, 1),
            (b':', _) => (Tok::Colon, 1),
            (b'.', _) => (Tok::Dot, 1),
            (b'>', _) => (Tok::Gt, 1),
            (b'<', _) => (Tok::Lt, 1),
            (b'=', _) => (Tok::Eq, 1),
            (b'+', _) => (Tok::Plus, 1),
            (b'-', _) => (Tok::Minus, 1),
            (b'*', _) => (Tok::Star, 1),
            (b'/', _) => (Tok::Slash, 1),
            (b'?', _) => (Tok::Question, 1),
            _ => {
                self.pos += 1;
                let mut d = Diagnostic::error(
                    "E0001",
                    self.span(start, start + 1),
                    format!("unexpected character `{}`", c as char),
                );
                if c == b'!' {
                    d = d.with_note("use `not` for negation and `!=` for inequality");
                }
                self.diags.push(d);
                return;
            }
        };
        self.pos += len;
        self.push(tok, start, start + len);
    }

    fn ident(&mut self) {
        let start = self.pos;
        for ch in self.src[self.pos..].chars() {
            // Combining marks keep accented names whole when typed decomposed (NFD).
            if ch == '_' || ch.is_alphanumeric() || is_combining_mark(ch) {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        let raw = &self.src[start..self.pos];
        // Names are compared in NFC so the same accented name typed on
        // different systems (composed or decomposed) is one name.
        let text: String = if raw.is_ascii() {
            raw.to_string()
        } else {
            raw.nfc().collect()
        };
        let tok = match Kw::from_str(&text) {
            Some(k) => Tok::Kw(k),
            None => Tok::Ident(text),
        };
        self.push(tok, start, self.pos);
    }

    fn number(&mut self) {
        let start = self.pos;
        let mut is_float = false;
        while self.pos < self.bytes.len() {
            let c = self.bytes[self.pos];
            if c.is_ascii_digit() || c == b'_' {
                self.pos += 1;
            } else if c == b'.'
                && !is_float
                && self
                    .bytes
                    .get(self.pos + 1)
                    .is_some_and(|d| d.is_ascii_digit())
            {
                is_float = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        let text: String = self.src[start..self.pos]
            .chars()
            .filter(|&c| c != '_')
            .collect();
        let tok = if is_float {
            Tok::Float(text.parse().unwrap_or(0.0))
        } else {
            match text.parse() {
                Ok(n) => Tok::Int(n),
                Err(_) => {
                    self.diags.push(Diagnostic::error(
                        "E0005",
                        self.span(start, self.pos),
                        "integer literal is too large",
                    ));
                    Tok::Int(0)
                }
            }
        };
        self.push(tok, start, self.pos);
    }

    fn string(&mut self) {
        let start = self.pos;
        self.pos += 1;
        let mut out = String::new();
        loop {
            let Some(ch) = self.src[self.pos..].chars().next() else {
                self.unterminated(start);
                break;
            };
            match ch {
                '"' => {
                    self.pos += 1;
                    break;
                }
                '\n' => {
                    self.unterminated(start);
                    break;
                }
                '\\' => {
                    let esc = self.src[self.pos + 1..].chars().next();
                    let rep = match esc {
                        Some('"') => '"',
                        Some('\\') => '\\',
                        Some('n') => '\n',
                        Some('t') => '\t',
                        Some('r') => '\r',
                        Some('u')
                            if let Some((c, len)) = unicode_escape(&self.src[self.pos + 2..]) =>
                        {
                            out.push(c);
                            self.pos += 2 + len;
                            continue;
                        }
                        _ => {
                            let len = 1 + esc.map_or(0, |c| c.len_utf8());
                            self.diags.push(Diagnostic::error(
                                "E0007",
                                self.span(self.pos, self.pos + len),
                                "unknown escape sequence",
                            ));
                            self.pos += len;
                            continue;
                        }
                    };
                    out.push(rep);
                    self.pos += 2;
                }
                _ => {
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        self.push(Tok::Str(out), start, self.pos);
    }

    fn unterminated(&mut self, start: usize) {
        self.diags.push(
            Diagnostic::error("E0006", self.span(start, self.pos), "unterminated string")
                .with_label("string starts here"),
        );
    }

    /// If the logical line just lexed is an `ask ...:` header, capture the
    /// following indented block verbatim as a prompt.
    fn maybe_prompt(&mut self, first: usize) {
        let toks = &self.tokens[first..];
        let is_header = matches!(
            toks.iter()
                .find(|t| t.tok != Tok::Indent && t.tok != Tok::Dedent)
                .map(|t| &t.tok),
            Some(Tok::Kw(Kw::Ask))
        ) && toks.len() >= 2
            && toks[toks.len() - 1].tok == Tok::Newline
            && toks[toks.len() - 2].tok == Tok::Colon;
        if !is_header {
            return;
        }
        let header_indent = *self.indents.last().unwrap();

        // Collect lines that are blank or indented deeper than the header.
        let block_start = self.pos;
        let mut cursor = self.pos;
        let mut last_content_end = self.pos;
        let mut lines: Vec<(usize, usize)> = vec![]; // (start, end) of each line incl. blank ones
        while cursor < self.bytes.len() {
            let line_end = self.src[cursor..]
                .find('\n')
                .map_or(self.bytes.len(), |i| cursor + i);
            let line = &self.src[cursor..line_end];
            let trimmed = line.trim_start_matches([' ', '\t']);
            let indent = line.len() - trimmed.len();
            let blank = trimmed.trim_end_matches('\r').is_empty();
            if !blank && indent <= header_indent {
                break;
            }
            lines.push((cursor, line_end));
            if !blank {
                last_content_end = line_end;
            }
            cursor = if line_end < self.bytes.len() {
                line_end + 1
            } else {
                line_end
            };
        }
        // Trailing blank lines are not part of the prompt.
        while let Some(&(s, _)) = lines.last() {
            if s >= last_content_end {
                lines.pop();
            } else {
                break;
            }
        }

        let common = lines
            .iter()
            .filter_map(|&(s, e)| {
                let l = &self.src[s..e];
                let t = l.trim_start_matches(' ');
                // Spaces are one byte each, so this is also a character count.
                (!t.trim().is_empty()).then(|| l.len() - t.len())
            })
            .min()
            .unwrap_or(0);
        let text = lines
            .iter()
            .map(|&(s, e)| {
                // Cut `common` characters, not bytes: a line may start with
                // multi-byte white space such as U+00A0.
                let l = self.src[s..e].trim_end_matches('\r');
                l.char_indices().nth(common).map_or("", |(i, _)| &l[i..])
            })
            .collect::<Vec<_>>()
            .join("\n");

        let end = lines.last().map_or(block_start, |&(_, e)| e);
        self.push(Tok::Prompt(text), block_start, end);
        self.push(Tok::Newline, end, end);
        self.pos = if end < self.bytes.len() && lines.last().is_some() {
            end + 1
        } else {
            end
        };
    }
}

/// The `{XXXX}` part of a `\u{XXXX}` escape at the start of `rest`: 1 to 6
/// hex digits naming a Unicode scalar value. Gives the character and how many
/// bytes the braces and digits take, or `None` when it is not valid.
pub(crate) fn unicode_escape(rest: &str) -> Option<(char, usize)> {
    let body = rest.strip_prefix('{')?;
    let close = body.find('}')?;
    let digits = &body[..close];
    if digits.is_empty() || digits.len() > 6 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let c = char::from_u32(u32::from_str_radix(digits, 16).ok()?)?;
    Some((c, close + 2))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(src: &str) -> Vec<Tok> {
        let (t, d) = lex(FileId(0), src);
        assert!(d.is_empty(), "unexpected diagnostics: {d:?}");
        t.into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn prompt_block_is_verbatim() {
        let src = "flow f x, gives u:\n    ask s, answer is u:\n        # not a comment\n        Xin chào {x} -> \"quoted\"\n\n          indented more\n    finish with s\n";
        let t = toks(src);
        let prompt = t
            .iter()
            .find_map(|t| {
                if let Tok::Prompt(p) = t {
                    Some(p.clone())
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(
            prompt,
            "# not a comment\nXin chào {x} -> \"quoted\"\n\n  indented more"
        );
        assert!(t.contains(&Tok::Kw(Kw::Finish)));
    }

    fn prompt_of(src: &str) -> String {
        let (t, _) = lex(FileId(0), src);
        t.into_iter()
            .find_map(|t| match t.tok {
                Tok::Prompt(p) => Some(p),
                _ => None,
            })
            .expect("a prompt token")
    }

    #[test]
    fn prompt_indent_is_cut_in_characters() {
        // Common indentation 3; the second line is a space and two
        // non-breaking spaces, so cutting 3 characters leaves nothing.
        assert_eq!(prompt_of("ask a:\n   one\n \u{a0}\u{a0}\n"), "one\n");
        // Common indentation 4 (white-space-only lines do not count); cutting
        // 4 bytes from "   \u{a0}..." would land inside the non-breaking space.
        assert_eq!(
            prompt_of("ask a:\n    one\n   \u{a0}\n   \u{a0}\u{a0}\n    two\n"),
            "one\n\n\u{a0}\ntwo"
        );
        // Multi-byte characters after the indentation are kept whole.
        assert_eq!(prompt_of("ask a:\n  chào\n   \u{a0}é\n"), "chào\n \u{a0}é");
    }

    #[test]
    fn prompt_blocks_with_unicode_whitespace_do_not_panic() {
        let blanks = [
            " ", "\t", "\u{a0}", "\u{2000}", "\u{2003}", "\u{200b}", "\u{3000}", "\u{feff}",
            "\u{85}", "\u{2028}", "\u{1680}", "\r",
        ];
        for a in blanks {
            for b in blanks {
                for spaces in 0..6 {
                    let pad = " ".repeat(spaces);
                    let src =
                        format!("ask a:\n    x{a}\n{pad}{a}{b}y\n{pad}{b}{a}\n  {b}\nset z to 1\n");
                    let _ = lex(FileId(0), &src);
                }
            }
        }
    }

    #[test]
    fn newlines_inside_brackets_are_ignored() {
        let t = toks("set p to f({\n    a: 1,\n    b: 2\n})\n");
        assert_eq!(t.iter().filter(|t| **t == Tok::Newline).count(), 1);
        assert!(!t.contains(&Tok::Indent));
    }

    #[test]
    fn unicode_names_are_nfc_normalized() {
        // "chủ_đề" typed decomposed (NFD) and composed (NFC) is the same name.
        let nfd = "chu\u{309}_\u{111}e\u{302}\u{300}\n";
        let t = toks(nfd);
        assert_eq!(t[0], Tok::Ident("chủ_đề".into()));
    }

    fn one_string(src: &str) -> (Tok, Vec<&'static str>) {
        let (t, d) = lex(FileId(0), src);
        (t[0].tok.clone(), d.iter().map(|d| d.code).collect())
    }

    #[test]
    fn text_escapes() {
        for (src, want) in [
            (r#""a\rb""#, "a\rb"),
            (r#""\u{41}\u{1F600}\u{0}""#, "A\u{1F600}\0"),
            (r#""\u{00e9}\u{10FFFF}""#, "\u{e9}\u{10FFFF}"),
        ] {
            assert_eq!(one_string(src), (Tok::Str(want.into()), vec![]), "{src}");
        }
        // Not valid: E0007, and only `\u` is dropped (the unknown-escape rule).
        for (src, want) in [
            (r#""\u{}""#, "{}"),
            (r#""\u{1234567}""#, "{1234567}"),
            (r#""\u{D800}""#, "{D800}"),
            (r#""\u{110000}""#, "{110000}"),
            (r#""\u{12g}""#, "{12g}"),
            (r#""\u{41""#, "{41"),
            (r#""\u41""#, "41"),
        ] {
            assert_eq!(
                one_string(src),
                (Tok::Str(want.into()), vec!["E0007"]),
                "{src}"
            );
        }
    }

    #[test]
    fn numbers_with_underscores() {
        let t = toks("1_000_000 1.5\n");
        assert_eq!(t[0], Tok::Int(1_000_000));
        assert_eq!(t[1], Tok::Float(1.5));
    }
}
