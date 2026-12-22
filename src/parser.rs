//! Recursive-descent parser for the structure of a `.prom` file (spec 0.1).
//!
//! Errors are collected, not thrown: on a bad line the parser skips to the
//! next line (and over any block indented under it) and keeps going, so one
//! run reports as many problems as possible. A language server needs the same.

use crate::ast::*;
use crate::diag::Diagnostic;
use crate::lexer::{Kw, Tok, Token};
use crate::span::Span;

pub fn parse(tokens: Vec<Token>) -> (File, Vec<Diagnostic>) {
    parse_with(tokens, false)
}

/// [`parse`], but a `run` inside a larger value is read without an error
/// (E0117), as it was before prom 0.16: `prom fmt` reads old programs this
/// way to move each such `run` to a line of its own.
pub fn parse_lenient(tokens: Vec<Token>) -> (File, Vec<Diagnostic>) {
    parse_with(tokens, true)
}

fn parse_with(tokens: Vec<Token>, lenient: bool) -> (File, Vec<Diagnostic>) {
    #[cfg(prom_stage0)]
    crate::not_while_building("the Rust parser");
    #[cfg(target_arch = "wasm32")]
    crate::not_in_the_browser("the Rust parser");
    let mut p = Parser {
        tokens,
        pos: 0,
        diags: vec![],
        whole_at: None,
        in_list: false,
        parens: 0,
        whole_run: None,
        lenient,
        no_field_of: false,
    };
    let file = p.file();
    (file, p.diags)
}

/// The built-ins, each with the phrase it is written with (spec/core.md
/// §5.8): what the warning on an old call `name(...)` (W0120) suggests.
/// The parser reads each phrase as a call of the built-in, so nothing after
/// it knows how the call was written.
pub const BUILTIN_PHRASES: &[(&str, &str)] = &[
    ("count", "`count of x`"),
    ("sum", "`sum of field in list`"),
    ("length", "`length of t`"),
    ("characters", "`characters of t`"),
    (
        "part",
        "`characters a to b of t`, or on a list `items a to b of list`",
    ),
    ("starts_with", "`t starts with p`"),
    ("ends_with", "`t ends with p`"),
    ("contains", "`t contains p`"),
    ("split", "`t split by s`"),
    ("lines", "`lines of t`"),
    ("join", "`list joined with s`"),
    ("trim", "`t trimmed`"),
    ("lower", "`t lowercased`"),
    ("upper", "`t uppercased`"),
    ("text_of", "`x as text`"),
    ("number_of", "`t as number`"),
    ("integer_of", "`t as integer`"),
    ("item", "`list[i]`"),
    ("first", "`first of list`"),
    ("last", "`last of list`"),
    ("read_file", "`read file path`"),
    ("is_letter", "`c is a letter`"),
    ("is_numeric", "`c is a digit`"),
    ("is_mark", "`c is a mark`"),
    ("normalize", "`t normalized`"),
    ("decompose", "`t decomposed`"),
    ("character_of", "`character of n`"),
    ("keys", "`keys of t`"),
    ("value_or", "`x otherwise d`"),
    ("sort", "`list sorted`, or `list sorted by field`"),
    ("div", "`a div b`"),
    ("rem", "`a mod b`"),
];

/// The phrase a built-in is written with, if `name` is one.
pub fn builtin_phrase(name: &str) -> Option<&'static str> {
    BUILTIN_PHRASES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, p)| *p)
}

