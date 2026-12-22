//! Syntax highlighting from the real lexer.
//!
//! [`spans`] lexes a file with the prom lexer (`selfhost/lexer.prom`, the
//! one `prom` reads programs with, spec/typed.md §6.59) and returns what to
//! color and where, so the playground editor and the website's code blocks
//! use exactly the rules of `spec/tokens.md`: keywords, strings and their
//! escapes, numbers, comments, and the verbatim prompt blocks under
//! `ask ...:`.
//!
//! Contextual words (`as`, `gives`, `answer`, `one of`, `with`, `to`, ...;
//! core.md §9) are `name` tokens to the lexer. They are colored as keywords
//! only in the positions where the parser reads them as such, found here
//! from the tokens around them; the same word elsewhere stays a plain name.
//! The built-in types `text`, `number` and `integer` are colored as types
//! after `as`, `gives`, `answer is`, `list of`, and in `field: type` lines;
//! `list of` itself too.

use prom::ast_read::Spanned as Token;
use prom::selfhost;

/// What a token is, for coloring: its kind as the prom lexer gives it
/// (`spec/tokens.md`), with the word or symbol where it matters.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Tok<'t> {
    /// A keyword, as written.
    Kw(&'t str),
    /// A name.
    Ident(&'t str),
    Str,
    Num,
    /// A prompt block; `false` for the empty one of an `ask` without one.
    Prompt(bool),
    /// A symbol, as written: `,`, `:`, `(`, ...
    Sym(&'t str),
    Newline,
    Indent,
    Dedent,
    Eof,
}

/// What `t` is ([`Tok`]).
fn tok(t: &Token) -> Tok<'_> {
    match t.kind {
        "keyword" => Tok::Kw(&t.text),
        "name" => Tok::Ident(&t.text),
        "text" => Tok::Str,
        "integer" | "number" => Tok::Num,
        "prompt" => Tok::Prompt(!t.text.is_empty()),
        "newline" => Tok::Newline,
        "indent" => Tok::Indent,
        "dedent" => Tok::Dedent,
        "eof" => Tok::Eof,
        _ => Tok::Sym(&t.text),
    }
}

/// The words reserved for future use (spec/stability.md): keyword tokens
/// that are an error.
fn reserved(word: &str) -> bool {
    matches!(word, "break" | "ensure" | "wait")
}

/// The tokens of `src`: none when the prom lexer fails (never, but for a
/// bug in it), and the file is shown plain.
fn lex(src: &str) -> Vec<Token> {
    selfhost::tokens(src).unwrap_or_default()
}

/// What a span is. The number is what the page receives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Class {
    /// A keyword (`flow`, `ask`, `when`, `yes`, ...).
    Keyword = 1,
    /// A contextual word in its own position (`gives`, `answer`, `with`, ...).
    Contextual = 2,
    /// A built-in type in a type position.
    Type = 3,
    /// A string literal.
    Text = 4,
    /// An escape inside a string literal: `\"`, `\n`, `\u{1F600}`.
    Escape = 5,
    /// An integer or decimal number.
    Number = 6,
    /// A `#` comment.
    Comment = 7,
    /// A verbatim prompt block.
    Prompt = 8,
    /// A word reserved for future use (`break`, `ensure`, `wait`): an error.
    Reserved = 9,
    /// Something the lexer rejects: an unknown escape, a stray character.
    Invalid = 10,
}

impl Class {
    /// The CSS class the website uses for this kind of span.
    pub fn css(self) -> &'static str {
        match self {
            Class::Keyword | Class::Contextual => "kw",
            Class::Type => "ty",
            Class::Text => "st",
            Class::Escape => "es",
            Class::Number => "nu",
            Class::Comment => "cm",
            Class::Prompt => "pr",
            Class::Reserved => "rs",
            Class::Invalid => "er",
        }
    }
}

/// One colored range, in **bytes** of the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub class: Class,
    pub start: usize,
    pub end: usize,
}

/// The colored ranges of `src`, in order, not overlapping. Text between them
/// (names, symbols, white space) is shown plain.
pub fn spans(src: &str) -> Vec<Span> {
    let tokens = lex(src);
    let contextual = contextual_words(&tokens);
    let mut out = vec![];
    let mut pos = 0;
    for (i, t) in tokens.iter().enumerate() {
        let (start, end) = (t.start, t.end);
        if start > pos {
            gap(src, pos, start, &mut out);
        }
        let class = match tok(t) {
            Tok::Kw(k) if reserved(k) => Some(Class::Reserved),
            Tok::Kw(_) => Some(Class::Keyword),
            Tok::Str => {
                string(src, start, end, &mut out);
                None
            }
            Tok::Num => Some(Class::Number),
            Tok::Prompt(true) => Some(Class::Prompt),
            Tok::Ident(_) => contextual[i],
            _ => None,
        };
        if let Some(class) = class
            && end > start
        {
            out.push(Span { class, start, end });
        }
        pos = pos.max(end);
    }
    if pos < src.len() {
        gap(src, pos, src.len(), &mut out);
    }
    out
}

