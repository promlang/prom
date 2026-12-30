//! The tree of a file in the `prom ast` format, read back into the Rust tree
//! (`src/ast.rs`): how `--selfhost` runs a program from the tree the parser
//! written in prom gives (`selfhost/parser.prom`).
//!
//! The format (`spec/ast.md`) has every node's start and end, but the Rust
//! tree keeps more places than that: the span of every name, of each part of
//! a dotted name, of the last token of a node, and of the prompt of an
//! `ask`. Those are found in the tokens of the file (`prom tokens`, which
//! the prom lexer gives too): where each token starts is in its `line` and
//! `col`, and where it ends is measured in the source, as the Rust lexer
//! reads it. The result is the tree the Rust parser gives for the same
//! file, span for span (`tests/selfhost_tree.rs` checks it on every file of
//! the repository).

use crate::ast::*;
use crate::span::{FileId, SourceFile, Span};
use crate::value::Value as Json;
use unicode_normalization::char::is_combining_mark;

type R<T> = Result<T, String>;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Keyword,
    Symbol,
    Name,
    Text,
    Integer,
    Number,
    Prompt,
    Newline,
    Indent,
    Dedent,
    Eof,
}

struct Token {
    kind: Kind,
    text: String,
    start: usize,
    end: usize,
}

/// Read `tree` (a `file` node) into a [`File`] whose spans are in the file
/// `id`, whose text is `source`. `tokens` are the tokens of the file, in the
/// `prom tokens` format (`spec/tokens.md`).
pub fn read(source: &SourceFile, id: FileId, tokens: &Json, tree: &Json) -> R<File> {
    let r = Reader::new(source, id, tokens)?;
    let decls = list(tree, "declarations")?
        .iter()
        .map(|d| r.decl(d))
        .collect::<R<Vec<_>>>()?;
    Ok(File { decls })
}

/// A token of a file as the prom lexer gives it (the `prom tokens` format,
/// `spec/tokens.md`), with where it starts and ends in the file's text, in
/// bytes, as the Rust lexer's spans do: what the browser playground colors
/// a file by (spec/typed.md §6.59).
pub struct Spanned {
    /// `keyword`, `symbol`, `name`, `text`, `integer`, `number`, `prompt`,
    /// `newline`, `indent`, `dedent` or `eof`.
    pub kind: &'static str,
    /// What the token means (the `text` of the format).
    pub text: String,
    pub start: usize,
    pub end: usize,
}

/// The `tokens` of `source` (the prom lexer's, in the `prom tokens`
/// format) with their places in its text ([`Spanned`]).
pub fn spanned(source: &SourceFile, tokens: &Json) -> R<Vec<Spanned>> {
    let r = Reader::new(source, FileId(0), tokens)?;
    Ok(r.all
        .into_iter()
        .map(|t| Spanned {
            kind: match t.kind {
                Kind::Keyword => "keyword",
                Kind::Symbol => "symbol",
                Kind::Name => "name",
                Kind::Text => "text",
                Kind::Integer => "integer",
                Kind::Number => "number",
                Kind::Prompt => "prompt",
                Kind::Newline => "newline",
                Kind::Indent => "indent",
                Kind::Dedent => "dedent",
                Kind::Eof => "eof",
            },
            text: t.text,
            start: t.start,
            end: t.end,
        })
        .collect())
}

/// [`read`], and the tokens of the file (in the `prom tokens` format,
/// `spec/tokens.md`) as the Rust lexer's [`crate::token::Token`]s, with
/// their spans in the file `id`: each ends where the Rust lexer ends it.
/// The tokens are read once for both: what
/// `prom fmt` took of a file (spec/typed.md §6.61) before it was written in
/// prom (§6.65), `selfhost::fmt_read`.
pub fn read_with_tokens(
    source: &SourceFile,
    id: FileId,
    tokens: &Json,
    tree: &Json,
) -> R<(Vec<crate::token::Token>, R<File>)> {
    let r = Reader::new(source, id, tokens)?;
    let file = list(tree, "declarations").and_then(|ds| {
        let decls = ds.iter().map(|d| r.decl(d)).collect::<R<Vec<_>>>()?;
        Ok(File { decls })
    });
    Ok((r.rust_tokens()?, file))
}

