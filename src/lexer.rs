//! Lexer.
//!
//! Prom has two reading modes (spec §2.2):
//! - **structure**: normal tokens, `#` comments, indentation produces
//!   `Indent`/`Dedent` like Python, newlines inside brackets are ignored;
//! - **prompt**: the indented block right after a `step ...:` header is taken
//!   verbatim as a single [`Tok::Prompt`] token. No comments, no escapes.

use crate::diag::Diagnostic;
use crate::span::{FileId, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kw {
    Module,
    Use,
    From,
    Provider,
    Type,
    Enum,
    Knowledge,
    Fn,
    Step,
    Using,
    With,
    Let,
    If,
    Else,
    Match,
    For,
    In,
    Return,
    Fail,
    True,
    False,
    Null,
    And,
    Or,
    Not,
    // Reserved for later milestones (spec §2.6).
    Ensure,
    Rule,
    State,
    Tools,
    Serve,
}

impl Kw {
    fn from_str(s: &str) -> Option<Kw> {
        Some(match s {
            "module" => Kw::Module,
            "use" => Kw::Use,
            "from" => Kw::From,
            "provider" => Kw::Provider,
            "type" => Kw::Type,
            "enum" => Kw::Enum,
            "knowledge" => Kw::Knowledge,
            "fn" => Kw::Fn,
            "step" => Kw::Step,
            "using" => Kw::Using,
            "with" => Kw::With,
            "let" => Kw::Let,
            "if" => Kw::If,
            "else" => Kw::Else,
            "match" => Kw::Match,
            "for" => Kw::For,
            "in" => Kw::In,
            "return" => Kw::Return,
            "fail" => Kw::Fail,
            "true" => Kw::True,
            "false" => Kw::False,
            "null" => Kw::Null,
            "and" => Kw::And,
            "or" => Kw::Or,
            "not" => Kw::Not,
            "ensure" => Kw::Ensure,
            "rule" => Kw::Rule,
            "state" => Kw::State,
            "tools" => Kw::Tools,
            "serve" => Kw::Serve,
            _ => return None,
        })
    }

    pub fn is_reserved(self) -> bool {
        matches!(
            self,
            Kw::Ensure | Kw::Rule | Kw::State | Kw::Tools | Kw::Serve
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kw::Module => "module",
            Kw::Use => "use",
            Kw::From => "from",
            Kw::Provider => "provider",
            Kw::Type => "type",
            Kw::Enum => "enum",
            Kw::Knowledge => "knowledge",
            Kw::Fn => "fn",
            Kw::Step => "step",
            Kw::Using => "using",
            Kw::With => "with",
            Kw::Let => "let",
            Kw::If => "if",
            Kw::Else => "else",
            Kw::Match => "match",
            Kw::For => "for",
            Kw::In => "in",
            Kw::Return => "return",
            Kw::Fail => "fail",
            Kw::True => "true",
            Kw::False => "false",
            Kw::Null => "null",
            Kw::And => "and",
            Kw::Or => "or",
            Kw::Not => "not",
            Kw::Ensure => "ensure",
            Kw::Rule => "rule",
            Kw::State => "state",
            Kw::Tools => "tools",
            Kw::Serve => "serve",
        }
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
        let mut ascii = true;
        for ch in self.src[self.pos..].chars() {
            if ch == '_' || ch.is_alphanumeric() {
                ascii &= ch.is_ascii();
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        let text = &self.src[start..self.pos];
        if !ascii {
            self.diags.push(
                Diagnostic::error("E0002", self.span(start, self.pos), format!("identifier `{text}` is not ASCII"))
                    .with_note("names in the structure must be ASCII; write non-English text inside prompts and descriptions instead"),
            );
        }
        let tok = match Kw::from_str(text) {
            Some(k) => Tok::Kw(k),
            None => Tok::Ident(text.to_string()),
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

    /// If the logical line just lexed is a `step ...:` header, capture the
    /// following indented block verbatim as a prompt.
    fn maybe_prompt(&mut self, first: usize) {
        let toks = &self.tokens[first..];
        let is_header = matches!(
            toks.iter()
                .find(|t| t.tok != Tok::Indent && t.tok != Tok::Dedent)
                .map(|t| &t.tok),
            Some(Tok::Kw(Kw::Step))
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
                (!t.trim().is_empty()).then(|| l.len() - t.len())
            })
            .min()
            .unwrap_or(0);
        let text = lines
            .iter()
            .map(|&(s, e)| {
                let l = self.src[s..e].trim_end_matches('\r');
                if l.len() >= common { &l[common..] } else { "" }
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
        let src = "fn f(x: T) -> U:\n    step s(x) -> U:\n        # not a comment\n        Xin chào {x} -> \"quoted\"\n\n          indented more\n    return s\n";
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
        assert!(t.contains(&Tok::Kw(Kw::Return)));
    }

    #[test]
    fn newlines_inside_brackets_are_ignored() {
        let t = toks("module M\nprovider p = f({\n    a: 1,\n    b: 2\n})\n");
        assert_eq!(t.iter().filter(|t| **t == Tok::Newline).count(), 2);
        assert!(!t.contains(&Tok::Indent));
    }

    #[test]
    fn non_ascii_identifier_is_an_error() {
        let (_, d) = lex(FileId(0), "fn đặt_hàng() -> T:\n");
        assert_eq!(d[0].code, "E0002");
    }

    #[test]
    fn numbers_with_underscores() {
        let t = toks("1_000_000 1.5\n");
        assert_eq!(t[0], Tok::Int(1_000_000));
        assert_eq!(t[1], Tok::Float(1.5));
    }
}