/// The same ranges for the page: `[class, start, end, ...]`, offsets in
/// UTF-16 code units, which is how JavaScript indexes a string.
pub fn utf16(src: &str) -> Vec<u32> {
    let spans = spans(src);
    // Byte offset -> UTF-16 offset, for every character boundary.
    let mut at = vec![0u32; src.len() + 1];
    let mut n = 0u32;
    for (b, c) in src.char_indices() {
        at[b] = n;
        n += c.len_utf16() as u32;
    }
    at[src.len()] = n;
    let mut out = Vec::with_capacity(spans.len() * 3);
    for s in spans {
        out.extend([s.class as u32, at[s.start], at[s.end]]);
    }
    out
}

/// Text the lexer skipped: white space, comments, characters it rejected.
fn gap(src: &str, start: usize, end: usize, out: &mut Vec<Span>) {
    let text = &src[start..end];
    let mut i = 0;
    while i < text.len() {
        let c = text[i..].chars().next().unwrap_or(' ');
        if c == '#' {
            let stop = text[i..].find('\n').map_or(text.len(), |n| i + n);
            let stop = i + text[i..stop].trim_end_matches('\r').len();
            out.push(Span {
                class: Class::Comment,
                start: start + i,
                end: start + stop,
            });
            i = stop;
            continue;
        }
        if !c.is_whitespace() && c != '\u{feff}' {
            out.push(Span {
                class: Class::Invalid,
                start: start + i,
                end: start + i + c.len_utf8(),
            });
        }
        i += c.len_utf8();
    }
}

/// A string literal, split around its escapes.
fn string(src: &str, start: usize, end: usize, out: &mut Vec<Span>) {
    let text = &src[start..end];
    let mut from = 0;
    let mut i = 0;
    let bytes = text.as_bytes();
    let piece = |class, a: usize, b: usize, out: &mut Vec<Span>| {
        if b > a {
            out.push(Span {
                class,
                start: start + a,
                end: start + b,
            });
        }
    };
    while i < bytes.len() {
        if bytes[i] != b'\\' || i == 0 {
            i += 1;
            continue;
        }
        let len = escape_len(&text[i..]);
        piece(Class::Text, from, i, out);
        match len {
            Some(n) => {
                piece(Class::Escape, i, i + n, out);
                i += n;
            }
            None => {
                // Unknown escape: the `\` and the character after it.
                let n = 1 + text[i + 1..].chars().next().map_or(0, char::len_utf8);
                piece(Class::Invalid, i, i + n, out);
                i += n;
            }
        }
        from = i;
    }
    piece(Class::Text, from, text.len(), out);
}