impl Reader<'_> {
    /// The tokens as the Rust lexer's ([`read_with_tokens`]).
    fn rust_tokens(&self) -> R<Vec<crate::token::Token>> {
        use crate::token::{Kw, Tok, Token as T};
        let id = self.id;
        self.all
            .iter()
            .map(|t| {
                let number = || t.text.chars().filter(|&c| c != '_').collect::<String>();
                let tok = match t.kind {
                    Kind::Keyword => Tok::Kw(
                        Kw::from_str(&t.text)
                            .ok_or_else(|| format!("`{}` is not a keyword", t.text))?,
                    ),
                    Kind::Name => Tok::Ident(t.text.clone()),
                    Kind::Text => Tok::Str(t.text.clone()),
                    Kind::Integer => Tok::Int(number().parse().unwrap_or(0)),
                    Kind::Number => Tok::Float(number().parse().unwrap_or(0.0)),
                    Kind::Prompt => Tok::Prompt(t.text.clone()),
                    Kind::Newline => Tok::Newline,
                    Kind::Indent => Tok::Indent,
                    Kind::Dedent => Tok::Dedent,
                    Kind::Eof => Tok::Eof,
                    Kind::Symbol => crate::token::symbol(&t.text)
                        .ok_or_else(|| format!("`{}` is not a symbol", t.text))?,
                };
                Ok(T {
                    tok,
                    span: Span::new(id, t.start, t.end),
                })
            })
            .collect()
    }
}

struct Reader<'a> {
    source: &'a SourceFile,
    id: FileId,
    /// Every token, layout included.
    all: Vec<Token>,
    /// The tokens that hold text (not the end of a line, the start or end
    /// of a block, or the empty prompt of an `ask` with none), as indexes
    /// into `all`: those a node can start or end with (spec/ast.md §2).
    real: Vec<usize>,
}

impl<'a> Reader<'a> {
    fn new(source: &'a SourceFile, id: FileId, tokens: &Json) -> R<Self> {
        let text = source.text();
        let mut all: Vec<Token> = vec![];
        for t in tokens.as_array().ok_or("the tokens are not a list")? {
            let kind = match str_field(t, "kind")? {
                "keyword" => Kind::Keyword,
                "symbol" => Kind::Symbol,
                "name" => Kind::Name,
                "text" => Kind::Text,
                "integer" => Kind::Integer,
                "number" => Kind::Number,
                "prompt" => Kind::Prompt,
                "newline" => Kind::Newline,
                "indent" => Kind::Indent,
                "dedent" => Kind::Dedent,
                "eof" => Kind::Eof,
                k => return Err(format!("a token of an unknown kind `{k}`")),
            };
            let start = source.offset(
                int_field(t, "line")? as usize,
                int_field(t, "col")? as usize,
            );
            all.push(Token {
                kind,
                text: str_field(t, "text")?.to_string(),
                start,
                end: start,
            });
        }
        for i in 0..all.len() {
            let start = all[i].start;
            all[i].end = match all[i].kind {
                Kind::Keyword | Kind::Name => name_end(text, start),
                Kind::Symbol => start + all[i].text.len(),
                Kind::Integer | Kind::Number => number_end(text, start),
                Kind::Text => text_end(text, start),
                // A prompt runs to the end of its last line, where the end
                // of line after it is.
                Kind::Prompt => all.get(i + 1).map_or(text.len(), |t| t.start),
                Kind::Newline => {
                    let after_prompt = i > 0 && all[i - 1].kind == Kind::Prompt;
                    if !after_prompt && text.as_bytes().get(start) == Some(&b'\n') {
                        start + 1
                    } else {
                        start
                    }
                }
                Kind::Indent => {
                    let bytes = text.as_bytes();
                    let mut end = start;
                    while matches!(bytes.get(end), Some(b' ' | b'\t' | b'\r')) {
                        end += 1;
                    }
                    end
                }
                Kind::Dedent | Kind::Eof => start,
            };
        }
        let real = (0..all.len())
            .filter(|&i| match all[i].kind {
                Kind::Newline | Kind::Indent | Kind::Dedent | Kind::Eof => false,
                Kind::Prompt => !all[i].text.is_empty(),
                _ => true,
            })
            .collect();
        Ok(Reader {
            source,
            id,
            all,
            real,
        })
    }

    fn span(&self, start: usize, end: usize) -> Span {
        Span::new(self.id, start, end)
    }

    /// Where a node starts, as an offset in the source.
    fn start(&self, n: &Json) -> R<usize> {
        Ok(self.source.offset(
            int_field(n, "line")? as usize,
            int_field(n, "col")? as usize,
        ))
    }