/// Words that go on a value already read (`x as text`, `l sorted`, `a div
/// b`, `t starts with p`, ...), or that end one (`to`, `of`, `in`, ...).
/// Right after `characters`, `items` or `read file`, such a word means
/// those are names, not the start of a phrase.
pub fn continues_a_value(w: &str) -> bool {
    matches!(
        w,
        "of" | "to"
            | "in"
            | "by"
            | "with"
            | "as"
            | "has"
            | "from"
            | "then"
            | "using"
            | "about"
            | "while"
            | "trimmed"
            | "sorted"
            | "split"
            | "joined"
            | "lowercased"
            | "uppercased"
            | "normalized"
            | "decomposed"
            | "div"
            | "mod"
            | "starts"
            | "ends"
            | "contains"
    )
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    diags: Vec<Diagnostic>,
    /// Where a value that fills a whole position starts (the value of `set`,
    /// `finish with`, an `if` condition, the inside of `(...)`), and whether
    /// that position is a condition. Only there can `run ... with` go without
    /// parentheses (spec §5.6).
    whole_at: Option<(usize, Whole)>,
    /// Inside a list of values separated by commas (the values of a call,
    /// `[...]`, `{...}`, the arguments of `run ... with`), where a comma
    /// belongs to that list, not to `is one of`.
    in_list: bool,
    /// How many `(` are open around the value being read: a `run` inside
    /// them is inside a larger value.
    parens: usize,
    /// A `run` read at the start of a whole value, to check once the value
    /// is read that the `run` is all of it (E0117).
    whole_run: Option<(Span, String, bool)>,
    /// Read a `run` inside a larger value without an error ([`parse_lenient`]).
    lenient: bool,
    /// Inside a position of `item i of l` or `characters a to b of t`: a
    /// name followed by `of` is a name there, the `of` ends the position.
    /// A field written in words needs parentheses there: `item (pos of p)
    /// of l`. Parentheses, `[...]` and `{...}` read field phrases again.
    no_field_of: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Whole {
    /// The value of a line: arguments of `run` take the rest of it.
    Value,
    /// A condition: arguments of `run` stop at a comparison, `and` and `or`.
    Condition,
}

/// Marker for "an error was already reported, unwind to the line level".
struct Bail;
type PResult<T> = Result<T, Bail>;

impl Parser {
    // ---------- token helpers ----------

    fn peek(&self) -> &Tok {
        &self.tokens[self.pos].tok
    }

    fn peek_at(&self, n: usize) -> &Tok {
        let i = (self.pos + n).min(self.tokens.len() - 1);
        &self.tokens[i].tok
    }

    fn span(&self) -> Span {
        self.tokens[self.pos].span
    }

    fn prev_span(&self) -> Span {
        self.tokens[self.pos.saturating_sub(1)].span
    }

    /// The last token read that holds text: not the end of a line, the start
    /// or end of a block, or the empty prompt of an `ask` with none. Where a
    /// node ends (`spec/ast.md` §2).
    fn last_read(&self) -> Span {
        let mut i = self.pos;
        while i > 0 {
            i -= 1;
            match &self.tokens[i].tok {
                Tok::Newline | Tok::Indent | Tok::Dedent | Tok::Eof => {}
                Tok::Prompt(text) if text.is_empty() => {}
                _ => return self.tokens[i].span,
            }
        }
        self.tokens[0].span
    }

    fn bump(&mut self) -> Token {
        let t = self.tokens[self.pos].clone();
        if self.pos < self.tokens.len() - 1 {
            self.pos += 1;
        }
        t
    }

    fn at(&self, t: &Tok) -> bool {
        self.peek() == t
    }

    fn at_kw(&self, k: Kw) -> bool {
        *self.peek() == Tok::Kw(k)
    }

    /// Contextual keyword: an identifier spelled `w`.
    fn at_word(&self, w: &str) -> bool {
        matches!(self.peek(), Tok::Ident(n) if n == w)
    }

    fn word_at(&self, n: usize, w: &str) -> bool {
        matches!(self.peek_at(n), Tok::Ident(x) if x == w)
    }

    fn eat(&mut self, t: &Tok) -> bool {
        if self.at(t) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn eat_kw(&mut self, k: Kw) -> bool {
        self.eat(&Tok::Kw(k))
    }

    fn eat_word(&mut self, w: &str) -> bool {
        if self.at_word(w) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn error_here(&mut self, expected: &str) -> Bail {
        let found = self.peek().describe();
        let span = self.span();
        self.diags.push(Diagnostic::error(
            "E0100",
            span,
            format!("expected {expected}, found {found}"),
        ));
        Bail
    }

    fn expect(&mut self, t: Tok) -> PResult<Span> {
        if self.at(&t) {
            Ok(self.bump().span)
        } else {
            Err(self.error_here(&t.describe()))
        }
    }

    fn expect_kw(&mut self, k: Kw) -> PResult<Span> {
        self.expect(Tok::Kw(k))
    }

    fn expect_word(&mut self, w: &str) -> PResult<Span> {
        if self.at_word(w) {
            Ok(self.bump().span)
        } else {
            Err(self.error_here(&format!("`{w}`")))
        }
    }

    fn ident(&mut self) -> PResult<Ident> {
        match self.peek().clone() {
            Tok::Ident(name) => {
                let span = self.bump().span;
                Ok(Ident { name, span })
            }
            Tok::Kw(k) if k.is_reserved() => Err(self.reserved(k)),
            Tok::Kw(k) => {
                let span = self.span();
                self.diags.push(
                    Diagnostic::error(
                        "E0102",
                        span,
                        format!("`{}` is a keyword and cannot be used as a name", k.as_str()),
                    )
                    .with_note(
                        "pick another name, for example by adding a word: `my_{}`"
                            .replace("{}", k.as_str()),
                    ),
                );
                Err(Bail)
            }
            _ => Err(self.error_here("a name")),
        }
    }

    /// A word reserved for future use (spec/stability.md §4.3), wherever it
    /// appears: as a name, a value or the start of a line. Same code as a
    /// keyword used as a name, E0102.
    fn reserved(&mut self, k: Kw) -> Bail {
        let span = self.span();
        self.diags.push(
            Diagnostic::error(
                "E0102",
                span,
                format!("`{}` is reserved for future use", k.as_str()),
            )
            .with_note(format!(
                "prom keeps `{0}` free so a later version can give it a meaning without breaking programs; if it is a name, pick another one, for example `my_{0}`",
                k.as_str()
            )),
        );
        Bail
    }

    fn qual_name(&mut self) -> PResult<QualName> {
        let first = self.ident()?;
        let mut span = first.span;
        let mut parts = vec![first];
        while self.at(&Tok::Dot) && matches!(self.peek_at(1), Tok::Ident(_)) {
            self.bump();
            let next = self.ident()?;
            span = span.to(next.span);
            parts.push(next);
        }
        Ok(QualName { parts, span })
    }

    fn end_of_line(&mut self) -> PResult<()> {
        if self.eat(&Tok::Newline) || self.at(&Tok::Eof) || self.at(&Tok::Dedent) {
            Ok(())
        } else {
            Err(self.error_here("end of line"))
        }
    }

    /// Skip the rest of the current line, and any block indented under it.
    fn recover_line(&mut self) {
        while !matches!(self.peek(), Tok::Newline | Tok::Eof | Tok::Dedent) {
            self.bump();
        }
        self.eat(&Tok::Newline);
        while matches!(self.peek(), Tok::Indent | Tok::Prompt(_)) {
            if self.at(&Tok::Indent) {
                self.skip_block();
            } else {
                self.bump();
                self.eat(&Tok::Newline);
            }
        }
    }

    fn skip_block(&mut self) {
        let mut depth = 0;
        loop {
            match self.peek() {
                Tok::Indent => depth += 1,
                Tok::Dedent => {
                    depth -= 1;
                    if depth == 0 {
                        self.bump();
                        return;
                    }
                }
                Tok::Eof => return,
                _ => {}
            }
            self.bump();
        }
    }

    /// Run `item` for each line of an indented block. Expects to be right
    /// after the `:` that opens the block.
    fn indented<T>(&mut self, mut item: impl FnMut(&mut Self) -> PResult<T>) -> PResult<Vec<T>> {
        self.expect(Tok::Newline)?;
        if !self.at(&Tok::Indent) {
            return Err(self.error_here("an indented block"));
        }
        self.bump();
        let mut out = vec![];
        while !self.at(&Tok::Dedent) && !self.at(&Tok::Eof) {
            if self.eat(&Tok::Newline) {
                continue;
            }
            match item(self) {
                Ok(x) => out.push(x),
                Err(Bail) => self.recover_line(),
            }
        }
        self.eat(&Tok::Dedent);
        Ok(out)
    }

    // ---------- file & declarations ----------

    fn file(&mut self) -> File {
        let mut decls = vec![];
        while !self.at(&Tok::Eof) {
            if self.eat(&Tok::Newline) {
                continue;
            }
            if self.at(&Tok::Indent) {
                self.diags.push(Diagnostic::error(
                    "E0103",
                    self.span(),
                    "unexpected indentation at top level",
                ));
                self.skip_block();
                continue;
            }
            // A block end with no block open: recovery skipped the `indent`
            // that opened it as part of a bad line, after an error was
            // reported. Without this the loop would never move past it.
            if self.eat(&Tok::Dedent) {
                continue;
            }
            match self.decl() {
                Ok(d) => decls.push(d),
                Err(Bail) => self.recover_line(),
            }
        }
        File { decls }
    }

    fn decl(&mut self) -> PResult<Decl> {
        match self.peek() {
            Tok::Kw(Kw::Use) => self.use_decl().map(Decl::Use),
            Tok::Kw(Kw::Knowledge) => self.knowledge_decl().map(Decl::Knowledge),
            Tok::Kw(Kw::Flow) => self.flow_decl().map(Decl::Flow),
            Tok::Kw(Kw::Test) => self.test_decl().map(Decl::Test),
            Tok::Ident(_) if self.word_at(1, "has") => self.record_decl().map(Decl::Record),
            Tok::Ident(_) if *self.peek_at(1) == Tok::Kw(Kw::Is) && self.word_at(2, "one") => self.choice_decl().map(Decl::Choice),
            Tok::Kw(k) if k.is_reserved() => {
                let k = *k;
                Err(self.reserved(k))
            }
            Tok::Kw(k @ (Kw::Ask | Kw::Set | Kw::When | Kw::If | Kw::Finish | Kw::Stop)) => {
                let k = *k;
                self.diags.push(
                    Diagnostic::error("E0114", self.span(), format!("`{}` can only be used inside a flow", k.as_str()))
                        .with_note("start a flow with `flow <name> <inputs>, gives <type>:` and indent the steps under it"),
                );
                Err(Bail)
            }
            _ => Err(self.error_here("a declaration (`flow`, `test`, `use`, `knowledge`, `<name> has:` or `<name> is one of:`)")),
        }
    }

    /// A file or folder name inside a `use` path: `refund-policy`, `v2`.
    fn path_segment(&mut self) -> PResult<Ident> {
        let mut seg = match self.peek().clone() {
            Tok::Ident(n) => Ident {
                name: n,
                span: self.bump().span,
            },
            Tok::Int(n) => Ident {
                name: n.to_string(),
                span: self.bump().span,
            },
            _ => return Err(self.error_here("a folder or file name")),
        };
        while self.at(&Tok::Minus) {
            self.bump();
            let next = match self.peek().clone() {
                Tok::Ident(n) => Ident {
                    name: n,
                    span: self.bump().span,
                },
                Tok::Int(n) => Ident {
                    name: n.to_string(),
                    span: self.bump().span,
                },
                _ => return Err(self.error_here("a name after `-`")),
            };
            seg = Ident {
                name: format!("{}-{}", seg.name, next.name),
                span: seg.span.to(next.span),
            };
        }
        Ok(seg)
    }

    fn use_decl(&mut self) -> PResult<UseDecl> {
        let start = self.expect_kw(Kw::Use)?;
        if !self.at(&Tok::Slash) {
            self.diags.push(
                Diagnostic::error(
                    "E0104",
                    self.span(),
                    "a module path starts with `/` (the project root)",
                )
                .with_note("for example `use /support/billing`"),
            );
            return Err(Bail);
        }
        let mut segments = vec![];
        while self.eat(&Tok::Slash) {
            segments.push(self.path_segment()?);
        }
        let alias = if self.eat_word("as") {
            Some(self.ident()?)
        } else {
            None
        };
        let span = start.to(self.prev_span());
        self.end_of_line()?;
        Ok(UseDecl {
            segments,
            alias,
            span,
        })
    }

    fn knowledge_decl(&mut self) -> PResult<KnowledgeDecl> {
        self.expect_kw(Kw::Knowledge)?;
        let name = self.ident()?;
        self.expect_word("from")?;
        let (path, path_span) = match self.peek().clone() {
            Tok::Str(s) => (s, self.bump().span),
            _ => return Err(self.error_here("a file path in quotes")),
        };
        self.end_of_line()?;
        Ok(KnowledgeDecl {
            name,
            path,
            path_span,
        })
    }

    fn record_decl(&mut self) -> PResult<RecordDecl> {
        let name = self.ident()?;
        self.expect_word("has")?;
        self.expect(Tok::Colon)?;
        let fields = self.indented(|p| p.field_decl())?;
        let end = self.last_read();
        Ok(RecordDecl { name, fields, end })
    }

    /// `name: type [, optional] ["description"]`, a line of a `has:` block.
    fn field_decl(&mut self) -> PResult<Field> {
        let fname = self.ident()?;
        self.expect(Tok::Colon)?;
        let ty = self.type_ref(false)?;
        let mut optional = false;
        let mut desc = self.opt_desc();
        if self.at(&Tok::Comma) && self.word_at(1, "optional") {
            self.bump();
            self.bump();
            optional = true;
        }
        if desc.is_none() {
            desc = self.opt_desc();
        }
        let end = self.last_read();
        self.end_of_line()?;
        Ok(Field {
            name: fname,
            ty,
            optional,
            desc,
            end,
        })
    }

    fn choice_decl(&mut self) -> PResult<ChoiceDecl> {
        let name = self.ident()?;
        self.expect_kw(Kw::Is)?;
        self.expect_word("one")?;
        self.expect_word("of")?;
        self.expect(Tok::Colon)?;
        let lines = self.indented(|p| {
            let mut opts = vec![];
            loop {
                let oname = p.label()?;
                let desc = p.opt_desc();
                // `ask has:` + an indented block of fields (advanced). The
                // block ends the line.
                if p.at_word("has") && *p.peek_at(1) == Tok::Colon {
                    p.bump();
                    p.bump();
                    let fields = p.indented(|q| q.field_decl())?;
                    opts.push(ChoiceOption {
                        name: oname,
                        desc,
                        fields: Some(fields),
                        end: p.last_read(),
                    });
                    return Ok(opts);
                }
                let end = p.last_read();
                opts.push(ChoiceOption {
                    name: oname,
                    desc,
                    fields: None,
                    end,
                });
                if !p.eat(&Tok::Comma) {
                    break;
                }
            }
            p.end_of_line()?;
            Ok(opts)
        })?;
        Ok(ChoiceDecl {
            name,
            options: lines.into_iter().flatten().collect(),
            end: self.last_read(),
        })
    }

    /// An answer of a choice: a name, or a quoted label kept verbatim
    /// (`"needs reply"`).
    fn label(&mut self) -> PResult<Ident> {
        if let Tok::Str(s) = self.peek().clone() {
            let span = self.bump().span;
            return Ok(Ident { name: s, span });
        }
        self.ident()
    }

    fn opt_desc(&mut self) -> Option<String> {
        if let Tok::Str(s) = self.peek().clone() {
            self.bump();
            Some(s)
        } else {
            None
        }
    }

    /// `text`, `yes/no`, `list of X`, `table of X`, `billing.assessment`, and (after
    /// `answer is` only) `one of a, b, c`.
    fn type_ref(&mut self, allow_one_of: bool) -> PResult<TypeRef> {
        let start = self.span();
        if self.at_kw(Kw::Yes)
            && *self.peek_at(1) == Tok::Slash
            && *self.peek_at(2) == Tok::Kw(Kw::No)
        {
            self.bump();
            self.bump();
            let end = self.bump().span;
            return Ok(TypeRef::YesNo(start.to(end)));
        }
        if self.at_word("list") && self.word_at(1, "of") {
            self.bump();
            self.bump();
            let inner = self.type_ref(false)?;
            let span = start.to(inner.span());
            return Ok(TypeRef::List(Box::new(inner), span));
        }
        if self.at_word("table") && self.word_at(1, "of") {
            self.bump();
            self.bump();
            let inner = self.type_ref(false)?;
            let span = start.to(inner.span());
            return Ok(TypeRef::Table(Box::new(inner), span));
        }
        if self.at_word("one") && self.word_at(1, "of") {
            self.bump();
            self.bump();
            if !allow_one_of {
                self.diags.push(
                    Diagnostic::error("E0115", start, "`one of` here needs its own declaration")
                        .with_note("declare it with `<name> is one of:` and use the name; inline `one of` is only for `answer is`"),
                );
                return Err(Bail);
            }
            let mut opts = vec![self.label()?];
            // Options are comma separated; a comma followed by `using`/`with` ends the list.
            while self.at(&Tok::Comma)
                && matches!(self.peek_at(1), Tok::Ident(n) if n != "using" && n != "with")
                    | matches!(self.peek_at(1), Tok::Str(_))
            {
                self.bump();
                opts.push(self.label()?);
            }
            let span = start.to(self.prev_span());
            return Ok(TypeRef::OneOf(opts, span));
        }
        Ok(TypeRef::Named(self.qual_name()?))
    }

    fn flow_decl(&mut self) -> PResult<FlowDecl> {
        self.expect_kw(Kw::Flow)?;
        let name = self.ident()?;
        let mut inputs = vec![];
        if matches!(self.peek(), Tok::Ident(_)) {
            loop {
                let iname = self.ident()?;
                let ty = if self.eat_word("as") {
                    Some(self.type_ref(false)?)
                } else {
                    None
                };
                inputs.push(Input { name: iname, ty });
                if !self.eat_kw(Kw::And) {
                    break;
                }
            }
        }
        let gives = if self.at(&Tok::Comma) {
            self.bump();
            self.expect_word("gives")?;
            Some(self.type_ref(false)?)
        } else {
            None
        };
        let gives_optional = gives.is_some() && self.at(&Tok::Comma) && self.word_at(1, "optional");
        if gives_optional {
            self.bump();
            self.bump();
        }
        self.expect(Tok::Colon)?;
        let before = self.diags.len();
        let body = self.stmts_block()?;
        let has_syntax_errors = self.diags.len() > before;
        Ok(FlowDecl {
            name,
            inputs,
            gives,
            gives_optional,
            body,
            has_syntax_errors,
            end: self.last_read(),
        })
    }

    // ---------- statements ----------

    /// After a `:`: either an indented block or one statement on the same line.
    fn body(&mut self) -> PResult<Vec<Stmt>> {
        if self.at(&Tok::Newline) {
            self.stmts_block()
        } else {
            if self.at_kw(Kw::Ask) {
                self.diags.push(
                    Diagnostic::error("E0108", self.span(), "`ask` cannot follow `:` on the same line")
                        .with_note("put the `ask` on its own line in an indented block, with its prompt under it"),
                );
                // Skip just this line so the surrounding `when` group stays intact.
                self.recover_line();
                return Ok(vec![]);
            }
            Ok(vec![self.stmt()?])
        }
    }

    /// An indented block of statements, grouping consecutive `when` lines.
    fn stmts_block(&mut self) -> PResult<Vec<Stmt>> {
        self.indented(|p| p.stmt())
    }

    fn stmt(&mut self) -> PResult<Stmt> {
        let start = self.span();
        match self.peek().clone() {
            Tok::Kw(Kw::Ask) => self.ask().map(Stmt::Ask),
            Tok::Kw(Kw::Set) => {
                self.bump();
                let name = self.ident()?;
                if self.eat(&Tok::LBracket) {
                    // `set prices["apple"] to 30000` (a key of a table).
                    let key = self.expr()?;
                    self.expect(Tok::RBracket)?;
                    self.expect_word("to")?;
                    let value = self.value_line()?;
                    return Ok(Stmt::SetEntry {
                        table: name,
                        key,
                        value,
                        span: start,
                    });
                }
                self.expect_word("to")?;
                let value = self.value_line()?;
                Ok(Stmt::Set { name, value })
            }
            Tok::Kw(Kw::Add) => {
                self.bump();
                if let Some(add) = self.add_block(start)? {
                    return Ok(add);
                }
                let value = self.whole_expr()?;
                self.expect_word("to")?;
                let list = self.ident()?;
                let span = start.to(list.span);
                self.end_of_line()?;
                Ok(Stmt::Add { value, list, span })
            }
            Tok::Kw(Kw::Repeat) => {
                self.bump();
                self.expect_word("while")?;
                let cond = self.condition()?;
                let span = start.to(cond.span);
                self.expect(Tok::Colon)?;
                let body = self.body()?;
                Ok(Stmt::RepeatWhile {
                    cond,
                    body,
                    span,
                    end: self.last_read(),
                })
            }
            Tok::Kw(Kw::If) => self.if_stmt(),
            Tok::Kw(Kw::When) => self.when_group().map(Stmt::When),
            Tok::Kw(Kw::Together) => {
                self.bump();
                self.expect(Tok::Colon)?;
                let branches = self.body()?;
                Ok(Stmt::Together {
                    branches,
                    span: start,
                    end: self.last_read(),
                })
            }
            Tok::Kw(Kw::Otherwise) => {
                self.diags.push(Diagnostic::error(
                    "E0113",
                    start,
                    "`otherwise` without `when` lines right above it",
                ));
                Err(Bail)
            }
            Tok::Kw(Kw::Else) => {
                self.diags.push(Diagnostic::error(
                    "E0113",
                    start,
                    "`else` without an `if` right above it",
                ));
                Err(Bail)
            }
            Tok::Kw(Kw::For) => {
                self.bump();
                self.expect_word("each")?;
                let var = self.ident()?;
                if self.eat_word("from") {
                    let from = self.expr()?;
                    self.expect_word("to")?;
                    let to = self.expr()?;
                    let span = start.to(to.span);
                    self.expect(Tok::Colon)?;
                    let body = self.body()?;
                    return Ok(Stmt::ForRange {
                        var,
                        from,
                        to,
                        body,
                        span,
                        end: self.last_read(),
                    });
                }
                if !self.eat_word("in") {
                    return Err(self.error_here("`in` or `from`"));
                }
                let iter = self.whole_list()?;
                let span = start.to(iter.span);
                self.expect(Tok::Colon)?;
                let body = self.body()?;
                Ok(Stmt::ForEach {
                    var,
                    iter,
                    body,
                    span,
                    end: self.last_read(),
                })
            }
            Tok::Kw(Kw::Finish) => {
                self.bump();
                if self.eat_word("with") {
                    let value = self.value_line()?;
                    let span = start.to(value.span);
                    Ok(Stmt::Finish {
                        value: Some(value),
                        span,
                    })
                } else {
                    self.end_of_line()?;
                    Ok(Stmt::Finish {
                        value: None,
                        span: start,
                    })
                }
            }
            Tok::Kw(Kw::Stop) => {
                self.bump();
                self.expect_word("with")?;
                let message = self.whole_expr()?;
                let span = start.to(message.span);
                self.end_of_line()?;
                Ok(Stmt::Stop { message, span })
            }
            // `remove <key> from <table>`. `remove` is a word like any other
            // except at the start of a line, followed by a name or a text.
            Tok::Ident(w)
                if w == "remove" && matches!(self.peek_at(1), Tok::Ident(_) | Tok::Str(_)) =>
            {
                self.bump();
                self.in_list = false;
                let key = self.expr()?;
                self.expect_word("from")?;
                let table = self.ident()?;
                let span = start.to(table.span);
                self.end_of_line()?;
                Ok(Stmt::Remove { key, table, span })
            }
            Tok::Ident(w) if w == "hand" && self.word_at(1, "over") => {
                self.bump();
                self.bump();
                self.expect_word("to")?;
                let run = self.run_target()?;
                let span = start.to(self.prev_span());
                self.end_of_line()?;
                Ok(Stmt::HandOver { run, span })
            }
            Tok::Kw(k @ (Kw::Test | Kw::Pretend | Kw::Expect)) => {
                self.diags.push(Diagnostic::error(
                    "E0107",
                    start,
                    format!("`{}` belongs in a `test`, not inside a flow", k.as_str()),
                ));
                Err(Bail)
            }
            Tok::Kw(Kw::Flow) => {
                self.diags.push(Diagnostic::error(
                    "E0107",
                    start,
                    "a flow cannot be declared inside another flow",
                ));
                Err(Bail)
            }
            Tok::Kw(k) if k.is_reserved() => Err(self.reserved(k)),
            _ => {
                let e = self.whole_expr()?;
                self.end_of_line()?;
                Ok(Stmt::Expr(e))
            }
        }
    }

    fn ask(&mut self) -> PResult<AskStmt> {
        self.expect_kw(Kw::Ask)?;
        let name = self.ident()?;
        let about = if self.eat_word("about") {
            let mut vals = vec![self.of_phrase()?];
            while self.eat_kw(Kw::And) {
                vals.push(self.of_phrase()?);
            }
            Some(vals)
        } else {
            None
        };
        self.expect(Tok::Comma)?;
        self.expect_word("answer")?;
        self.expect_kw(Kw::Is)?;
        let answer = self.type_ref(true)?;
        let mut using = None;
        let mut with = vec![];
        while self.eat(&Tok::Comma) {
            if self.eat_word("using") {
                using = Some(self.ident()?);
            } else if self.eat_word("with") {
                loop {
                    with.push(self.qual_name()?);
                    if !self.eat_kw(Kw::And) {
                        break;
                    }
                }
            } else {
                return Err(self.error_here("`using` or `with`"));
            }
        }
        self.expect(Tok::Colon)?;
        self.expect(Tok::Newline)?;
        let (prompt, prompt_span) = match self.peek().clone() {
            Tok::Prompt(text) if !text.trim().is_empty() => {
                let s = self.bump().span;
                self.eat(&Tok::Newline);
                (text, s)
            }
            _ => {
                self.diags.push(
                    Diagnostic::error(
                        "E0109",
                        name.span,
                        format!("`ask {}` has no prompt", name.name),
                    )
                    .with_note("write the prompt as an indented block under the `ask` line"),
                );
                if matches!(self.peek(), Tok::Prompt(_)) {
                    self.bump();
                    self.eat(&Tok::Newline);
                }
                (String::new(), name.span)
            }
        };
        Ok(AskStmt {
            name,
            about,
            answer,
            using,
            with,
            prompt,
            prompt_span,
            end: self.last_read(),
        })
    }

    fn if_stmt(&mut self) -> PResult<Stmt> {
        let start = self.expect_kw(Kw::If)?;
        let cond = self.condition()?;
        let span = start.to(cond.span);
        self.expect(Tok::Colon)?;
        let then = self.body()?;
        let otherwise = if self.at_kw(Kw::Else) {
            self.bump();
            if self.at_kw(Kw::If) {
                Some(vec![self.if_stmt()?])
            } else {
                self.expect(Tok::Colon)?;
                Some(self.body()?)
            }
        } else {
            None
        };
        Ok(Stmt::If {
            cond,
            then,
            otherwise,
            span,
            end: self.last_read(),
        })
    }

    /// `when <subject> is <value>:` header. Returns (subject, value).
    fn when_header(&mut self) -> PResult<(Expr, Vec<Expr>)> {
        self.expect_kw(Kw::When)?;
        let subject = self.additive()?;
        self.expect_kw(Kw::Is)?;
        let mut values = vec![self.unary()?];
        while self.at_kw(Kw::Or) {
            self.bump();
            values.push(self.unary()?);
        }
        self.expect(Tok::Colon)?;
        Ok((subject, values))
    }

    fn when_group(&mut self) -> PResult<WhenGroup> {
        let start = self.span();
        let (subject, values) = self.when_header()?;
        let key = subject.as_path().map(|p| p.join("."));
        if key.is_none() {
            self.diags.push(
                Diagnostic::error(
                    "E0116",
                    subject.span,
                    "`when` tests a name, like `when topic is billing:`",
                )
                .with_note("for other conditions use `if`"),
            );
        }
        let body = self.body()?;
        let mut arms = vec![WhenArm {
            values,
            body,
            start,
            end: self.last_read(),
        }];
        loop {
            if !self.at_kw(Kw::When) {
                break;
            }
            // Same subject? Otherwise this `when` starts a new group.
            let save = self.pos;
            let arm_start = self.span();
            let saved_diags = self.diags.len();
            let next = self.when_header();
            let same = matches!(&next, Ok((s, _)) if s.as_path().map(|p| p.join(".")) == key);
            if !same {
                self.pos = save;
                self.diags.truncate(saved_diags);
                break;
            }
            let (_, values) = next.ok().unwrap();
            let body = self.body()?;
            arms.push(WhenArm {
                values,
                body,
                start: arm_start,
                end: self.last_read(),
            });
        }
        let otherwise = if self.at_kw(Kw::Otherwise) {
            self.bump();
            self.expect(Tok::Colon)?;
            Some(self.body()?)
        } else {
            None
        };
        let span = start.to(subject.span);
        Ok(WhenGroup {
            subject,
            arms,
            otherwise,
            span,
            end: self.last_read(),
        })
    }

    /// `run f` or `run f with a: x` as a value. It must be the whole value
    /// of a line (`set x to run f`, `finish with run f`, a condition, ...):
    /// inside a larger value, even in parentheses, it is an error (E0117,
    /// spec §5.6), which shows how to give its result a name first.
    fn run_expr(&mut self) -> PResult<Expr> {
        let start = self.span();
        let whole = match self.whole_at {
            Some((at, w)) if at == self.pos && self.parens == 0 => Some(w),
            _ => None,
        };
        self.bump();
        let target = self.qual_name()?;
        let has_args = self.at_word("with");
        let run = match whole {
            Some(Whole::Condition) => self.run_args(target, |p| p.additive())?,
            _ => self.run_args(target, |p| p.expr())?,
        };
        let span = start.to(self.prev_span());
        if !self.lenient {
            let target = run.target.text();
            if whole.is_none() {
                self.diags.push(run_inside_value(span, &target, has_args));
                return Err(Bail);
            }
            self.whole_run = Some((span, target, has_args));
        }
        Ok(Expr {
            kind: ExprKind::Run(run),
            span,
        })
    }

    fn run_target(&mut self) -> PResult<Run> {
        let target = self.qual_name()?;
        self.run_args(target, |p| p.expr())
    }

    fn run_args(
        &mut self,
        target: QualName,
        mut value: impl FnMut(&mut Self) -> PResult<Expr>,
    ) -> PResult<Run> {
        let mut args = vec![];
        if self.eat_word("with") {
            loop {
                let n = self.ident()?;
                self.expect(Tok::Colon)?;
                let v = self.in_list(&mut value)?;
                args.push((n, v));
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
        }
        Ok(Run { target, args })
    }

    /// The rest of a line that holds a value, in either form:
    /// `expr` + end of line, or `typename:` + an indented block of fields.
    fn value_line(&mut self) -> PResult<Expr> {
        if let Some(e) = self.try_record_block()? {
            return Ok(e);
        }
        let e = self.whole_list()?;
        self.end_of_line()?;
        Ok(e)
    }

    /// An expression that fills a whole position, such as the value of
    /// `set`: a `run ... with` here needs no parentheses.
    fn whole_expr(&mut self) -> PResult<Expr> {
        self.whole_at = Some((self.pos, Whole::Value));
        self.in_list = false;
        self.whole_value(false)
    }

    /// [`Parser::whole_expr`], where a list may also be written in words:
    /// the value of `set`, `finish with`, `for each ... in`, a field of a
    /// record block, a test's input or `expect result` (spec §3.4).
    fn whole_list(&mut self) -> PResult<Expr> {
        self.whole_at = Some((self.pos, Whole::Value));
        self.in_list = false;
        self.whole_value(true)
    }

    /// The condition of `if` or `repeat while`.
    fn condition(&mut self) -> PResult<Expr> {
        self.whole_at = Some((self.pos, Whole::Condition));
        self.in_list = false;
        self.whole_value(false)
    }

    /// A value that fills a whole position. A `run` at its start must be
    /// all of it (E0117): `set n to run size + 1` is not clear.
    fn whole_value(&mut self, list: bool) -> PResult<Expr> {
        let outer = self.whole_run.take();
        let e = if list {
            self.list_or_expr()
        } else {
            self.expr()
        };
        let found = std::mem::replace(&mut self.whole_run, outer);
        let e = e?;
        if let Some((span, target, has_args)) = found
            && !matches!(e.kind, ExprKind::Run(_))
        {
            self.diags.push(run_inside_value(span, &target, has_args));
            return Err(Bail);
        }
        Ok(e)
    }

    /// `read` inside `(...)`, `[...]` or `{...}`, where a field phrase is
    /// read again, also within a position (`item (pos of p) of l`).
    fn grouped<T>(&mut self, read: impl FnOnce(&mut Self) -> T) -> T {
        let was = std::mem::replace(&mut self.no_field_of, false);
        let r = read(self);
        self.no_field_of = was;
        r
    }

    /// One value of a list separated by commas.
    fn in_list(&mut self, value: &mut impl FnMut(&mut Self) -> PResult<Expr>) -> PResult<Expr> {
        let was = std::mem::replace(&mut self.in_list, true);
        let v = value(self);
        self.in_list = was;
        v
    }

    /// `add to <list>:` or `add <type> to <list>:`, each followed by an
    /// indented block of `field: value` lines (spec §5.2). `None` when the
    /// line is a plain `add <value> to <list>`.
    fn add_block(&mut self, start: Span) -> PResult<Option<Stmt>> {
        let block_after = |p: &Self, n: usize| {
            matches!(p.peek_at(n), Tok::Ident(_))
                && *p.peek_at(n + 1) == Tok::Colon
                && *p.peek_at(n + 2) == Tok::Newline
        };
        let ty = if self.at_word("to") && block_after(self, 1) {
            None
        } else if matches!(self.peek(), Tok::Ident(_))
            && self.word_at(1, "to")
            && block_after(self, 2)
        {
            Some(self.qual_name()?)
        } else {
            return Ok(None);
        };
        let value_start = self.span();
        self.expect_word("to")?;
        let list = self.ident()?;
        self.expect(Tok::Colon)?;
        let fields = self.record_fields()?;
        let value = Expr {
            kind: ExprKind::Record { ty, fields },
            span: value_start.to(self.prev_span()),
        };
        Ok(Some(Stmt::Add {
            value,
            span: start.to(list.span),
            list,
        }))
    }

    /// `reply:` followed by an indented block of `field: value` lines.
    fn try_record_block(&mut self) -> PResult<Option<Expr>> {
        let save = self.pos;
        if !matches!(self.peek(), Tok::Ident(_)) {
            return Ok(None);
        }
        let saved_diags = self.diags.len();
        let Ok(ty) = self.qual_name() else {
            self.pos = save;
            self.diags.truncate(saved_diags);
            return Ok(None);
        };
        if !(self.at(&Tok::Colon)
            && *self.peek_at(1) == Tok::Newline
            && *self.peek_at(2) == Tok::Indent)
        {
            self.pos = save;
            return Ok(None);
        }
        self.bump();
        let start = ty.span;
        let fields = self.record_fields()?;
        Ok(Some(Expr {
            kind: ExprKind::Record {
                ty: Some(ty),
                fields,
            },
            span: start.to(self.prev_span()),
        }))
    }

    /// Lines of `field: value` (or `field:` + nested block) after a `:`.
    fn record_fields(&mut self) -> PResult<Vec<(Ident, Expr)>> {
        self.indented(|p| {
            let name = p.ident()?;
            p.expect(Tok::Colon)?;
            if p.at(&Tok::Newline) {
                let start = name.span;
                let fields = p.record_fields()?;
                let span = start.to(p.prev_span());
                return Ok((
                    name,
                    Expr {
                        kind: ExprKind::Record { ty: None, fields },
                        span,
                    },
                ));
            }
            let v = p.value_line()?;
            Ok((name, v))
        })
    }

    // ---------- tests ----------

    fn test_decl(&mut self) -> PResult<TestDecl> {
        self.expect_kw(Kw::Test)?;
        let (name, span) = match self.peek().clone() {
            Tok::Str(s) => (s, self.bump().span),
            _ => return Err(self.error_here("a test name in quotes")),
        };
        let flow = if self.eat_kw(Kw::For) {
            Some(self.ident()?)
        } else {
            None
        };
        self.expect(Tok::Colon)?;
        let mut t = TestDecl {
            name,
            span,
            flow,
            inputs: vec![],
            pretends: vec![],
            expect: None,
            expect_start: None,
            expect_result: None,
            result_start: None,
            end: span,
        };
        let mut expect_span: Option<Span> = None;
        let entries = self.indented(|p| p.test_entry())?;
        t.end = self.last_read();
        for (entry, at) in entries {
            match entry {
                TestEntry::Input(n, v) => t.inputs.push((n, v)),
                TestEntry::Pretend(pr) => t.pretends.push(pr),
                TestEntry::Expect(e) => {
                    if expect_span.is_some() {
                        self.diags.push(Diagnostic::error(
                            "E0110",
                            at,
                            "a test has one `expect steps` or `expect stop` line",
                        ));
                    }
                    expect_span = Some(at);
                    t.expect = Some(e);
                }
                TestEntry::Result(e) => {
                    if t.result_start.is_some() {
                        self.diags.push(Diagnostic::error(
                            "E0110",
                            at,
                            "a test has at most one `expect result` line",
                        ));
                    }
                    t.result_start = Some(at);
                    t.expect_result = Some(e);
                }
            }
        }
        t.expect_start = expect_span;
        Ok(t)
    }

    fn test_entry(&mut self) -> PResult<(TestEntry, Span)> {
        let start = self.span();
        match self.peek().clone() {
            Tok::Kw(Kw::Pretend) => {
                self.bump();
                let target = self.qual_name()?;
                self.expect_kw(Kw::Is)?;
                if let Some(e) = self.try_record_block()? {
                    return Ok((
                        TestEntry::Pretend(Pretend {
                            target,
                            values: vec![e],
                        }),
                        start,
                    ));
                }
                let mut values = vec![self.expr()?];
                while self.eat_word("then") {
                    values.push(self.expr()?);
                }
                self.end_of_line()?;
                Ok((TestEntry::Pretend(Pretend { target, values }), start))
            }
            Tok::Kw(Kw::Expect) => {
                self.bump();
                let e = if self.eat_word("steps") {
                    self.expect(Tok::Colon)?;
                    let mut steps = vec![self.qual_name()?];
                    while self.eat(&Tok::Comma) {
                        steps.push(self.qual_name()?);
                    }
                    Expect::Steps(steps)
                } else if self.eat_kw(Kw::Stop) {
                    self.expect(Tok::Colon)?;
                    Expect::Stop(self.expr()?)
                } else if self.eat_word("result") {
                    self.expect(Tok::Colon)?;
                    // A record written as a block of fields, or a value.
                    if self.at(&Tok::Newline) {
                        let fields = self.record_fields()?;
                        let first = fields.first().map_or(start, |(n, _)| n.span);
                        let span = first.to(self.prev_span());
                        let e = Expr {
                            kind: ExprKind::Record { ty: None, fields },
                            span,
                        };
                        return Ok((TestEntry::Result(e), start));
                    }
                    let v = self.value_line()?;
                    return Ok((TestEntry::Result(v), start));
                } else {
                    return Err(self.error_here("`steps:`, `stop:` or `result:`"));
                };
                self.end_of_line()?;
                Ok((TestEntry::Expect(e), start))
            }
            Tok::Ident(_) => {
                let name = self.ident()?;
                self.expect(Tok::Colon)?;
                if self.at(&Tok::Newline) {
                    let fields = self.record_fields()?;
                    let span = name.span.to(self.prev_span());
                    return Ok((
                        TestEntry::Input(
                            name,
                            Expr {
                                kind: ExprKind::Record { ty: None, fields },
                                span,
                            },
                        ),
                        start,
                    ));
                }
                let v = self.value_line()?;
                Ok((TestEntry::Input(name, v), start))
            }
            _ => Err(self.error_here("an input (`name: value`), `pretend` or `expect`")),
        }
    }

    // ---------- expressions ----------

    pub fn expr(&mut self) -> PResult<Expr> {
        self.or_expr()
    }

    fn or_expr(&mut self) -> PResult<Expr> {
        let l = self.and_expr()?;
        self.or_rest(l)
    }

    /// The rest of an `or` value whose first part `l` is read.
    fn or_rest(&mut self, mut l: Expr) -> PResult<Expr> {
        while self.eat_kw(Kw::Or) {
            let r = self.and_expr()?;
            l = bin(BinOp::Or, l, r);
        }
        Ok(l)
    }

    fn and_expr(&mut self) -> PResult<Expr> {
        let l = self.not_expr()?;
        self.and_rest(l)
    }

    /// The rest of an `and` value whose first part `l` is read.
    fn and_rest(&mut self, mut l: Expr) -> PResult<Expr> {
        while self.eat_kw(Kw::And) {
            let r = self.not_expr()?;
            l = bin(BinOp::And, l, r);
        }
        Ok(l)
    }

    /// A value, or a list written in words: `"red", "green" and "blue"`
    /// (spec §3.4). A comma after the first value makes it a list; its
    /// values are separated by commas, and the last one may be joined with
    /// `and` instead. Each value is read without `and` and `or` (they
    /// separate or join values there): a yes/no value with them goes in
    /// parentheses, and so does one with `is one of`, whose commas would
    /// belong to the list.
    fn list_or_expr(&mut self) -> PResult<Expr> {
        let first = self.not_expr()?;
        if !self.at(&Tok::Comma) {
            let l = self.and_rest(first)?;
            return self.or_rest(l);
        }
        let mut items = vec![first];
        let was = std::mem::replace(&mut self.in_list, true);
        let mut read = || -> PResult<()> {
            while self.eat(&Tok::Comma) {
                items.push(self.not_expr()?);
            }
            if self.eat_kw(Kw::And) {
                items.push(self.not_expr()?);
            }
            Ok(())
        };
        let r = read();
        self.in_list = was;
        r?;
        let span = items[0].span.to(items.last().unwrap().span);
        Ok(Expr {
            kind: ExprKind::List(items),
            span,
        })
    }

    fn not_expr(&mut self) -> PResult<Expr> {
        if self.at_kw(Kw::Not) {
            let start = self.bump().span;
            let inner = self.not_expr()?;
            let span = start.to(inner.span);
            return Ok(Expr {
                kind: ExprKind::Unary(UnOp::Not, Box::new(inner)),
                span,
            });
        }
        self.otherwise_expr()
    }

    /// `x otherwise d` (the built-in `value_or`): below every operator but
    /// `not`, `and` and `or`, and read from the right, so `a otherwise b
    /// otherwise c` is `a otherwise (b otherwise c)`.
    #[inline]
    fn otherwise_expr(&mut self) -> PResult<Expr> {
        let l = self.comparison()?;
        if !self.at_kw(Kw::Otherwise) {
            return Ok(l);
        }
        let word = self.bump().span;
        let r = self.otherwise_expr()?;
        let span = l.span.to(r.span);
        Ok(builtin_call("value_or", word, span, vec![l, r]))
    }

    /// `is one of` (gives `false`) or `is not one of` (gives `true`).
    fn one_of_op(&mut self) -> Option<bool> {
        if !self.at_kw(Kw::Is) {
            return None;
        }
        let negated = *self.peek_at(1) == Tok::Kw(Kw::Not);
        let n = negated as usize;
        if !(self.word_at(1 + n, "one") && self.word_at(2 + n, "of")) {
            return None;
        }
        for _ in 0..3 + n {
            self.bump();
        }
        Some(negated)
    }

    /// `more than`, `less than`, `at least` or `at most` at `n` from here:
    /// the comparison it names after `is` (spec §5.3).
    fn word_comparison(&self, n: usize) -> Option<BinOp> {
        let Tok::Ident(w) = self.peek_at(n) else {
            return None;
        };
        let Tok::Ident(w2) = self.peek_at(n + 1) else {
            return None;
        };
        match (w.as_str(), w2.as_str()) {
            ("more", "than") => Some(BinOp::Gt),
            ("less", "than") => Some(BinOp::Lt),
            ("at", "least") => Some(BinOp::Ge),
            ("at", "most") => Some(BinOp::Le),
            _ => None,
        }
    }

    /// The comparison after a value, and whether it is negated: `is not
    /// more than` is `not (a > b)`, as it is said.
    fn cmp_op(&mut self) -> Option<(BinOp, bool)> {
        let op = match self.peek() {
            Tok::Kw(Kw::Is) => {
                self.bump();
                let negated = self.eat_kw(Kw::Not);
                if let Some(op) = self.word_comparison(0) {
                    self.bump();
                    self.bump();
                    return Some((op, negated));
                }
                return Some((if negated { BinOp::Ne } else { BinOp::Eq }, false));
            }
            Tok::EqEq => BinOp::Eq,
            Tok::Ne => BinOp::Ne,
            Tok::Lt => BinOp::Lt,
            Tok::Le => BinOp::Le,
            Tok::Gt => BinOp::Gt,
            Tok::Ge => BinOp::Ge,
            _ => return None,
        };
        self.bump();
        Some((op, false))
    }

    fn comparison(&mut self) -> PResult<Expr> {
        let l = self.additive()?;
        // `t starts with p`, `c is a letter`, ...: yes/no phrases, at the
        // level of a comparison. Most values have none after them.
        let (l, found) = if matches!(self.peek(), Tok::Kw(Kw::Is) | Tok::Ident(_)) {
            self.predicate(l)?
        } else {
            (l, false)
        };
        if found {
            let e = l;
            if matches!(
                self.peek(),
                Tok::Kw(Kw::Is) | Tok::EqEq | Tok::Ne | Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge
            ) {
                self.diags.push(
                    Diagnostic::error("E0112", self.span(), "comparisons cannot be chained")
                        .with_note("combine them with `and`"),
                );
                return Err(Bail);
            }
            return Ok(e);
        }
        // `prices has "apple"`, at the level of a comparison.
        if self.eat_word("has") {
            let key = self.additive()?;
            if matches!(
                self.peek(),
                Tok::Kw(Kw::Is) | Tok::EqEq | Tok::Ne | Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge
            ) {
                self.diags.push(
                    Diagnostic::error("E0112", self.span(), "comparisons cannot be chained")
                        .with_note("combine them with `and`"),
                );
                return Err(Bail);
            }
            let span = l.span.to(key.span);
            return Ok(Expr {
                kind: ExprKind::Has(Box::new(l), Box::new(key)),
                span,
            });
        }
        if let Some(negated) = self.one_of_op() {
            let mut items = vec![self.additive()?];
            // Inside another list of values the comma belongs to that list:
            // there, several values need parentheses, `(c is one of a, b)`.
            while !self.in_list && self.at(&Tok::Comma) {
                self.bump();
                items.push(self.additive()?);
            }
            let span = l.span.to(items.last().unwrap().span);
            if matches!(
                self.peek(),
                Tok::Kw(Kw::Is) | Tok::EqEq | Tok::Ne | Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge
            ) {
                self.diags.push(
                    Diagnostic::error("E0112", self.span(), "comparisons cannot be chained")
                        .with_note("combine them with `and`"),
                );
                return Err(Bail);
            }
            return Ok(Expr {
                kind: ExprKind::OneOf {
                    value: Box::new(l),
                    items,
                    negated,
                },
                span,
            });
        }
        let Some((op, negated)) = self.cmp_op() else {
            return Ok(l);
        };
        let r = self.additive()?;
        if matches!(
            self.peek(),
            Tok::Kw(Kw::Is) | Tok::EqEq | Tok::Ne | Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge
        ) {
            self.diags.push(
                Diagnostic::error("E0112", self.span(), "comparisons cannot be chained")
                    .with_note("combine them with `and`"),
            );
            return Err(Bail);
        }
        let e = bin(op, l, r);
        if !negated {
            return Ok(e);
        }
        let span = e.span;
        Ok(Expr {
            kind: ExprKind::Unary(UnOp::Not, Box::new(e)),
            span,
        })
    }

    fn additive(&mut self) -> PResult<Expr> {
        let mut l = self.multiplicative()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => return Ok(l),
            };
            self.bump();
            let r = self.multiplicative()?;
            l = bin(op, l, r);
        }
    }

    fn multiplicative(&mut self) -> PResult<Expr> {
        let mut l = self.phrase()?;
        loop {
            let op = match self.peek() {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                _ => return Ok(l),
            };
            self.bump();
            let r = self.phrase()?;
            l = bin(op, l, r);
        }
    }

    // ---------- phrases (spec §5.8) ----------

    /// The yes/no phrases after a value: `t starts with p`, `t ends with
    /// p`, `t contains p`, `c is a letter` (`digit`, `mark`) and `c is not
    /// a letter`. `l` itself and `false`, reading nothing, when none
    /// follows.
    fn predicate(&mut self, l: Expr) -> PResult<(Expr, bool)> {
        let word = self.span();
        let (name, words) = match self.peek() {
            Tok::Ident(w) if w == "starts" && self.word_at(1, "with") => ("starts_with", 2),
            Tok::Ident(w) if w == "ends" && self.word_at(1, "with") => ("ends_with", 2),
            Tok::Ident(w) if w == "contains" => ("contains", 1),
            Tok::Kw(Kw::Is) => {
                let negated = *self.peek_at(1) == Tok::Kw(Kw::Not);
                let n = negated as usize;
                if !self.word_at(1 + n, "a") {
                    return Ok((l, false));
                }
                let name = match self.peek_at(2 + n) {
                    Tok::Ident(w) if w == "letter" => "is_letter",
                    Tok::Ident(w) if w == "digit" => "is_numeric",
                    Tok::Ident(w) if w == "mark" => "is_mark",
                    _ => return Ok((l, false)),
                };
                for _ in 0..3 + n {
                    self.bump();
                }
                let span = l.span.to(self.prev_span());
                let call = builtin_call(name, word, span, vec![l]);
                if !negated {
                    return Ok((call, true));
                }
                let not = Expr {
                    kind: ExprKind::Unary(UnOp::Not, Box::new(call)),
                    span,
                };
                return Ok((not, true));
            }
            _ => return Ok((l, false)),
        };
        for _ in 0..words {
            self.bump();
        }
        let r = self.additive()?;
        let span = l.span.to(r.span);
        Ok((builtin_call(name, word, span, vec![l, r]), true))
    }

    /// A value and the phrases that follow it, read from the left: `x as
    /// text`, `t trimmed`, `l sorted`, `l sorted by f`, `t split by s`, `l
    /// joined with s`, `a div b`, `a mod b`, ... They bind tighter than
    /// `*` and `/`: `n div 2 + 1` is `(n div 2) + 1`.
    #[inline]
    fn phrase(&mut self) -> PResult<Expr> {
        let mut e = self.unary()?;
        loop {
            let word = self.span();
            let Tok::Ident(w) = self.peek() else {
                return Ok(e);
            };
            // (built-in, words of the phrase, whether a value follows)
            let (name, words, operand) = match w.as_str() {
                "as" => match self.peek_at(1) {
                    Tok::Ident(t) if t == "text" => ("text_of", 2, false),
                    Tok::Ident(t) if t == "number" => ("number_of", 2, false),
                    Tok::Ident(t) if t == "integer" => ("integer_of", 2, false),
                    _ => return Ok(e),
                },
                "trimmed" => ("trim", 1, false),
                "lowercased" => ("lower", 1, false),
                "uppercased" => ("upper", 1, false),
                "normalized" => ("normalize", 1, false),
                "decomposed" => ("decompose", 1, false),
                "sorted" => ("sort", 1, false),
                "split" if self.word_at(1, "by") => ("split", 2, true),
                "joined" if self.word_at(1, "with") => ("join", 2, true),
                "div" => ("div", 1, true),
                "mod" => ("rem", 1, true),
                _ => return Ok(e),
            };
            for _ in 0..words {
                self.bump();
            }
            let mut args = vec![e];
            if operand {
                args.push(self.unary()?);
            } else if name == "sort" && self.eat_word("by") {
                // `sorted by total`: the field to sort by.
                let f = self.ident()?;
                args.push(Expr {
                    kind: ExprKind::Var(f.name),
                    span: f.span,
                });
            }
            let span = args[0].span.to(self.prev_span());
            e = builtin_call(name, word, span, args);
        }
    }

    /// The phrases that start with their own word: `count of x`, `length
    /// of t`, `first of l`, `last of l`, `keys of t`, `lines of t`,
    /// `characters of t`, `character of n`, `sum of f in l`, `characters a
    /// to b of t`, `items a to b of l` and `read file p`. After `of` comes
    /// one value: a name, a field, an item, a literal, something in
    /// parentheses, or another such phrase (`count of keys of t`).
    ///
    /// A name followed by `of` and a value that is none of these is a field
    /// written in words: `lines of invoice` is `invoice.lines` (spec
    /// §5.8), and `item 2 of l` is `l[2]`.
    #[inline]
    fn of_phrase(&mut self) -> PResult<Expr> {
        let Tok::Ident(w) = self.peek() else {
            return self.postfix();
        };
        // Only `of`, a number, a text, `(` or a name can follow the first
        // word of a phrase.
        if !matches!(
            self.peek_at(1),
            Tok::Ident(_) | Tok::Int(_) | Tok::LParen | Tok::Str(_) | Tok::Float(_)
        ) {
            return self.postfix();
        }
        let of_next = self.word_at(1, "of");
        let name = match w.as_str() {
            "count" | "length" | "first" | "last" | "keys" | "lines" | "characters" if of_next => {
                w.clone()
            }
            "character" if of_next => "character_of".to_string(),
            "sum" if of_next => return self.sum_phrase(),
            "characters" | "items" if self.range_follows() => return self.range_phrase(),
            "item" if self.item_follows() => return self.item_phrase(),
            "read" if self.word_at(1, "file") && self.value_starts(2) => "read_file".to_string(),
            "table" => return self.postfix(),
            _ if of_next && !self.no_field_of && self.value_starts(2) => {
                return self.field_phrase();
            }
            _ => return self.postfix(),
        };
        let word = self.bump().span;
        self.bump();
        let value = self.of_phrase()?;
        let span = word.to(value.span);
        Ok(builtin_call(&name, word, span, vec![value]))
    }

    /// `lines of invoice`: the field `lines` of `invoice`, the same as
    /// `invoice.lines`. Read from the right, like the phrases: `name of
    /// customer of order` is `order.customer.name`.
    fn field_phrase(&mut self) -> PResult<Expr> {
        let word = self.bump();
        let Tok::Ident(name) = word.tok else {
            unreachable!("a field phrase starts with a name")
        };
        self.bump();
        let base = self.of_phrase()?;
        let span = word.span.to(base.span);
        Ok(Expr {
            kind: ExprKind::Field(
                Box::new(base),
                Ident {
                    name,
                    span: word.span,
                },
            ),
            span,
        })
    }

    /// `item 2 of l`, `item n - 1 of l`: the item at a position of a list
    /// (or the value of a key of a table), the same as `l[2]`. The
    /// position is a value with `+ - * /`, as in `characters a to b of t`.
    fn item_phrase(&mut self) -> PResult<Expr> {
        let word = self.bump().span;
        let at = self.position()?;
        self.expect_word("of")?;
        let list = self.of_phrase()?;
        let span = word.to(list.span);
        Ok(Expr {
            kind: ExprKind::Index(Box::new(list), Box::new(at)),
            span,
        })
    }

    /// A position of `item i of l` or `characters a to b of t`: a value
    /// with `+ - * /`, where a name followed by `of` is a name (the `of`
    /// ends the position).
    fn position(&mut self) -> PResult<Expr> {
        let was = std::mem::replace(&mut self.no_field_of, true);
        let e = self.additive();
        self.no_field_of = was;
        e
    }

    /// `sum of amount in lines`.
    fn sum_phrase(&mut self) -> PResult<Expr> {
        let word = self.bump().span;
        self.bump();
        let field = self.ident()?;
        self.expect_word("in")?;
        let list = self.of_phrase()?;
        let span = word.to(list.span);
        let field = Expr {
            kind: ExprKind::Var(field.name),
            span: field.span,
        };
        Ok(builtin_call("sum", word, span, vec![list, field]))
    }

    /// `characters 2 to 4 of t`, `items 1 to n - 1 of l` (the built-in
    /// `part`). The two positions are values with `+ - * /`.
    fn range_phrase(&mut self) -> PResult<Expr> {
        let word = self.bump().span;
        let from = self.position()?;
        self.expect_word("to")?;
        let to = self.position()?;
        self.expect_word("of")?;
        let value = self.of_phrase()?;
        let span = word.to(value.span);
        Ok(builtin_call("part", word, span, vec![value, from, to]))
    }

    /// Whether the token at `n` from here can start a value: then a word
    /// before it starts a phrase rather than being a name.
    fn value_starts(&self, n: usize) -> bool {
        match self.peek_at(n) {
            Tok::Int(_) | Tok::Float(_) | Tok::Str(_) | Tok::LParen | Tok::LBracket => true,
            Tok::Kw(Kw::Yes | Kw::No | Kw::True | Kw::False | Kw::Missing) => true,
            Tok::Ident(w) => !continues_a_value(w),
            _ => false,
        }
    }

    /// After `characters` or `items`: whether `a to b of x` follows, rather
    /// than the word being a name. The first position is a number, a name,
    /// or a value in parentheses that `to` follows; `-` or `[` after the
    /// word keep their old meaning (`items[1]`, `items - 1`).
    fn range_follows(&self) -> bool {
        match self.peek_at(1) {
            Tok::Int(_) => true,
            Tok::Ident(w) => !continues_a_value(w),
            Tok::LParen => self.word_after_parens(1, "to"),
            _ => false,
        }
    }

    /// After `item`: whether a position and `of` follow, rather than the
    /// word being a name (`for each item in l`, `add item to l`, `item -
    /// 1`). The position is a number, a text, a name, or a value in
    /// parentheses that `of` follows (`item(l, 1)` is the old call).
    fn item_follows(&self) -> bool {
        match self.peek_at(1) {
            Tok::Int(_) | Tok::Float(_) | Tok::Str(_) => true,
            Tok::Ident(w) => !continues_a_value(w),
            Tok::LParen => self.word_after_parens(1, "of"),
            _ => false,
        }
    }

    /// Whether the parentheses that open at `n` from here are followed by
    /// the word `w`.
    fn word_after_parens(&self, n: usize, w: &str) -> bool {
        let mut depth = 0usize;
        let mut i = n;
        loop {
            match self.peek_at(i) {
                Tok::LParen => depth += 1,
                Tok::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        return self.word_at(i + 1, w);
                    }
                }
                Tok::Newline | Tok::Eof => return false,
                _ => {}
            }
            i += 1;
        }
    }

    fn unary(&mut self) -> PResult<Expr> {
        if self.at(&Tok::Minus) {
            let start = self.bump().span;
            let inner = self.unary()?;
            let span = start.to(inner.span);
            return Ok(Expr {
                kind: ExprKind::Unary(UnOp::Neg, Box::new(inner)),
                span,
            });
        }
        self.of_phrase()
    }

    fn postfix(&mut self) -> PResult<Expr> {
        // Only a value that fills a whole position can be followed by
        // `with field: value`: the values of its fields run to the end of
        // the line (spec §5.14).
        let whole = matches!(self.whole_at, Some((at, Whole::Value)) if at == self.pos);
        let mut e = self.primary()?;
        loop {
            match self.peek() {
                Tok::Dot => {
                    self.bump();
                    let f = self.ident()?;
                    let span = e.span.to(f.span);
                    e = Expr {
                        kind: ExprKind::Field(Box::new(e), f),
                        span,
                    };
                }
                Tok::LBracket => {
                    self.bump();
                    let idx = self.grouped(|p| p.expr())?;
                    let end = self.expect(Tok::RBracket)?;
                    let span = e.span.to(end);
                    e = Expr {
                        kind: ExprKind::Index(Box::new(e), Box::new(idx)),
                        span,
                    };
                }
                Tok::LParen => {
                    self.bump();
                    let mut args = vec![];
                    while !self.at(&Tok::RParen) {
                        args.push(self.grouped(|p| p.in_list(&mut |p| p.expr()))?);
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(Tok::RParen)?;
                    let span = e.span.to(end);
                    if let ExprKind::Var(name) = &e.kind
                        && let Some(phrase) = builtin_phrase(name)
                    {
                        self.diags.push(
                            Diagnostic::warning(
                                "W0120",
                                span,
                                format!("`{name}(...)` is the old way to write a built-in: write {phrase}"),
                            )
                            .with_note("`prom fmt` rewrites old calls; they stop working in a later release"),
                        );
                    }
                    e = Expr {
                        kind: ExprKind::Call(Box::new(e), args),
                        span,
                    };
                }
                // `reply { message: "x" }`, `node.ask { name: "x" }`: a
                // record of a type, written on one line.
                Tok::LBrace if e.as_qual().is_some() => {
                    let ty = e.as_qual();
                    let (fields, end) = self.brace_fields()?;
                    let span = e.span.to(end);
                    e = Expr {
                        kind: ExprKind::Record { ty, fields },
                        span,
                    };
                }
                Tok::Ident(w)
                    if w == "with"
                        && matches!(self.peek_at(1), Tok::Ident(_))
                        && *self.peek_at(2) == Tok::Colon =>
                {
                    return self.update(e, whole);
                }
                _ => return Ok(e),
            }
        }
    }

    /// `w with ends: yes, depth: d + 1` (advanced): a copy of `w` with
    /// some fields replaced. `whole`: `w` starts a value that fills a
    /// whole position; anywhere else it needs parentheses (E0118).
    fn update(&mut self, base: Expr, whole: bool) -> PResult<Expr> {
        if !whole {
            let shown = match base.as_path() {
                Some(p) => p.join("."),
                None => "...".into(),
            };
            let span = base.span.to(self.span());
            self.diags.push(
                Diagnostic::error(
                    "E0118",
                    span,
                    format!("put `{shown} with ...` in parentheses here"),
                )
                .with_label("it is not clear where its last field ends")
                .with_note(format!(
                    "write `({shown} with field: value)`; without parentheses, `with` stands only at the start of a whole value, as in `set w to {shown} with field: value`"
                )),
            );
            return Err(Bail);
        }
        self.bump();
        let mut fields = vec![];
        loop {
            let n = self.ident()?;
            self.expect(Tok::Colon)?;
            let v = self.in_list(&mut |p| p.expr())?;
            fields.push((n, v));
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        let span = base.span.to(fields.last().unwrap().1.span);
        Ok(Expr {
            kind: ExprKind::Update(Box::new(base), fields),
            span,
        })
    }

    /// `{ a: 1, b: x }`: the fields of a record on one line, and the
    /// closing `}`.
    fn brace_fields(&mut self) -> PResult<(Vec<(Ident, Expr)>, Span)> {
        self.expect(Tok::LBrace)?;
        let mut fields = vec![];
        while !self.at(&Tok::RBrace) {
            let key = self.ident()?;
            self.expect(Tok::Colon)?;
            let value = self.grouped(|p| p.in_list(&mut |p| p.expr()))?;
            fields.push((key, value));
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        let end = self.expect(Tok::RBrace)?;
        Ok((fields, end))
    }

    fn primary(&mut self) -> PResult<Expr> {
        let span = self.span();
        let kind = match self.peek().clone() {
            Tok::Int(n) => ExprKind::Int(n),
            Tok::Float(f) => ExprKind::Float(f),
            Tok::Str(s) => ExprKind::Str(s),
            Tok::Kw(Kw::Yes | Kw::True) => ExprKind::Bool(true),
            Tok::Kw(Kw::No | Kw::False) => ExprKind::Bool(false),
            Tok::Kw(Kw::Missing) => ExprKind::Missing,
            Tok::Kw(k) if k.is_reserved() => return Err(self.reserved(k)),
            Tok::Ident(n) if n == "run" && matches!(self.peek_at(1), Tok::Ident(_)) => {
                return self.run_expr();
            }
            // `table of number`: a new, empty table.
            Tok::Ident(n) if n == "table" && self.word_at(1, "of") => {
                self.bump();
                self.bump();
                let ty = self.type_ref(false)?;
                let span = span.to(ty.span());
                return Ok(Expr {
                    kind: ExprKind::NewTable(ty),
                    span,
                });
            }
            // `an empty list`: the list with no items, `[]` (spec §3.4).
            Tok::Ident(n) if n == "an" && self.word_at(1, "empty") && self.word_at(2, "list") => {
                self.bump();
                self.bump();
                let end = self.bump().span;
                return Ok(Expr {
                    kind: ExprKind::List(vec![]),
                    span: span.to(end),
                });
            }
            Tok::Ident(n) => ExprKind::Var(n),
            Tok::LParen => {
                self.bump();
                let was = self.in_list;
                self.parens += 1;
                let e = self.grouped(|p| p.whole_expr());
                self.parens -= 1;
                self.in_list = was;
                let e = e?;
                self.expect(Tok::RParen)?;
                return Ok(e);
            }
            Tok::LBracket => {
                self.bump();
                let mut items = vec![];
                while !self.at(&Tok::RBracket) {
                    items.push(self.grouped(|p| p.in_list(&mut |p| p.expr()))?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                let end = self.expect(Tok::RBracket)?;
                return Ok(Expr {
                    kind: ExprKind::List(items),
                    span: span.to(end),
                });
            }
            Tok::LBrace => {
                let (fields, end) = self.brace_fields()?;
                return Ok(Expr {
                    kind: ExprKind::Record { ty: None, fields },
                    span: span.to(end),
                });
            }
            _ => return Err(self.error_here("a value")),
        };
        self.bump();
        Ok(Expr { kind, span })
    }
}

enum TestEntry {
    Input(Ident, Expr),
    Pretend(Pretend),
    Expect(Expect),
    Result(Expr),
}

/// A built-in written as a phrase: the call it means. `word` is the
/// phrase's first word, which stands for the built-in's name.
fn builtin_call(name: &str, word: Span, span: Span, args: Vec<Expr>) -> Expr {
    let callee = Expr {
        kind: ExprKind::Var(name.to_string()),
        span: word,
    };
    Expr {
        kind: ExprKind::Call(Box::new(callee), args),
        span,
    }
}

/// E0117: a `run` inside a larger value. It shows how to give the result a
/// name on a line of its own first.
fn run_inside_value(span: Span, target: &str, has_args: bool) -> Diagnostic {
    let name = target.rsplit('.').next().unwrap_or(target);
    let with = if has_args { " with ..." } else { "" };
    Diagnostic::error(
        "E0117",
        span,
        format!("`run {target}` cannot be part of a larger value"),
    )
    .with_label("a `run` goes on a line of its own")
    .with_note(format!(
        "give its result a name first, `set {name} to run {target}{with}`, then use `{name}` here"
    ))
}

fn bin(op: BinOp, l: Expr, r: Expr) -> Expr {
    let span = l.span.to(r.span);
    Expr {
        kind: ExprKind::Binary(op, Box::new(l), Box::new(r)),
        span,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;
    use crate::span::FileId;

    fn parse_src(src: &str) -> (File, Vec<&'static str>) {
        let (tokens, lex_diags) = lex(FileId(0), src);
        assert!(lex_diags.is_empty(), "{lex_diags:?}");
        let (file, diags) = parse(tokens);
        (file, diags.iter().map(|d| d.code).collect())
    }

    fn body(src: &str) -> Vec<Stmt> {
        let (file, codes) = parse_src(src);
        assert!(codes.is_empty(), "{codes:?}");
        match file.decls.into_iter().next() {
            Some(Decl::Flow(f)) => f.body,
            _ => panic!("not a flow"),
        }
    }

    fn codes(src: &str) -> Vec<&'static str> {
        parse_src(src).1
    }

    #[test]
    fn reserved_words_are_rejected_everywhere() {
        for word in ["break", "ensure", "wait"] {
            for src in [
                format!("flow {word}:\n    finish\n"),
                format!("{word} has:\n    a: text\n"),
                format!("flow f:\n    set {word} to 1\n    finish\n"),
                format!("flow f:\n    set x to {word}\n    finish\n"),
                format!("flow f:\n    {word}\n    finish\n"),
                format!("{word}\n"),
            ] {
                assert_eq!(codes(&src), vec!["E0102"], "{src}");
            }
        }
        // Only the exact lowercase spelling is reserved.
        assert!(codes("flow f:\n    set waits to 1\n    set Break to 2\n    finish\n").is_empty());
    }

    #[test]
    fn run_is_only_a_whole_value() {
        // A whole value or a whole condition is fine.
        for ok in [
            "flow f:\n    set r to run g with a: x <= 1\n",
            "flow f:\n    if run g with a: x:\n        finish\n",
            "flow f:\n    set g to run g with a: x\n    if g <= level:\n        finish\n",
            "flow f:\n    finish with run g with a: [1, 2], b: y + 1\n",
            "flow f:\n    add run g to l\n    for each i in run g:\n        finish\n",
        ] {
            assert!(codes(ok).is_empty(), "{ok}");
        }
        // Anywhere else, even in parentheses and without `with` (E0117).
        for bad in [
            "flow f:\n    if run g with a: x <= level:\n        finish\n",
            "flow f:\n    if run g with a: x and y:\n        finish\n",
            "flow f:\n    if run g <= level:\n        finish\n",
            "flow f:\n    set r to 1 + run g with a: x\n",
            "flow f:\n    set r to [run g with a: x]\n",
            "flow f:\n    set r to (run g with a: x) + 1\n",
            "flow f:\n    set r to (run g)\n",
            "flow f:\n    set r to (run g).x\n",
            "flow f:\n    set r to count of run g\n",
            "flow f:\n    set r to run g with a: (run h)\n",
        ] {
            assert_eq!(codes(bad), ["E0117"], "{bad}");
        }
    }

    #[test]
    fn the_error_on_run_shows_the_rewrite() {
        let (tokens, _) = lex(
            FileId(0),
            "flow f:\n    set r to 1 + (run a.size with x: 1)\n",
        );
        let (_, diags) = parse(tokens);
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].message,
            "`run a.size` cannot be part of a larger value"
        );
        assert_eq!(
            diags[0].notes,
            [
                "give its result a name first, `set size to run a.size with ...`, then use `size` here"
            ]
        );
    }

    /// The tree of one value, as a short text: `(name args...)` for a call.
    fn shape(src: &str) -> String {
        fn show(e: &Expr) -> String {
            match &e.kind {
                ExprKind::Var(n) => n.clone(),
                ExprKind::Int(n) => n.to_string(),
                ExprKind::Str(s) => format!("{s:?}"),
                ExprKind::Field(b, f) => format!("{}.{}", show(b), f.name),
                ExprKind::Index(b, i) => format!("{}[{}]", show(b), show(i)),
                ExprKind::Call(f, args) => {
                    let args: Vec<String> = args.iter().map(show).collect();
                    format!("({} {})", show(f), args.join(" "))
                }
                ExprKind::Unary(UnOp::Not, v) => format!("(not {})", show(v)),
                ExprKind::Unary(UnOp::Neg, v) => format!("(- {})", show(v)),
                ExprKind::Binary(op, l, r) => format!("({op:?} {} {})", show(l), show(r)),
                ExprKind::List(items) => {
                    let items: Vec<String> = items.iter().map(show).collect();
                    format!("[{}]", items.join(", "))
                }
                ExprKind::OneOf { value, items, .. } => {
                    let items: Vec<String> = items.iter().map(show).collect();
                    format!("({} one of {})", show(value), items.join(" "))
                }
                other => format!("{other:?}"),
            }
        }
        let stmts = body(&format!("flow f:\n    set r to {src}\n"));
        let Stmt::Set { value, .. } = &stmts[0] else {
            panic!("not a set: {src}")
        };
        show(value)
    }

    #[test]
    fn phrases_are_calls_of_built_ins() {
        for (src, want) in [
            ("count of l + 1", "(Add (count l) 1)"),
            ("count of keys of t", "(count (keys t))"),
            ("first of l.items", "(first l.items)"),
            ("(first of l).name", "(first l).name"),
            ("sum of amount in order.lines", "(sum order.lines amount)"),
            ("characters 2 to n - 1 of t", "(part t 2 (Sub n 1))"),
            ("items (i) to count of l of l", "(part l i (count l))"),
            ("read file \"a\"", "(read_file \"a\")"),
            ("character of 65", "(character_of 65)"),
            ("n as text", "(text_of n)"),
            ("\"n\" + n as text", "(Add \"n\" (text_of n))"),
            ("t as number otherwise 0", "(value_or (number_of t) 0)"),
            (
                "t trimmed split by \" \" joined with \",\"",
                "(join (split (trim t) \" \") \",\")",
            ),
            ("l sorted by total", "(sort l total)"),
            ("l sorted", "(sort l)"),
            ("n div 2 + n mod 3", "(Add (div n 2) (rem n 3))"),
            ("2 * n div 3", "(Mul 2 (div n 3))"),
            ("-7 div 2", "(div (- 7) 2)"),
            ("t lowercased uppercased", "(upper (lower t))"),
            ("t normalized decomposed", "(decompose (normalize t))"),
            ("t starts with \"a\" + b", "(starts_with t (Add \"a\" b))"),
            (
                "t ends with p and t contains q",
                "(And (ends_with t p) (contains t q))",
            ),
            (
                "c is a letter or c is a digit",
                "(Or (is_letter c) (is_numeric c))",
            ),
            ("c is not a mark", "(not (is_mark c))"),
            ("not c is a letter", "(not (is_letter c))"),
            ("a otherwise b otherwise c", "(value_or a (value_or b c))"),
            ("a otherwise b and c", "(And (value_or a b) c)"),
            ("x is a", "(Eq x a)"),
            ("items - 1", "(Sub items 1)"),
            ("items[1] + count", "(Add items[1] count)"),
        ] {
            assert_eq!(shape(src), want, "{src}");
        }
    }

    #[test]
    fn fields_items_comparisons_and_lists_in_words() {
        for (src, want) in [
            // Fields: `b of a` is `a.b`, read from the right.
            ("lines of invoice", "(lines invoice)"),
            ("vendor of invoice", "invoice.vendor"),
            ("name of customer of order", "order.customer.name"),
            ("count of items of invoice", "(count invoice.items)"),
            ("total of first of orders", "(first orders).total"),
            ("amount of line + 1", "(Add line.amount 1)"),
            ("n of t as text", "(text_of t.n)"),
            (
                "sum of amount in items of invoice",
                "(sum invoice.items amount)",
            ),
            ("name of x.y", "x.y.name"),
            ("name of (a otherwise b)", "(value_or a b).name"),
            // Items.
            ("item 2 of l", "l[2]"),
            ("item n - 1 of items of x", "x.items[(Sub n 1)]"),
            ("item 1 of item 2 of grid", "grid[2][1]"),
            ("item \"apple\" of prices", "prices[\"apple\"]"),
            ("kind of item i of tokens", "tokens[i].kind"),
            // In a position, a name before `of` is a name.
            ("item pos of p", "p[pos]"),
            ("item (pos of p) of toks of p", "p.toks[p.pos]"),
            ("characters 1 to n of t", "(part t 1 n)"),
            ("characters 1 to count of x of t", "(part t 1 (count x))"),
            (
                "characters (a of r) to b of text of r",
                "(part r.text r.a b)",
            ),
            ("items 1 to (n of r) of l", "(part l 1 r.n)"),
            // Names.
            ("item - 1", "(Sub item 1)"),
            ("item", "item"),
            ("table", "table"),
            // Comparisons.
            ("a is more than b", "(Gt a b)"),
            ("a is less than b", "(Lt a b)"),
            ("a is at least b + 1", "(Ge a (Add b 1))"),
            ("count of l is at most 3", "(Le (count l) 3)"),
            ("a is not more than b", "(not (Gt a b))"),
            ("a is not at least b", "(not (Ge a b))"),
            ("x is more", "(Eq x more)"),
            ("x is at", "(Eq x at)"),
            // Lists.
            (
                "\"red\", \"green\" and \"blue\"",
                "[\"red\", \"green\", \"blue\"]",
            ),
            ("1, 2, 3", "[1, 2, 3]"),
            ("a, b", "[a, b]"),
            ("a and b", "(And a b)"),
            ("a, b and c or d", "[a, b, c]"),
            ("x is one of 1, 2", "(x one of 1 2)"),
            ("a, (x is one of 1, 2)", "[a, (x one of 1 2)]"),
            ("an empty list", "[]"),
            ("[an empty list, [1]]", "[[], [1]]"),
        ] {
            if src == "a, b and c or d" {
                let codes = codes(&format!("flow f:\n    set r to {src}\n"));
                assert_eq!(codes, ["E0100"], "{src}");
                continue;
            }
            assert_eq!(shape(src), want, "{src}");
        }
        // A list in words only where a value fills a line.
        assert_eq!(
            codes("flow f:\n    add 1, 2 to l\n"),
            ["E0100"],
            "add takes one value"
        );
        assert!(codes("flow f:\n    for each c in \"a\", \"b\":\n        finish\n").is_empty());
        assert_eq!(codes("flow f:\n    set r to (1, 2)\n"), ["E0100"]);
        assert_eq!(codes("flow f:\n    set r to run g, 1\n"), ["E0117"]);
        // `item(l, 1)` is still the old call.
        assert_eq!(codes("flow f:\n    set r to item(l, 1)\n"), ["W0120"]);
    }

    #[test]
    fn old_calls_of_built_ins_warn() {
        let (tokens, _) = lex(
            FileId(0),
            "flow f:\n    set r to text_of(count(l)) + shout(x)\n",
        );
        let (_, diags) = parse(tokens);
        let got: Vec<(&str, &str)> = diags.iter().map(|d| (d.code, d.message.as_str())).collect();
        assert_eq!(
            got,
            [
                (
                    "W0120",
                    "`count(...)` is the old way to write a built-in: write `count of x`"
                ),
                (
                    "W0120",
                    "`text_of(...)` is the old way to write a built-in: write `x as text`"
                ),
            ]
        );
    }

    #[test]
    fn is_one_of_reads_a_list_of_values() {
        let stmts =
            body("flow f:\n    if c is not one of \"(\", \"[\", n + 1 and ok:\n        finish\n");
        let Stmt::If { cond, .. } = &stmts[0] else {
            panic!("not an if")
        };
        let ExprKind::Binary(BinOp::And, l, _) = &cond.kind else {
            panic!("{cond:?}")
        };
        assert!(matches!(
            &l.kind,
            ExprKind::OneOf { items, negated: true, .. } if items.len() == 3
        ));
        // Inside a call the comma belongs to the call ...
        let stmts = body("flow f:\n    set r to g(c is one of 1, 2)\n");
        let Stmt::Set { value, .. } = &stmts[0] else {
            panic!("not a set")
        };
        assert!(matches!(&value.kind, ExprKind::Call(_, args) if args.len() == 2));
        // ... and in parentheses the list is whole again.
        let stmts = body("flow f:\n    set r to g((c is one of 1, 2))\n");
        let Stmt::Set { value, .. } = &stmts[0] else {
            panic!("not a set")
        };
        assert!(matches!(&value.kind, ExprKind::Call(_, args) if args.len() == 1));
    }

    #[test]
    fn loops_and_add_blocks() {
        let stmts = body(
            "flow f:
    for each n from 1 to count of items:
        add to found:
            kind: \"x\"
            col: n
    repeat while n < 3:
        add token to found:
            kind: \"y\"
        add n to seen
",
        );
        let Stmt::ForRange { var, body, .. } = &stmts[0] else {
            panic!("{:?}", stmts[0])
        };
        assert_eq!(var.name, "n");
        assert!(matches!(
            &body[0],
            Stmt::Add { value: Expr { kind: ExprKind::Record { ty: None, fields }, .. }, list, .. }
                if fields.len() == 2 && list.name == "found"
        ));
        let Stmt::RepeatWhile { body, .. } = &stmts[1] else {
            panic!("{:?}", stmts[1])
        };
        assert!(matches!(
            &body[0],
            Stmt::Add { value: Expr { kind: ExprKind::Record { ty: Some(t), .. }, .. }, .. }
                if t.text() == "token"
        ));
        assert!(matches!(
            &body[1],
            Stmt::Add { value: Expr { kind: ExprKind::Var(n), .. }, .. } if n == "n"
        ));
    }
}
