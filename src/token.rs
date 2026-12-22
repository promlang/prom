//! The tokens of a `.prom` file and the words of the language: what the
//! Rust lexer (`src/lexer.rs`) gives, and what the lexer written in prom
//! (`selfhost/lexer.prom`) gives read back (`prom tokens`, `prom fmt`,
//! `ast_dump`, `ast_read`). Kept apart from the Rust lexer so that removing
//! it (PROM-123) leaves them (spec/typed.md §6.60).

use crate::span::Span;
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
    pub(crate) fn from_str(s: &str) -> Option<Kw> {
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

/// The symbol token written `text` ([`punct`] the other way round).
pub fn symbol(text: &str) -> Option<Tok> {
    Some(match text {
        "(" => Tok::LParen,
        ")" => Tok::RParen,
        "[" => Tok::LBracket,
        "]" => Tok::RBracket,
        "{" => Tok::LBrace,
        "}" => Tok::RBrace,
        "," => Tok::Comma,
        ":" => Tok::Colon,
        "." => Tok::Dot,
        "->" => Tok::Arrow,
        ">" => Tok::Gt,
        ">=" => Tok::Ge,
        "<" => Tok::Lt,
        "<=" => Tok::Le,
        "==" => Tok::EqEq,
        "!=" => Tok::Ne,
        "=" => Tok::Eq,
        "+" => Tok::Plus,
        "-" => Tok::Minus,
        "*" => Tok::Star,
        "/" => Tok::Slash,
        "?" => Tok::Question,
        _ => return None,
    })
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

/// The `{XXXX}` part of a `\u{XXXX}` escape at the start of `rest`: 1 to 6
/// hex digits naming a Unicode scalar value. Gives the character and how many
/// bytes the braces and digits take, or `None` when it is not valid.
pub fn unicode_escape(rest: &str) -> Option<(char, usize)> {
    let body = rest.strip_prefix('{')?;
    let close = body.find('}')?;
    let digits = &body[..close];
    if digits.is_empty() || digits.len() > 6 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let c = char::from_u32(u32::from_str_radix(digits, 16).ok()?)?;
    Some((c, close + 2))
}

/// Whether `s` is read as one name and nothing else: a letter or `_`, then
/// letters, digits, `_` and combining marks, already in NFC (names are
/// compared in NFC), and not a keyword. What the lexer reads as a name
/// token whose text is all of `s` (`ast::label_text`).
pub fn is_plain_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let starts =
        first == '_' || first.is_ascii_alphabetic() || (!first.is_ascii() && first.is_alphabetic());
    starts
        && chars.all(|c| c == '_' || c.is_alphanumeric() || is_combining_mark(c))
        && (s.is_ascii() || unicode_normalization::is_nfc(s))
        && !is_keyword(s)
}