    /// Just after where a node ends.
    fn end(&self, n: &Json) -> R<usize> {
        Ok(self.source.offset(
            int_field(n, "end_line")? as usize,
            int_field(n, "end_col")? as usize,
        ))
    }

    /// The token (an index into `real`) that starts at `offset`.
    fn at(&self, offset: usize) -> R<usize> {
        let i = self.real.partition_point(|&t| self.all[t].start < offset);
        match self.real.get(i) {
            Some(&t) if self.all[t].start == offset => Ok(i),
            _ => Err(format!("no token starts at {}", self.place(offset))),
        }
    }

    /// The token at `i` (an index into `real`).
    fn tok(&self, i: usize) -> R<&Token> {
        self.real
            .get(i)
            .map(|&t| &self.all[t])
            .ok_or_else(|| "the tree runs past the last token".to_string())
    }

    fn tok_span(&self, i: usize) -> R<Span> {
        let t = self.tok(i)?;
        Ok(self.span(t.start, t.end))
    }

    /// The span of the token that ends at `offset`: the last token of a node.
    fn last(&self, offset: usize) -> R<Span> {
        let i = self.real.partition_point(|&t| self.all[t].start < offset);
        match i.checked_sub(1).map(|i| &self.all[self.real[i]]) {
            Some(t) if t.end == offset => Ok(self.span(t.start, t.end)),
            _ => Err(format!("no token ends at {}", self.place(offset))),
        }
    }

    /// The first token (an index into `real`) that starts at or after
    /// `offset`.
    fn after(&self, offset: usize) -> usize {
        self.real.partition_point(|&t| self.all[t].start < offset)
    }

    fn place(&self, offset: usize) -> String {
        let (line, col) = self.source.line_col(offset);
        format!("line {line}, column {col}")
    }

    /// A name whose token is at `i`.
    fn ident_at(&self, name: &str, i: usize) -> R<Ident> {
        Ok(Ident {
            name: name.to_string(),
            span: self.tok_span(i)?,
        })
    }

    /// The dotted name `text` whose first part is the token at `i`, and the
    /// token after it.
    fn qual(&self, text: &str, mut i: usize) -> R<(QualName, usize)> {
        let mut parts = vec![];
        for (n, part) in text.split('.').enumerate() {
            if n > 0 {
                i += 1; // the `.`
            }
            parts.push(self.ident_at(part, i)?);
            i += 1;
        }
        let span = parts[0].span.to(parts[parts.len() - 1].span);
        Ok((QualName { parts, span }, i))
    }

    // ---------- declarations ----------

    fn decl(&self, n: &Json) -> R<Decl> {
        let (s, e) = (self.start(n)?, self.end(n)?);
        Ok(match str_field(n, "kind")? {
            "use" => {
                let path = str_field(n, "path")?;
                let mut i = self.at(s)? + 1; // after `use`
                let mut segments = vec![];
                for name in path.split('/').skip(1) {
                    i += 1; // the `/`
                    let first = self.tok_span(i)?;
                    let mut last = first;
                    while self
                        .tok(i + 1)
                        .is_ok_and(|t| t.kind == Kind::Symbol && t.text == "-")
                    {
                        i += 2;
                        last = self.tok_span(i)?;
                    }
                    i += 1;
                    segments.push(Ident {
                        name: name.to_string(),
                        span: first.to(last),
                    });
                }
                let alias = match opt_str(n, "alias")? {
                    Some(a) => Some(Ident {
                        name: a.to_string(),
                        span: self.last(e)?,
                    }),
                    None => None,
                };
                Decl::Use(UseDecl {
                    segments,
                    alias,
                    span: self.span(s, e),
                })
            }
            "record_type" => Decl::Record(RecordDecl {
                name: self.ident_at(str_field(n, "name")?, self.at(s)?)?,
                fields: self.field_decls(list(n, "fields")?)?,
                end: self.last(e)?,
            }),
            "choice_type" => {
                let mut options = vec![];
                for o in list(n, "options")? {
                    let fields = match field(o, "fields")? {
                        Json::Missing => None,
                        f => Some(self.field_decls(as_list(f)?)?),
                    };
                    options.push(ChoiceOption {
                        name: self.ident_at(str_field(o, "name")?, self.at(self.start(o)?)?)?,
                        desc: opt_str(o, "description")?.map(String::from),
                        fields,
                        end: self.last(self.end(o)?)?,
                    });
                }
                Decl::Choice(ChoiceDecl {
                    name: self.ident_at(str_field(n, "name")?, self.at(s)?)?,
                    options,
                    end: self.last(e)?,
                })
            }
            "knowledge" => Decl::Knowledge(KnowledgeDecl {
                name: self.ident_at(str_field(n, "name")?, self.at(s)? + 1)?,
                path: str_field(n, "path")?.to_string(),
                path_span: self.last(e)?,
            }),
            "flow" => {
                let mut inputs = vec![];
                for input in list(n, "inputs")? {
                    inputs.push(Input {
                        name: self
                            .ident_at(str_field(input, "name")?, self.at(self.start(input)?)?)?,
                        ty: self.opt_ty(field(input, "type")?)?,
                    });
                }
                Decl::Flow(FlowDecl {
                    name: self.ident_at(str_field(n, "name")?, self.at(s)? + 1)?,
                    inputs,
                    gives: self.opt_ty(field(n, "gives")?)?,
                    gives_optional: bool_field(n, "gives_optional")?,
                    body: self.stmts(field(n, "body")?)?,
                    has_syntax_errors: bool_field(n, "has_syntax_errors")?,
                    end: self.last(e)?,
                })
            }
            "test" => Decl::Test(self.test(n, s, e)?),
            k => return Err(format!("a declaration of an unknown kind `{k}`")),
        })
    }

