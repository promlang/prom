//! `prom ast`: the parser's output as JSON.
//!
//! This is the reference format for checking another parser (the parser
//! written in prom, `selfhost/parser.prom`) node by node against this one. The format is
//! documented in `spec/ast.md`; keep the two in sync.
//!
//! Every node is an object whose first keys are `kind`, `line` and
//! `col` (1-based, columns in characters) of where it starts, `end_line` and
//! `end_col` of the character just after it, followed by its own fields in a
//! fixed order. Names are plain strings, dotted names are
//! joined with `.`, and an absent optional part is `null`.

use crate::ast::*;
use crate::span::{SourceFile, Span};
use crate::token::{Kw, Tok, Token};

/// A JSON value whose objects keep their keys in the order they were added.
/// Also used by `prom check --json` (`check_json.rs`).
pub(crate) enum J {
    Null,
    Bool(bool),
    Int(i64),
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(&'static str, J)>),
}

impl J {
    pub(crate) fn write(&self, out: &mut String, depth: usize) {
        match self {
            J::Null => out.push_str("null"),
            J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            J::Int(n) => out.push_str(&n.to_string()),
            J::Num(f) => match serde_json::Number::from_f64(*f) {
                Some(n) => out.push_str(&n.to_string()),
                None => out.push_str("null"),
            },
            J::Str(s) => out.push_str(&serde_json::Value::String(s.clone()).to_string()),
            J::Arr(items) if items.is_empty() => out.push_str("[]"),
            J::Arr(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    newline(out, depth + 1);
                    item.write(out, depth + 1);
                }
                newline(out, depth);
                out.push(']');
            }
            J::Obj(fields) if fields.is_empty() => out.push_str("{}"),
            J::Obj(fields) => {
                out.push('{');
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    newline(out, depth + 1);
                    out.push('"');
                    out.push_str(k);
                    out.push_str("\": ");
                    v.write(out, depth + 1);
                }
                newline(out, depth);
                out.push('}');
            }
        }
    }
}

fn newline(out: &mut String, depth: usize) {
    out.push('\n');
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn s(text: &str) -> J {
    J::Str(text.to_string())
}

fn opt<T>(x: Option<T>, f: impl FnOnce(T) -> J) -> J {
    x.map(f).unwrap_or(J::Null)
}

struct Dumper<'a> {
    file: &'a SourceFile,
    /// The tokens that hold text (no layout tokens, no empty prompt), in
    /// source order.
    tokens: Vec<&'a Token>,
}