/// The length of the escape at the start of `s` (which starts with `\`), or
/// `None` if it is not one the lexer accepts (spec/tokens.md §2.3).
fn escape_len(s: &str) -> Option<usize> {
    match s.as_bytes().get(1)? {
        b'"' | b'\\' | b'n' | b't' | b'r' => Some(2),
        b'u' => {
            let rest = s.get(2..)?.strip_prefix('{')?;
            let close = rest.find('}')?;
            let hex = &rest[..close];
            let ok = (1..=6).contains(&hex.len())
                && hex.bytes().all(|b| b.is_ascii_hexdigit())
                && u32::from_str_radix(hex, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .is_some();
            ok.then_some(3 + close + 1)
        }
        _ => None,
    }
}

/// For each token: the class of a contextual word or built-in type in its
/// position, `None` for everything else.
fn contextual_words(tokens: &[Token]) -> Vec<Option<Class>> {
    let mut out = vec![None; tokens.len()];
    // One logical line at a time, without layout tokens.
    let mut line: Vec<usize> = vec![];
    for (i, t) in tokens.iter().enumerate() {
        match tok(t) {
            Tok::Indent | Tok::Dedent | Tok::Prompt(_) => {}
            Tok::Newline | Tok::Eof => {
                classify_line(tokens, &line, &mut out);
                line.clear();
            }
            _ => line.push(i),
        }
    }
    out
}

fn classify_line(tokens: &[Token], line: &[usize], out: &mut [Option<Class>]) {
    let tok = |j: usize| line.get(j).map(|&k| tok(&tokens[k]));
    let word = |j: usize| match tok(j) {
        Some(Tok::Ident(s)) => Some(s),
        _ => None,
    };
    let kw = |j: usize, k: &str| tok(j) == Some(Tok::Kw(k));
    let is_name = |j: usize| matches!(tok(j), Some(Tok::Ident(_)));
    let first = |k: &str| kw(0, k);
    let mut ctx = vec![false; line.len()];

    for i in 0..line.len() {
        let Some(w) = word(i) else { continue };
        let prev = |n: usize| i.checked_sub(n).and_then(&tok);
        let prev_word = |n: usize| i.checked_sub(n).and_then(&word);
        let after_comma = prev(1) == Some(Tok::Sym(","));
        let yes = match w {
            // `message as text`, `use billing as b`
            "as" => i > 0 && is_name(i - 1) && (is_name(i + 1) || kw(i + 1, "yes")),
            // `, gives text`, `, using fast`, `email: text, optional`
            "gives" | "using" => after_comma,
            "optional" => {
                after_comma && matches!(tok(i + 1), None | Some(Tok::Sym(",")) | Some(Tok::Str))
            }
            // `, answer is ...`
            "answer" => after_comma && kw(i + 1, "is"),
            // `is one of`, `list of`
            "one" => i > 0 && kw(i - 1, "is") && word(i + 1) == Some("of"),
            "list" => word(i + 1) == Some("of") && tok(i + 2).is_some(),
            "of" => matches!(prev_word(1), Some("one" | "list")) && ctx[i - 1],
            // `ask topic about ticket`
            "about" => first("ask") && i == 2,
            // `finish with`, `stop with`, `, with prices`, `run x with y: 1`
            "with" => {
                after_comma
                    || matches!(prev(1), Some(Tok::Kw("finish" | "stop")))
                    || (i > 0
                        && (is_name(i - 1) || prev(1) == Some(Tok::Sym(")")))
                        && (0..i).any(|j| word(j) == Some("run") && ctx[j]))
            }
            // `hand over to`
            "hand" => word(i + 1) == Some("over") && word(i + 2) == Some("to"),
            "over" => prev_word(1) == Some("hand") && ctx[i - 1],
            "to" => {
                (prev_word(1) == Some("over") && ctx[i - 1])
                    // `set x to`, `add x to`, `add to list:`; the first `to`
                    // that is not the name being set
                    || ((first("set") || first("add"))
                        && (i >= 2 || first("add"))
                        && !(1..i).any(|j| ctx[j] && word(j) == Some("to"))
                        && !(i == 1 && first("set")))
                    // `for each n from 1 to 10`
                    || (first("for") && (0..i).any(|j| ctx[j] && word(j) == Some("from")))
            }
            // `for each x in`, `for each n from`
            "each" => i > 0 && kw(i - 1, "for"),
            "in" => first("for") && word(1) == Some("each") && i == 3,
            "from" => {
                (first("for") && word(1) == Some("each") && i == 3)
                    || (first("knowledge") && i == 2)
            }
            // `set r to run billing.handle`, `run x with ...`
            "run" => {
                is_name(i + 1)
                    && match prev(1) {
                        None => true,
                        Some(Tok::Sym("(" | "[" | "," | ":")) => true,
                        Some(Tok::Kw("and" | "or" | "not" | "is" | "if")) => true,
                        Some(Tok::Ident(s)) => matches!(s, "to" | "with" | "in") && ctx[i - 1],
                        _ => false,
                    }
            }
            // `pretend account is office then software`
            "then" => first("pretend") && i > 1,
            // `expect steps: ...`
            "steps" => i > 0 && kw(i - 1, "expect"),
            // `repeat while ...`
            "while" => i > 0 && kw(i - 1, "repeat"),
            // `ticket has:`
            "has" => i == 1 && is_name(0) && tok(2) == Some(Tok::Sym(":")),
            _ => false,
        };
        if yes {
            ctx[i] = true;
            // `list of` is part of a type, like the `text` after it.
            let part_of_type = w == "list" || (w == "of" && prev_word(1) == Some("list"));
            out[line[i]] = Some(if part_of_type {
                Class::Type
            } else {
                Class::Contextual
            });
            continue;
        }
        if matches!(w, "text" | "number" | "integer") {
            let typed = match prev(1) {
                Some(Tok::Ident(s)) => matches!(s, "as" | "gives" | "of") && ctx[i - 1],
                Some(Tok::Kw("is")) => prev_word(2) == Some("answer") && ctx[i - 2],
                // `email: text` in a record type
                Some(Tok::Sym(":")) => i == 2 && is_name(0),
                _ => false,
            };
            if typed {
                out[line[i]] = Some(Class::Type);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(class, text)` for each span.
    fn show(src: &str) -> Vec<(&'static str, &str)> {
        spans(src)
            .into_iter()
            .map(|s| (s.class.css(), &src[s.start..s.end]))
            .collect()
    }

    fn class_of(src: &str, text: &str) -> Vec<&'static str> {
        show(src)
            .into_iter()
            .filter(|(_, t)| *t == text)
            .map(|(c, _)| c)
            .collect()
    }

    #[test]
    fn prompt_blocks_are_one_span() {
        let src = "flow f, gives text:\n    ask a, answer is text:\n        when you finish, stop # here\n        \"x\"\n    finish with a\n";
        let s = show(src);
        assert!(s.contains(&("pr", "        when you finish, stop # here\n        \"x\"")));
        // Nothing inside the block is colored on its own.
        assert_eq!(class_of(src, "when"), Vec::<&str>::new());
        assert_eq!(class_of(src, "finish"), ["kw"]);
    }

    #[test]
    fn contextual_words_only_in_position() {
        let src = "flow reply message as text, gives text:\n    set with to 3\n    set to to with\n    finish with to\n";
        let s = show(src);
        assert_eq!(
            s.iter()
                .filter(|(_, t)| *t == "with")
                .map(|(c, _)| *c)
                .collect::<Vec<_>>(),
            ["kw"]
        );
        assert_eq!(class_of(src, "to"), ["kw", "kw"]);
        assert_eq!(class_of(src, "as"), ["kw"]);
        assert_eq!(class_of(src, "gives"), ["kw"]);
        assert_eq!(class_of(src, "text"), ["ty", "ty"]);
    }

    #[test]
    fn answer_one_of_and_with() {
        let src = "ask kind about message, answer is one of a, b, using fast, with prices:\n    Pick.\nhand over to billing.handle\nset r to run x with y: 1\n";
        for w in [
            "about", "answer", "one", "of", "using", "with", "hand", "over", "to", "run",
        ] {
            assert!(
                class_of(src, w).iter().all(|c| *c == "kw") && !class_of(src, w).is_empty(),
                "{w}: {:?}",
                show(src)
            );
        }
    }

    #[test]
    fn loops_and_records() {
        let src = "ticket has:\n    tags: list of text\n    email: text, optional\nfor each n from 1 to 10:\n    for each x in items:\n        repeat while yes:\n            add x to out\n";
        assert_eq!(class_of(src, "list"), ["ty"]);
        assert_eq!(class_of(src, "of"), ["ty"]);
        for w in ["has", "optional", "each", "from", "in", "while"] {
            assert_eq!(class_of(src, w).first(), Some(&"kw"), "{w}");
        }
        assert_eq!(class_of(src, "to"), ["kw", "kw"]);
        assert_eq!(class_of(src, "text"), ["ty", "ty"]);
    }

    #[test]
    fn strings_escapes_numbers_comments() {
        let src = "set a to \"x\\\"y\\u{1F600}\\q\" # note\nset b to 1_000.5\n";
        assert_eq!(
            show(src),
            [
                ("kw", "set"),
                ("kw", "to"),
                ("st", "\"x"),
                ("es", "\\\""),
                ("st", "y"),
                ("es", "\\u{1F600}"),
                ("er", "\\q"),
                ("st", "\""),
                ("cm", "# note"),
                ("kw", "set"),
                ("kw", "to"),
                ("nu", "1_000.5"),
            ]
        );
    }

    #[test]
    fn reserved_and_stray_characters() {
        assert_eq!(show("wait @"), [("rs", "wait"), ("er", "@")]);
    }

    #[test]
    fn utf16_offsets() {
        // `chủ` is 3 characters, 4 bytes; the emoji is 2 UTF-16 units.
        let src = "set chủ to \"😀\"";
        let u = utf16(src);
        assert_eq!(u, [1, 0, 3, 2, 8, 10, 4, 11, 15]);
    }

    /// Every `.prom` file in the repository: spans in order, not
    /// overlapping, on character boundaries, and every prompt token colored.
    #[test]
    fn every_file_in_the_repository() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() && !p.ends_with("target") && !p.ends_with(".git") {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "prom") {
                    out.push(p);
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut files = vec![];
        for d in ["examples", "selfhost", "tests"] {
            walk(&root.join(d), &mut files);
        }
        assert!(files.len() > 20, "{files:?}");
        for f in files {
            let src = std::fs::read_to_string(&f).unwrap();
            let spans = spans(&src);
            let mut pos = 0;
            for s in &spans {
                assert!(s.start >= pos && s.end > s.start, "{f:?}: {s:?}");
                assert!(src.is_char_boundary(s.start) && src.is_char_boundary(s.end));
                pos = s.end;
            }
            let prompts = lex(&src)
                .iter()
                .filter(|t| tok(t) == Tok::Prompt(true))
                .count();
            let colored = spans.iter().filter(|s| s.class == Class::Prompt).count();
            assert_eq!(prompts, colored, "{f:?}");
        }
    }
}