    fn field_decls(&self, fields: &[Json]) -> R<Vec<Field>> {
        fields
            .iter()
            .map(|f| {
                Ok(Field {
                    name: self.ident_at(str_field(f, "name")?, self.at(self.start(f)?)?)?,
                    ty: self.ty(field(f, "type")?)?,
                    optional: bool_field(f, "optional")?,
                    desc: opt_str(f, "description")?.map(String::from),
                    end: self.last(self.end(f)?)?,
                })
            })
            .collect()
    }

    fn test(&self, n: &Json, s: usize, e: usize) -> R<TestDecl> {
        let name_at = self.at(s)? + 1; // after `test`
        let flow = match opt_str(n, "flow_name")? {
            // `test "name" for <flow>:`
            Some(f) => Some(self.ident_at(f, name_at + 2)?),
            None => None,
        };
        let mut inputs = vec![];
        for i in list(n, "inputs")? {
            inputs.push((
                self.ident_at(str_field(i, "name")?, self.at(self.start(i)?)?)?,
                self.expr(field(i, "value")?)?,
            ));
        }
        let mut pretends = vec![];
        for p in list(n, "pretends")? {
            let (target, _) = self.qual(str_field(p, "target")?, self.at(self.start(p)?)? + 1)?;
            pretends.push(Pretend {
                target,
                values: self.exprs(field(p, "values")?)?,
            });
        }
        let (mut expect, mut expect_start) = (None, None);
        let x = field(n, "expectation")?;
        if !x.is_null() {
            let at = self.at(self.start(x)?)?;
            expect_start = Some(self.tok_span(at)?);
            expect = Some(match str_field(x, "kind")? {
                "expect_steps" => {
                    // `expect steps: a, b.c`
                    let mut i = at + 3;
                    let mut steps = vec![];
                    for (k, step) in list(x, "steps")?.iter().enumerate() {
                        if k > 0 {
                            i += 1; // the `,`
                        }
                        let step = step.as_str().ok_or("a step is not a text")?;
                        let (q, next) = self.qual(step, i)?;
                        steps.push(q);
                        i = next;
                    }
                    Expect::Steps(steps)
                }
                "expect_stop" => Expect::Stop(self.expr(field(x, "message")?)?),
                k => return Err(format!("an expectation of an unknown kind `{k}`")),
            });
        }
        let (mut expect_result, mut result_start) = (None, None);
        let r = field(n, "result")?;
        if !r.is_null() {
            result_start = Some(self.tok_span(self.at(self.start(r)?)?)?);
            expect_result = Some(self.expr(field(r, "value")?)?);
        }
        Ok(TestDecl {
            name: str_field(n, "name")?.to_string(),
            span: self.tok_span(name_at)?,
            flow,
            inputs,
            pretends,
            expect,
            expect_start,
            expect_result,
            result_start,
            end: self.last(e)?,
        })
    }

    // ---------- types ----------

    fn opt_ty(&self, t: &Json) -> R<Option<TypeRef>> {
        if t.is_null() {
            Ok(None)
        } else {
            self.ty(t).map(Some)
        }
    }