impl Dumper<'_> {
    /// A node: `kind`, `line`, `col`, `end_line`, `end_col`, then `fields`.
    /// It starts where `at` starts and ends where `end` ends.
    fn node(&self, kind: &'static str, at: Span, end: Span, fields: Vec<(&'static str, J)>) -> J {
        let (line, col) = self.file.line_col(at.start as usize);
        let (end_line, end_col) = self.file.line_col(end.end as usize);
        let mut all = vec![
            ("kind", s(kind)),
            ("line", J::Int(line as i64)),
            ("col", J::Int(col as i64)),
            ("end_line", J::Int(end_line as i64)),
            ("end_col", J::Int(end_col as i64)),
        ];
        all.extend(fields);
        J::Obj(all)
    }

    /// Where a value ends: its span, except for a record written as a block,
    /// whose span runs on to the end of the block (the start of the next
    /// line) and which ends at the last token inside the block.
    fn expr_end(&self, e: &Expr) -> Span {
        if matches!(e.kind, ExprKind::Record { .. }) {
            let i = self.tokens.partition_point(|t| t.span.start < e.span.start);
            let braces = self.tokens.get(i).is_some_and(|t| t.tok == Tok::LBrace);
            if !braces {
                let j = self.tokens.partition_point(|t| t.span.start < e.span.end);
                return self.tokens[j - 1].span;
            }
        }
        e.span
    }

    /// The keyword token right before `span`. The tree keeps the position of
    /// a `set` line's name but not of the `set` itself; this finds it.
    fn keyword_before(&self, span: Span, kw: Kw) -> Span {
        let i = self.tokens.partition_point(|t| t.span.start < span.start);
        let before = self.tokens[i - 1];
        debug_assert_eq!(before.tok, Tok::Kw(kw));
        before.span
    }

    fn file(&self, f: &File) -> J {
        let decls = f.decls.iter().map(|d| self.decl(d)).collect();
        let (end_line, end_col) = self.file.line_col(self.file.text().len());
        J::Obj(vec![
            ("kind", s("file")),
            ("line", J::Int(1)),
            ("col", J::Int(1)),
            ("end_line", J::Int(end_line as i64)),
            ("end_col", J::Int(end_col as i64)),
            ("declarations", J::Arr(decls)),
        ])
    }

    fn decl(&self, d: &Decl) -> J {
        match d {
            Decl::Use(u) => self.node(
                "use",
                u.span,
                u.span,
                vec![
                    ("path", J::Str(u.path())),
                    ("alias", opt(u.alias.as_ref(), |a| s(&a.name))),
                ],
            ),
            Decl::Record(r) => self.node(
                "record_type",
                r.name.span,
                r.end,
                vec![
                    ("name", s(&r.name.name)),
                    ("fields", self.field_decls(&r.fields)),
                ],
            ),
            Decl::Choice(c) => self.node(
                "choice_type",
                c.name.span,
                c.end,
                vec![
                    ("name", s(&c.name.name)),
                    (
                        "options",
                        J::Arr(
                            c.options
                                .iter()
                                .map(|o| {
                                    self.node(
                                        "option",
                                        o.name.span,
                                        o.end,
                                        vec![
                                            ("name", s(&o.name.name)),
                                            ("description", opt(o.desc.as_deref(), s)),
                                            (
                                                "fields",
                                                opt(o.fields.as_ref(), |f| self.field_decls(f)),
                                            ),
                                        ],
                                    )
                                })
                                .collect(),
                        ),
                    ),
                ],
            ),
            Decl::Knowledge(k) => self.node(
                "knowledge",
                self.keyword_before(k.name.span, Kw::Knowledge),
                k.path_span,
                vec![("name", s(&k.name.name)), ("path", s(&k.path))],
            ),
            Decl::Flow(f) => self.node(
                "flow",
                self.keyword_before(f.name.span, Kw::Flow),
                f.end,
                vec![
                    ("name", s(&f.name.name)),
                    (
                        "inputs",
                        J::Arr(
                            f.inputs
                                .iter()
                                .map(|i| {
                                    self.node(
                                        "input",
                                        i.name.span,
                                        i.ty.as_ref().map_or(i.name.span, |t| t.span()),
                                        vec![
                                            ("name", s(&i.name.name)),
                                            ("type", opt(i.ty.as_ref(), |t| self.ty(t))),
                                        ],
                                    )
                                })
                                .collect(),
                        ),
                    ),
                    ("gives", opt(f.gives.as_ref(), |t| self.ty(t))),
                    ("gives_optional", J::Bool(f.gives_optional)),
                    ("has_syntax_errors", J::Bool(f.has_syntax_errors)),
                    ("body", self.stmts(&f.body)),
                ],
            ),
            Decl::Test(t) => self.test(t),
        }
    }

    fn field_decls(&self, fields: &[Field]) -> J {
        J::Arr(
            fields
                .iter()
                .map(|f| {
                    self.node(
                        "field_decl",
                        f.name.span,
                        f.end,
                        vec![
                            ("name", s(&f.name.name)),
                            ("type", self.ty(&f.ty)),
                            ("optional", J::Bool(f.optional)),
                            ("description", opt(f.desc.as_deref(), s)),
                        ],
                    )
                })
                .collect(),
        )
    }

    fn test(&self, t: &TestDecl) -> J {
        let inputs = t
            .inputs
            .iter()
            .map(|(n, v)| {
                self.node(
                    "test_input",
                    n.span,
                    self.expr_end(v),
                    vec![("name", s(&n.name)), ("value", self.expr(v))],
                )
            })
            .collect();
        let pretends = t
            .pretends
            .iter()
            .map(|p| {
                self.node(
                    "pretend",
                    self.keyword_before(p.target.span, Kw::Pretend),
                    p.values.last().map_or(p.target.span, |v| self.expr_end(v)),
                    vec![
                        ("target", J::Str(p.target.text())),
                        ("values", self.exprs(&p.values)),
                    ],
                )
            })
            .collect();
        let expectation = match (&t.expect, t.expect_start) {
            (Some(Expect::Steps(steps)), Some(at)) => self.node(
                "expect_steps",
                at,
                steps.last().map_or(at, |q| q.span),
                vec![(
                    "steps",
                    J::Arr(steps.iter().map(|q| J::Str(q.text())).collect()),
                )],
            ),
            (Some(Expect::Stop(e)), Some(at)) => self.node(
                "expect_stop",
                at,
                self.expr_end(e),
                vec![("message", self.expr(e))],
            ),
            _ => J::Null,
        };
        let result = match (&t.expect_result, t.result_start) {
            (Some(e), Some(at)) => self.node(
                "expect_result",
                at,
                self.expr_end(e),
                vec![("value", self.expr(e))],
            ),
            _ => J::Null,
        };
        self.node(
            "test",
            self.keyword_before(t.span, Kw::Test),
            t.end,
            vec![
                ("name", s(&t.name)),
                ("flow_name", opt(t.flow.as_ref(), |f| s(&f.name))),
                ("inputs", J::Arr(inputs)),
                ("pretends", J::Arr(pretends)),
                ("expectation", expectation),
                ("result", result),
            ],
        )
    }

    fn ty(&self, t: &TypeRef) -> J {
        match t {
            TypeRef::Named(q) => self.node(
                "named_type",
                q.span,
                q.span,
                vec![("name", J::Str(q.text()))],
            ),
            TypeRef::YesNo(sp) => self.node("yes_no_type", *sp, *sp, vec![]),
            TypeRef::List(inner, sp) => {
                self.node("list_type", *sp, *sp, vec![("item", self.ty(inner))])
            }
            TypeRef::Table(inner, sp) => {
                self.node("table_type", *sp, *sp, vec![("item", self.ty(inner))])
            }
            TypeRef::OneOf(opts, sp) => self.node(
                "one_of_type",
                *sp,
                *sp,
                vec![("options", J::Arr(opts.iter().map(|o| s(&o.name)).collect()))],
            ),
        }
    }

    fn stmts(&self, body: &[Stmt]) -> J {
        J::Arr(body.iter().map(|st| self.stmt(st)).collect())
    }

    fn opt_stmts(&self, body: Option<&Vec<Stmt>>) -> J {
        opt(body, |b| self.stmts(b))
    }

    fn stmt(&self, st: &Stmt) -> J {
        match st {
            Stmt::Ask(a) => self.node(
                "ask",
                self.keyword_before(a.name.span, Kw::Ask),
                a.end,
                vec![
                    ("name", s(&a.name.name)),
                    ("about", opt(a.about.as_deref(), |v| self.exprs(v))),
                    ("answer", self.ty(&a.answer)),
                    ("using", opt(a.using.as_ref(), |u| s(&u.name))),
                    (
                        "with",
                        J::Arr(a.with.iter().map(|q| J::Str(q.text())).collect()),
                    ),
                    ("prompt", s(&a.prompt)),
                ],
            ),
            Stmt::Set { name, value } => self.node(
                "set",
                self.keyword_before(name.span, Kw::Set),
                self.expr_end(value),
                vec![("name", s(&name.name)), ("value", self.expr(value))],
            ),
            Stmt::Add { value, list, span } => self.node(
                "add",
                *span,
                if value.span.end > list.span.end {
                    // `add to found:` + a block: the record comes last.
                    self.expr_end(value)
                } else {
                    list.span
                },
                vec![("value", self.expr(value)), ("list", s(&list.name))],
            ),
            Stmt::SetEntry {
                table,
                key,
                value,
                span,
            } => self.node(
                "set_entry",
                *span,
                self.expr_end(value),
                vec![
                    ("table", s(&table.name)),
                    ("key", self.expr(key)),
                    ("value", self.expr(value)),
                ],
            ),
            Stmt::Remove { key, table, span } => self.node(
                "remove",
                *span,
                *span,
                vec![("key", self.expr(key)), ("table", s(&table.name))],
            ),
            Stmt::If {
                cond,
                then,
                otherwise,
                span,
                end,
            } => self.node(
                "if",
                *span,
                *end,
                vec![
                    ("condition", self.expr(cond)),
                    ("body", self.stmts(then)),
                    ("else_body", self.opt_stmts(otherwise.as_ref())),
                ],
            ),
            Stmt::When(g) => self.node(
                "when",
                g.span,
                g.end,
                vec![
                    ("subject", self.expr(&g.subject)),
                    (
                        "arms",
                        J::Arr(
                            g.arms
                                .iter()
                                .map(|arm| {
                                    self.node(
                                        "when_arm",
                                        arm.start,
                                        arm.end,
                                        vec![
                                            ("values", self.exprs(&arm.values)),
                                            ("body", self.stmts(&arm.body)),
                                        ],
                                    )
                                })
                                .collect(),
                        ),
                    ),
                    ("otherwise_body", self.opt_stmts(g.otherwise.as_ref())),
                ],
            ),
            Stmt::ForEach {
                var,
                iter,
                body,
                span,
                end,
            } => self.node(
                "for_each",
                *span,
                *end,
                vec![
                    ("variable", s(&var.name)),
                    ("in", self.expr(iter)),
                    ("body", self.stmts(body)),
                ],
            ),
            Stmt::ForRange {
                var,
                from,
                to,
                body,
                span,
                end,
            } => self.node(
                "for_range",
                *span,
                *end,
                vec![
                    ("variable", s(&var.name)),
                    ("from", self.expr(from)),
                    ("to", self.expr(to)),
                    ("body", self.stmts(body)),
                ],
            ),
            Stmt::RepeatWhile {
                cond,
                body,
                span,
                end,
            } => self.node(
                "repeat_while",
                *span,
                *end,
                vec![("condition", self.expr(cond)), ("body", self.stmts(body))],
            ),
            Stmt::Finish { value, span } => self.node(
                "finish",
                *span,
                value.as_ref().map_or(*span, |v| self.expr_end(v)),
                vec![("value", opt(value.as_ref(), |v| self.expr(v)))],
            ),
            Stmt::Stop { message, span } => self.node(
                "stop",
                *span,
                self.expr_end(message),
                vec![("message", self.expr(message))],
            ),
            Stmt::HandOver { run, span } => self.node("hand_over", *span, *span, self.run(run)),
            Stmt::Together {
                branches,
                span,
                end,
            } => self.node(
                "together",
                *span,
                *end,
                vec![("branches", self.stmts(branches))],
            ),
            Stmt::Expr(e) => self.node(
                "expression",
                e.span,
                self.expr_end(e),
                vec![("value", self.expr(e))],
            ),
        }
    }

    /// The fields of a `run` node (or of `hand over`): `target`, `arguments`.
    fn run(&self, r: &Run) -> Vec<(&'static str, J)> {
        vec![
            ("target", J::Str(r.target.text())),
            ("arguments", self.named_values("argument", &r.args)),
        ]
    }

    /// `name: value` pairs, each a node of kind `kind`.
    fn named_values(&self, kind: &'static str, pairs: &[(Ident, Expr)]) -> J {
        J::Arr(
            pairs
                .iter()
                .map(|(n, v)| {
                    self.node(
                        kind,
                        n.span,
                        self.expr_end(v),
                        vec![("name", s(&n.name)), ("value", self.expr(v))],
                    )
                })
                .collect(),
        )
    }

    fn exprs(&self, es: &[Expr]) -> J {
        J::Arr(es.iter().map(|e| self.expr(e)).collect())
    }

    fn expr(&self, e: &Expr) -> J {
        let (kind, fields) = match &e.kind {
            ExprKind::Int(n) => ("integer", vec![("value", J::Int(*n))]),
            ExprKind::Float(f) => ("number", vec![("value", J::Num(*f))]),
            ExprKind::Str(t) => ("text", vec![("value", s(t))]),
            ExprKind::Bool(b) => ("yes_no", vec![("value", J::Bool(*b))]),
            ExprKind::Missing => ("missing", vec![]),
            ExprKind::Var(n) => ("name", vec![("name", s(n))]),
            ExprKind::Field(base, f) => (
                "field",
                vec![("value", self.expr(base)), ("name", s(&f.name))],
            ),
            ExprKind::Index(base, i) => (
                "index",
                vec![("value", self.expr(base)), ("index", self.expr(i))],
            ),
            ExprKind::Call(f, args) => (
                "call",
                vec![("function", self.expr(f)), ("arguments", self.exprs(args))],
            ),
            ExprKind::Run(r) => ("run", self.run(r)),
            ExprKind::Unary(op, v) => {
                let op = match op {
                    UnOp::Neg => "-",
                    UnOp::Not => "not",
                };
                ("unary", vec![("op", s(op)), ("value", self.expr(v))])
            }
            ExprKind::Binary(op, l, r) => (
                "binary",
                vec![
                    ("op", s(bin_op(*op))),
                    ("left", self.expr(l)),
                    ("right", self.expr(r)),
                ],
            ),
            ExprKind::OneOf {
                value,
                items,
                negated,
            } => (
                "one_of",
                vec![
                    ("value", self.expr(value)),
                    ("items", self.exprs(items)),
                    ("negated", J::Bool(*negated)),
                ],
            ),
            ExprKind::List(items) => ("list", vec![("items", self.exprs(items))]),
            ExprKind::NewTable(t) => ("new_table", vec![("item", self.ty(t))]),
            ExprKind::Has(t, k) => ("has", vec![("value", self.expr(t)), ("key", self.expr(k))]),
            ExprKind::Update(base, fields) => (
                "update",
                vec![
                    ("value", self.expr(base)),
                    ("fields", self.named_values("field_value", fields)),
                ],
            ),
            ExprKind::Record { ty, fields } => (
                "record",
                vec![
                    ("type", opt(ty.as_ref(), |q| J::Str(q.text()))),
                    ("fields", self.named_values("field_value", fields)),
                ],
            ),
        };
        self.node(kind, e.span, self.expr_end(e), fields)
    }
}

/// The `op` of a `binary` node. `is` and `==` are the same operator, and so
/// are `is not` and `!=`.
pub fn bin_op(op: BinOp) -> &'static str {
    match op {
        BinOp::Or => "or",
        BinOp::And => "and",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
    }
}

/// The tree of one file as pretty JSON (2-space indent, keys in a fixed
/// order), ending in `\n`. `tokens` are the lexer's tokens the tree was
/// parsed from.
pub fn json(file: &SourceFile, tokens: &[Token], tree: &File) -> String {
    let tokens = tokens
        .iter()
        .filter(|t| match &t.tok {
            Tok::Newline | Tok::Indent | Tok::Dedent | Tok::Eof => false,
            Tok::Prompt(text) => !text.is_empty(),
            _ => true,
        })
        .collect();
    let d = Dumper { file, tokens };
    let mut out = String::new();
    d.file(tree).write(&mut out, 0);
    out.push('\n');
    out
}