    fn ty(&self, t: &Json) -> R<TypeRef> {
        let (s, e) = (self.start(t)?, self.end(t)?);
        let span = self.span(s, e);
        Ok(match str_field(t, "kind")? {
            "named_type" => TypeRef::Named(self.qual(str_field(t, "name")?, self.at(s)?)?.0),
            "yes_no_type" => TypeRef::YesNo(span),
            "list_type" => TypeRef::List(Box::new(self.ty(field(t, "item")?)?), span),
            "table_type" => TypeRef::Table(Box::new(self.ty(field(t, "item")?)?), keys_of(t), span),
            "outcome_type" => TypeRef::Outcome(Box::new(self.ty(field(t, "item")?)?), span),
            // `channel of X`, `task of X`, `shared cell of X` (spec/system.md
            // §12): `dyn` values, whose item the checker alone looks at.
            "handle_type" => {
                let handle = format!("{} of", str_field(t, "handle")?);
                TypeRef::Named(self.qual(&handle, self.at(s)?)?.0)
            }
            "one_of_type" => {
                // `one of a, "b c", d`
                let first = self.at(s)? + 2;
                let mut options = vec![];
                for (k, o) in list(t, "options")?.iter().enumerate() {
                    let o = o.as_str().ok_or("an option is not a text")?;
                    options.push(self.ident_at(o, first + 2 * k)?);
                }
                TypeRef::OneOf(options, span)
            }
            k => return Err(format!("a type of an unknown kind `{k}`")),
        })
    }

    // ---------- statements ----------

    fn stmts(&self, body: &Json) -> R<Vec<Stmt>> {
        as_list(body)?.iter().map(|s| self.stmt(s)).collect()
    }

    fn opt_stmts(&self, body: &Json) -> R<Option<Vec<Stmt>>> {
        if body.is_null() {
            Ok(None)
        } else {
            self.stmts(body).map(Some)
        }
    }

    fn stmt(&self, n: &Json) -> R<Stmt> {
        let (s, e) = (self.start(n)?, self.end(n)?);
        let first = self.at(s)?;
        Ok(match str_field(n, "kind")? {
            "ask" => Stmt::Ask(self.ask(n, s, e)?),
            "set" => Stmt::Set {
                name: self.ident_at(str_field(n, "name")?, first + 1)?,
                value: self.expr(field(n, "value")?)?,
            },
            "add" => {
                let v = field(n, "value")?;
                let name = str_field(n, "list")?;
                if str_field(v, "kind")? == "record" && self.is_block(v)? {
                    // `add to found:` or `add token to found:` + a block: the
                    // record starts at `to`, its type is right after `add`.
                    let to = self.at(self.start(v)?)?;
                    let list = self.ident_at(name, to + 1)?;
                    let value = self.record(v, Some(first + 1))?;
                    Stmt::Add {
                        value,
                        span: self.span(s, list.span.end as usize),
                        list,
                    }
                } else {
                    let list = Ident {
                        name: name.to_string(),
                        span: self.last(e)?,
                    };
                    Stmt::Add {
                        value: self.expr(v)?,
                        list,
                        span: self.span(s, e),
                    }
                }
            }
            "set_entry" => Stmt::SetEntry {
                table: self.ident_at(str_field(n, "table")?, first + 1)?,
                key: self.expr(field(n, "key")?)?,
                value: self.expr(field(n, "value")?)?,
                span: self.tok_span(first)?,
            },
            "remove" => Stmt::Remove {
                key: self.expr(field(n, "key")?)?,
                table: Ident {
                    name: str_field(n, "table")?.to_string(),
                    span: self.last(e)?,
                },
                span: self.span(s, e),
            },
            "if" => {
                let cond = self.expr(field(n, "condition")?)?;
                Stmt::If {
                    span: self.span(s, cond.span.end as usize),
                    cond,
                    then: self.stmts(field(n, "body")?)?,
                    otherwise: self.opt_stmts(field(n, "else_body")?)?,
                    end: self.last(e)?,
                }
            }
            "when" => {
                let subject = self.expr(field(n, "subject")?)?;
                let mut arms = vec![];
                for a in list(n, "arms")? {
                    arms.push(WhenArm {
                        values: self.exprs(field(a, "values")?)?,
                        body: self.stmts(field(a, "body")?)?,
                        start: self.tok_span(self.at(self.start(a)?)?)?,
                        end: self.last(self.end(a)?)?,
                    });
                }
                Stmt::When(WhenGroup {
                    span: self.span(s, subject.span.end as usize),
                    subject,
                    arms,
                    otherwise: self.opt_stmts(field(n, "otherwise_body")?)?,
                    end: self.last(e)?,
                })
            }
            "for_each" => {
                let iter = self.expr(field(n, "in")?)?;
                Stmt::ForEach {
                    var: self.ident_at(str_field(n, "variable")?, first + 2)?,
                    span: self.span(s, iter.span.end as usize),
                    iter,
                    body: self.stmts(field(n, "body")?)?,
                    end: self.last(e)?,
                }
            }
            "for_range" => {
                let to = self.expr(field(n, "to")?)?;
                Stmt::ForRange {
                    var: self.ident_at(str_field(n, "variable")?, first + 2)?,
                    from: self.expr(field(n, "from")?)?,
                    span: self.span(s, to.span.end as usize),
                    to,
                    body: self.stmts(field(n, "body")?)?,
                    end: self.last(e)?,
                }
            }
            "repeat_while" => {
                let cond = self.expr(field(n, "condition")?)?;
                Stmt::RepeatWhile {
                    span: self.span(s, cond.span.end as usize),
                    cond,
                    body: self.stmts(field(n, "body")?)?,
                    end: self.last(e)?,
                }
            }
            "finish" => match field(n, "value")? {
                Json::Missing => Stmt::Finish {
                    value: None,
                    span: self.tok_span(first)?,
                },
                v => {
                    let value = self.expr(v)?;
                    Stmt::Finish {
                        span: self.span(s, value.span.end as usize),
                        value: Some(value),
                    }
                }
            },
            "stop" => {
                let message = self.expr(field(n, "message")?)?;
                Stmt::Stop {
                    span: self.span(s, message.span.end as usize),
                    message,
                }
            }
            // `hand over to <target>`
            "hand_over" => Stmt::HandOver {
                run: self.run(n, first + 3)?,
                span: self.span(s, e),
            },
            "together" => Stmt::Together {
                branches: self.stmts(field(n, "branches")?)?,
                span: self.tok_span(first)?,
                end: self.last(e)?,
            },
            "expression" => Stmt::Expr(self.expr(field(n, "value")?)?),
            k => return Err(format!("a statement of an unknown kind `{k}`")),
        })
    }

    fn ask(&self, n: &Json, s: usize, e: usize) -> R<AskStmt> {
        let name = self.ident_at(str_field(n, "name")?, self.at(s)? + 1)?;
        let about = match field(n, "about")? {
            Json::Missing => None,
            v => Some(self.exprs(v)?),
        };
        let answer_node = field(n, "answer")?;
        let answer = self.ty(answer_node)?;
        // `, using <model>` and `, with <document> and <document>`, in any
        // order and number, after the answer.
        let using_name = opt_str(n, "using")?;
        let with_names = list(n, "with")?;
        let (mut using, mut with) = (None, vec![]);
        let mut i = self.after(self.end(answer_node)?);
        while self
            .tok(i)
            .is_ok_and(|t| t.kind == Kind::Symbol && t.text == ",")
        {
            match self.tok(i + 1)?.text.as_ref() {
                "using" => {
                    let u = using_name.ok_or("`using` with no model in the tree")?;
                    using = Some(self.ident_at(u, i + 2)?);
                    i += 3;
                }
                _ => {
                    i += 2; // `, with`
                    loop {
                        let w = with_names
                            .get(with.len())
                            .and_then(Node::as_str)
                            .ok_or("more documents after `with` than in the tree")?;
                        let (q, next) = self.qual(w, i)?;
                        with.push(q);
                        i = next;
                        if self
                            .tok(i)
                            .is_ok_and(|t| t.kind == Kind::Keyword && t.text == "and")
                        {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
        }
        let prompt = str_field(n, "prompt")?.to_string();
        let prompt_span = if prompt.is_empty() {
            name.span
        } else {
            let t = self
                .all
                .iter()
                .find(|t| t.kind == Kind::Prompt && t.start >= s)
                .ok_or("an `ask` with a prompt but no prompt token")?;
            self.span(t.start, t.end)
        };
        Ok(AskStmt {
            name,
            about,
            answer,
            using,
            with,
            prompt,
            prompt_span,
            end: self.last(e)?,
        })
    }

    /// The `run` of a `run` value or of `hand over to`, whose target starts
    /// at the token `target`.
    fn run(&self, n: &Json, target: usize) -> R<Run> {
        Ok(Run {
            target: self.qual(str_field(n, "target")?, target)?.0,
            args: self.named_values(field(n, "arguments")?)?,
        })
    }

    /// `name: value` nodes.
    fn named_values(&self, pairs: &Json) -> R<Vec<(Ident, Expr)>> {
        as_list(pairs)?
            .iter()
            .map(|p| {
                Ok((
                    self.ident_at(str_field(p, "name")?, self.at(self.start(p)?)?)?,
                    self.expr(field(p, "value")?)?,
                ))
            })
            .collect()
    }

    // ---------- values ----------

    fn exprs(&self, es: &Json) -> R<Vec<Expr>> {
        as_list(es)?.iter().map(|e| self.expr(e)).collect()
    }

    fn boxed(&self, n: &Json, name: &str) -> R<Box<Expr>> {
        Ok(Box::new(self.expr(field(n, name)?)?))
    }

    /// Whether a `record` node is written as a block of fields (`reply:`,
    /// `add to found:`, a test's input or `expect result:`), not in braces:
    /// after its type, if any, comes `:`, not `{` (or the `)` of
    /// `(step.question) { ... }`).
    fn is_block(&self, n: &Json) -> R<bool> {
        let mut i = self.at(self.start(n)?)?;
        while let Ok(t) = self.tok(i) {
            match t.kind {
                Kind::Name => i += 1,
                Kind::Symbol if t.text == "." => i += 1,
                Kind::Symbol => return Ok(t.text == ":"),
                _ => return Ok(true),
            }
        }
        Ok(true)
    }

    /// A `record` node. `type_at` is where its type starts when that is not
    /// where the node starts (`add <type> to <list>:`).
    fn record(&self, n: &Json, type_at: Option<usize>) -> R<Expr> {
        let s = self.start(n)?;
        let mut end = self.end(n)?;
        if self.is_block(n)? {
            // The span of a record written as a block runs to the end of
            // the block: the start of the next line, where the block's
            // `dedent` is. The node ends at its last token.
            let last = self.real[self.after(end) - 1];
            end = self.all[last..]
                .iter()
                .find(|t| t.kind == Kind::Dedent)
                .map_or(self.source.text().len(), |t| t.start);
        }
        let ty = match opt_str(n, "type")? {
            Some(t) => Some(self.qual(t, type_at.map_or_else(|| self.at(s), Ok)?)?.0),
            None => None,
        };
        Ok(Expr {
            kind: ExprKind::Record {
                ty,
                fields: self.named_values(field(n, "fields")?)?,
            },
            span: self.span(s, end),
        })
    }

    fn expr(&self, n: &Json) -> R<Expr> {
        let (s, e) = (self.start(n)?, self.end(n)?);
        let kind = match str_field(n, "kind")? {
            "integer" => ExprKind::Int(
                field(n, "value")?
                    .as_i64()
                    .ok_or("an integer that is not one")?,
            ),
            "number" => ExprKind::Float(
                field(n, "value")?
                    .as_f64()
                    .ok_or("a number that is not one")?,
            ),
            "text" => ExprKind::Str(str_field(n, "value")?.to_string()),
            "yes_no" => ExprKind::Bool(bool_field(n, "value")?),
            "missing" => ExprKind::Missing,
            "name" => ExprKind::Var(str_field(n, "name")?.to_string()),
            "field" => {
                let base = self.boxed(n, "value")?;
                // `name of base` starts with the field's name, before its
                // record; `base.name` ends with it.
                let span = if s < base.span.start as usize {
                    self.tok_span(self.at(s)?)?
                } else {
                    self.last(e)?
                };
                ExprKind::Field(
                    base,
                    Ident {
                        name: str_field(n, "name")?.to_string(),
                        span,
                    },
                )
            }
            "index" => ExprKind::Index(self.boxed(n, "value")?, self.boxed(n, "index")?),
            "call" => ExprKind::Call(
                self.boxed(n, "function")?,
                self.exprs(field(n, "arguments")?)?,
            ),
            // `run <target>`
            "run" => ExprKind::Run(self.run(n, self.at(s)? + 1)?),
            "unary" => {
                let op = match str_field(n, "op")? {
                    "-" => UnOp::Neg,
                    "not" => UnOp::Not,
                    op => return Err(format!("an unknown operator `{op}`")),
                };
                ExprKind::Unary(op, self.boxed(n, "value")?)
            }
            "binary" => {
                let op = match str_field(n, "op")? {
                    "or" => BinOp::Or,
                    "and" => BinOp::And,
                    "==" => BinOp::Eq,
                    "!=" => BinOp::Ne,
                    "<" => BinOp::Lt,
                    "<=" => BinOp::Le,
                    ">" => BinOp::Gt,
                    ">=" => BinOp::Ge,
                    "+" => BinOp::Add,
                    "-" => BinOp::Sub,
                    "*" => BinOp::Mul,
                    "/" => BinOp::Div,
                    op => return Err(format!("an unknown operator `{op}`")),
                };
                ExprKind::Binary(op, self.boxed(n, "left")?, self.boxed(n, "right")?)
            }
            "one_of" => ExprKind::OneOf {
                value: self.boxed(n, "value")?,
                items: self.exprs(field(n, "items")?)?,
                negated: bool_field(n, "negated")?,
            },
            "list" => ExprKind::List(self.exprs(field(n, "items")?)?),
            "new_table" => ExprKind::NewTable(self.ty(field(n, "item")?)?, keys_of(n)),
            "has" => ExprKind::Has(self.boxed(n, "value")?, self.boxed(n, "key")?),
            "update" => ExprKind::Update(
                self.boxed(n, "value")?,
                self.named_values(field(n, "fields")?)?,
            ),
            "record" => return self.record(n, None),
            k => return Err(format!("a value of an unknown kind `{k}`")),
        };
        Ok(Expr {
            kind,
            span: self.span(s, e),
        })
    }
}

/// Just after a name (or a keyword) that starts at `start`, as the Rust
/// lexer reads it: letters, digits, `_` and combining marks.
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

/// Just after a text in quotes: its closing `"`, or where the Rust lexer
/// gives up on a text left open (the end of the line or of the file).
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
                    && let Some((_, len)) = crate::token::unicode_escape(&text[pos + 2..])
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

/// What the reader takes from the values the prom parser gives: they are
/// read as they are, not turned into JSON first.
trait Node {
    fn get(&self, name: &str) -> Option<&Json>;
    fn as_str(&self) -> Option<&str>;
    fn as_i64(&self) -> Option<i64>;
    fn as_bool(&self) -> Option<bool>;
    fn as_array(&self) -> Option<&Vec<Json>>;
    fn is_null(&self) -> bool;
}

impl Node for Json {
    fn get(&self, name: &str) -> Option<&Json> {
        match self {
            Json::Record(r) => r.get(name),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Text(t) | Json::Choice(t) => Some(t.as_str()),
            _ => None,
        }
    }
    fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(n) => Some(*n),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }
    fn as_array(&self) -> Option<&Vec<Json>> {
        match self {
            Json::List(items) => Some(&**items),
            _ => None,
        }
    }
    fn is_null(&self) -> bool {
        matches!(self, Json::Missing)
    }
}

fn field<'j>(n: &'j Json, name: &str) -> R<&'j Json> {
    n.get(name).ok_or_else(|| {
        format!(
            "a `{}` node has no `{name}`",
            n.get("kind").and_then(Node::as_str).unwrap_or("?")
        )
    })
}

fn str_field<'j>(n: &'j Json, name: &str) -> R<&'j str> {
    field(n, name)?
        .as_str()
        .ok_or_else(|| format!("`{name}` is not a text"))
}

fn opt_str<'j>(n: &'j Json, name: &str) -> R<Option<&'j str>> {
    match field(n, name)? {
        Json::Missing => Ok(None),
        v => v
            .as_str()
            .map(Some)
            .ok_or_else(|| format!("`{name}` is not a text")),
    }
}

fn int_field(n: &Json, name: &str) -> R<i64> {
    field(n, name)?
        .as_i64()
        .ok_or_else(|| format!("`{name}` is not an integer"))
}

/// What a `table_type` or `new_table` is keyed by: `by_integer`, which a
/// tree read by a parser older than it (the seed's) does not have.
fn keys_of(n: &Json) -> Keys {
    match n.get("by_integer").and_then(Node::as_bool) {
        Some(true) => Keys::Integer,
        _ => Keys::Text,
    }
}

fn bool_field(n: &Json, name: &str) -> R<bool> {
    field(n, name)?
        .as_bool()
        .ok_or_else(|| format!("`{name}` is not yes or no"))
}

fn as_list(v: &Json) -> R<&[Json]> {
    v.as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "a list was expected".to_string())
}

fn list<'j>(n: &'j Json, name: &str) -> R<&'j [Json]> {
    as_list(field(n, name)?)
}
