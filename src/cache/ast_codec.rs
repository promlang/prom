//! The syntax tree of one file and its syntax errors, as bytes.
//!
//! Spans are written without their file: every span the lexer and the
//! parser make is in the file they read (or in no file), so the reader puts
//! back the [`FileId`] the file has in the project being loaded now, which
//! need not be the one it had when the entry was written.
//!
//! Every type of the tree is matched in full, so a change to `ast.rs` does
//! not compile until this file follows it.

use super::bytes::{Reader, Writer};
use crate::ast::*;
use crate::diag::{Diagnostic, Severity};
use crate::span::{FileId, Span};

/// The tree and syntax errors of a file, as bytes; `None` if a span is in
/// another file (never made by the parser, but then it is not cached).
pub fn encode(file: FileId, ast: &File, diags: &[Diagnostic]) -> Option<Vec<u8>> {
    let mut e = Enc {
        w: Writer::default(),
        file,
        ok: true,
    };
    e.seq(&ast.decls, Enc::decl);
    e.seq(diags, Enc::diag);
    e.ok.then_some(e.w.buf)
}

/// [`encode`] cut into parts of whole declarations, each about `size`
/// bytes or more: each part is the encoding of a file of those
/// declarations, the last one with `diags`. Decoded one by one ([`decode`],
/// on as many threads as there are parts) and their declarations put one
/// after the other, they are the file; `build.rs` writes the selfhost
/// programs' trees so (`crate::cache::ParseCache::prebuilt`).
#[allow(dead_code)] // by `build.rs`
pub fn encode_parts(
    file: FileId,
    ast: &File,
    diags: &[Diagnostic],
    size: usize,
) -> Option<Vec<Vec<u8>>> {
    let mut decls = vec![];
    for d in &ast.decls {
        let mut e = Enc {
            w: Writer::default(),
            file,
            ok: true,
        };
        e.decl(d);
        decls.push(e.ok.then_some(e.w.buf)?);
    }
    let part = |decls: &[Vec<u8>], diags: &[Diagnostic]| {
        let mut e = Enc {
            w: Writer::default(),
            file,
            ok: true,
        };
        e.w.len(decls.len());
        for d in decls {
            e.w.buf.extend_from_slice(d);
        }
        e.seq(diags, Enc::diag);
        e.ok.then_some(e.w.buf)
    };
    let mut parts = vec![];
    let (mut from, mut bytes) = (0, 0);
    for (k, d) in decls.iter().enumerate() {
        bytes += d.len();
        if bytes >= size && k + 1 < decls.len() {
            parts.push(part(&decls[from..=k], &[])?);
            (from, bytes) = (k + 1, 0);
        }
    }
    parts.push(part(&decls[from..], diags)?);
    Some(parts)
}

/// The other way round from [`encode`], with every span in `file`.
pub fn decode(file: FileId, bytes: &[u8]) -> Option<(File, Vec<Diagnostic>)> {
    let mut d = Dec {
        r: Reader::new(bytes),
        file,
    };
    let decls = d.seq(Dec::decl)?;
    let diags = d.seq(Dec::diag)?;
    d.r.at_end().then_some((File { decls }, diags))
}

struct Enc {
    w: Writer,
    file: FileId,
    ok: bool,
}

const NO_FILE: FileId = FileId(u32::MAX);

impl Enc {
    fn seq<T>(&mut self, items: &[T], mut f: impl FnMut(&mut Self, &T)) {
        self.w.len(items.len());
        for i in items {
            f(self, i);
        }
    }

    fn opt<T>(&mut self, item: &Option<T>, f: impl FnOnce(&mut Self, &T)) {
        match item {
            None => self.w.u8(0),
            Some(x) => {
                self.w.u8(1);
                f(self, x);
            }
        }
    }

    fn span(&mut self, s: &Span) {
        match s.file {
            f if f == self.file => self.w.u8(0),
            NO_FILE => self.w.u8(1),
            _ => self.ok = false,
        }
        self.w.uint(u64::from(s.start));
        self.w.uint(u64::from(s.end));
    }

    fn string(&mut self, s: &str) {
        self.w.str(s);
    }

    fn diag(&mut self, d: &Diagnostic) {
        self.w.bool(d.severity == Severity::Error);
        self.w.str(d.code);
        self.w.str(&d.message);
        self.span(&d.span);
        self.opt(&d.label, |e, s| e.string(s));
        self.seq(&d.notes, |e, s| e.string(s));
    }

    fn ident(&mut self, i: &Ident) {
        self.w.str(&i.name);
        self.span(&i.span);
    }

    fn qual(&mut self, q: &QualName) {
        self.seq(&q.parts, Self::ident);
        self.span(&q.span);
    }

    fn decl(&mut self, d: &Decl) {
        match d {
            Decl::Use(u) => {
                self.w.u8(0);
                self.seq(&u.segments, Self::ident);
                self.opt(&u.alias, Self::ident);
                self.span(&u.span);
            }
            Decl::Record(r) => {
                self.w.u8(1);
                self.ident(&r.name);
                self.seq(&r.fields, Self::field);
                self.span(&r.end);
            }
            Decl::Choice(c) => {
                self.w.u8(2);
                self.ident(&c.name);
                self.seq(&c.options, |e, o| {
                    e.ident(&o.name);
                    e.opt(&o.desc, |e, s| e.string(s));
                    e.opt(&o.fields, |e, f| e.seq(f, Self::field));
                    e.span(&o.end);
                });
                self.span(&c.end);
            }
            Decl::Knowledge(k) => {
                self.w.u8(3);
                self.ident(&k.name);
                self.w.str(&k.path);
                self.span(&k.path_span);
            }
            Decl::Flow(f) => {
                self.w.u8(4);
                self.ident(&f.name);
                self.seq(&f.inputs, |e, i| {
                    e.ident(&i.name);
                    e.opt(&i.ty, Self::ty);
                });
                self.opt(&f.gives, Self::ty);
                self.w.bool(f.gives_optional);
                self.seq(&f.body, Self::stmt);
                self.w.bool(f.has_syntax_errors);
                self.span(&f.end);
            }
            Decl::Test(t) => {
                self.w.u8(5);
                self.w.str(&t.name);
                self.span(&t.span);
                self.opt(&t.flow, Self::ident);
                self.seq(&t.inputs, Self::arg);
                self.seq(&t.pretends, |e, p| {
                    e.qual(&p.target);
                    e.seq(&p.values, Self::expr);
                });
                self.opt(&t.expect, |e, x| match x {
                    Expect::Steps(steps) => {
                        e.w.u8(0);
                        e.seq(steps, Self::qual);
                    }
                    Expect::Stop(x) => {
                        e.w.u8(1);
                        e.expr(x);
                    }
                });
                self.opt(&t.expect_start, Self::span);
                self.opt(&t.expect_result, Self::expr);
                self.opt(&t.result_start, Self::span);
                self.span(&t.end);
            }
        }
    }

    fn field(&mut self, f: &Field) {
        self.ident(&f.name);
        self.ty(&f.ty);
        self.w.bool(f.optional);
        self.opt(&f.desc, |e, s| e.string(s));
        self.span(&f.end);
    }

    fn ty(&mut self, t: &TypeRef) {
        match t {
            TypeRef::Named(q) => {
                self.w.u8(0);
                self.qual(q);
            }
            TypeRef::YesNo(s) => {
                self.w.u8(1);
                self.span(s);
            }
            TypeRef::List(t, s) => {
                self.w.u8(2);
                self.ty(t);
                self.span(s);
            }
            TypeRef::OneOf(names, s) => {
                self.w.u8(3);
                self.seq(names, Self::ident);
                self.span(s);
            }
            // `table of X by integer` has a tag of its own, so that trees
            // written before it read the same.
            TypeRef::Table(t, keys, s) => {
                self.w.u8(match keys {
                    Keys::Text => 4,
                    Keys::Integer => 6,
                });
                self.ty(t);
                self.span(s);
            }
            TypeRef::Outcome(t, s) => {
                self.w.u8(5);
                self.ty(t);
                self.span(s);
            }
        }
    }

    fn arg(&mut self, (name, value): &(Ident, Expr)) {
        self.ident(name);
        self.expr(value);
    }

    fn run(&mut self, r: &Run) {
        self.qual(&r.target);
        self.seq(&r.args, Self::arg);
    }

    fn stmts(&mut self, s: &[Stmt]) {
        self.seq(s, Self::stmt);
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Ask(a) => {
                self.w.u8(0);
                self.ident(&a.name);
                self.opt(&a.about, |e, about| e.seq(about, Self::expr));
                self.ty(&a.answer);
                self.opt(&a.using, Self::ident);
                self.seq(&a.with, Self::qual);
                self.w.str(&a.prompt);
                self.span(&a.prompt_span);
                self.span(&a.end);
            }
            Stmt::Set { name, value } => {
                self.w.u8(1);
                self.ident(name);
                self.expr(value);
            }
            Stmt::Add { value, list, span } => {
                self.w.u8(2);
                self.expr(value);
                self.ident(list);
                self.span(span);
            }
            Stmt::SetEntry {
                table,
                key,
                value,
                span,
            } => {
                self.w.u8(3);
                self.ident(table);
                self.expr(key);
                self.expr(value);
                self.span(span);
            }
            Stmt::Remove { key, table, span } => {
                self.w.u8(4);
                self.expr(key);
                self.ident(table);
                self.span(span);
            }
            Stmt::If {
                cond,
                then,
                otherwise,
                span,
                end,
            } => {
                self.w.u8(5);
                self.expr(cond);
                self.stmts(then);
                self.opt(otherwise, |e, s| e.stmts(s));
                self.span(span);
                self.span(end);
            }
            Stmt::When(w) => {
                self.w.u8(6);
                self.expr(&w.subject);
                self.seq(&w.arms, |e, a| {
                    e.seq(&a.values, Self::expr);
                    e.stmts(&a.body);
                    e.span(&a.start);
                    e.span(&a.end);
                });
                self.opt(&w.otherwise, |e, s| e.stmts(s));
                self.span(&w.span);
                self.span(&w.end);
            }
            Stmt::ForEach {
                var,
                iter,
                body,
                span,
                end,
            } => {
                self.w.u8(7);
                self.ident(var);
                self.expr(iter);
                self.stmts(body);
                self.span(span);
                self.span(end);
            }
            Stmt::ForRange {
                var,
                from,
                to,
                body,
                span,
                end,
            } => {
                self.w.u8(8);
                self.ident(var);
                self.expr(from);
                self.expr(to);
                self.stmts(body);
                self.span(span);
                self.span(end);
            }
            Stmt::RepeatWhile {
                cond,
                body,
                span,
                end,
            } => {
                self.w.u8(9);
                self.expr(cond);
                self.stmts(body);
                self.span(span);
                self.span(end);
            }
            Stmt::Finish { value, span } => {
                self.w.u8(10);
                self.opt(value, Self::expr);
                self.span(span);
            }
            Stmt::Stop { message, span } => {
                self.w.u8(11);
                self.expr(message);
                self.span(span);
            }
            Stmt::HandOver { run, span } => {
                self.w.u8(12);
                self.run(run);
                self.span(span);
            }
            Stmt::Together {
                branches,
                span,
                end,
            } => {
                self.w.u8(13);
                self.stmts(branches);
                self.span(span);
                self.span(end);
            }
            Stmt::Expr(x) => {
                self.w.u8(14);
                self.expr(x);
            }
        }
    }

    fn expr(&mut self, x: &Expr) {
        match &x.kind {
            ExprKind::Int(n) => {
                self.w.u8(0);
                self.w.int(*n);
            }
            ExprKind::Float(f) => {
                self.w.u8(1);
                self.w.f64(*f);
            }
            ExprKind::Str(s) => {
                self.w.u8(2);
                self.w.str(s);
            }
            ExprKind::Bool(b) => {
                self.w.u8(3);
                self.w.bool(*b);
            }
            ExprKind::Missing => self.w.u8(4),
            ExprKind::Var(n) => {
                self.w.u8(5);
                self.w.str(n);
            }
            ExprKind::Field(base, name) => {
                self.w.u8(6);
                self.expr(base);
                self.ident(name);
            }
            ExprKind::Index(a, b) => {
                self.w.u8(7);
                self.expr(a);
                self.expr(b);
            }
            ExprKind::Call(f, args) => {
                self.w.u8(8);
                self.expr(f);
                self.seq(args, Self::expr);
            }
            ExprKind::Run(r) => {
                self.w.u8(9);
                self.run(r);
            }
            ExprKind::Unary(op, e) => {
                self.w.u8(10);
                self.w.u8(match op {
                    UnOp::Neg => 0,
                    UnOp::Not => 1,
                });
                self.expr(e);
            }
            ExprKind::Binary(op, a, b) => {
                self.w.u8(11);
                self.w.u8(binop_code(*op));
                self.expr(a);
                self.expr(b);
            }
            ExprKind::OneOf {
                value,
                items,
                negated,
            } => {
                self.w.u8(12);
                self.expr(value);
                self.seq(items, Self::expr);
                self.w.bool(*negated);
            }
            ExprKind::List(items) => {
                self.w.u8(13);
                self.seq(items, Self::expr);
            }
            ExprKind::NewTable(t, keys) => {
                self.w.u8(match keys {
                    Keys::Text => 14,
                    Keys::Integer => 18,
                });
                self.ty(t);
            }
            ExprKind::Has(a, b) => {
                self.w.u8(15);
                self.expr(a);
                self.expr(b);
            }
            ExprKind::Update(base, fields) => {
                self.w.u8(16);
                self.expr(base);
                self.seq(fields, Self::arg);
            }
            ExprKind::Record { ty, fields } => {
                self.w.u8(17);
                self.opt(ty, Self::qual);
                self.seq(fields, Self::arg);
            }
        }
        self.span(&x.span);
    }
}

const BINOPS: [BinOp; 12] = [
    BinOp::Or,
    BinOp::And,
    BinOp::Eq,
    BinOp::Ne,
    BinOp::Lt,
    BinOp::Le,
    BinOp::Gt,
    BinOp::Ge,
    BinOp::Add,
    BinOp::Sub,
    BinOp::Mul,
    BinOp::Div,
];

fn binop_code(op: BinOp) -> u8 {
    match op {
        BinOp::Or => 0,
        BinOp::And => 1,
        BinOp::Eq => 2,
        BinOp::Ne => 3,
        BinOp::Lt => 4,
        BinOp::Le => 5,
        BinOp::Gt => 6,
        BinOp::Ge => 7,
        BinOp::Add => 8,
        BinOp::Sub => 9,
        BinOp::Mul => 10,
        BinOp::Div => 11,
    }
}

/// How deeply types, statements and expressions may be nested in an entry.
/// Deeper trees are read again from their source instead: decoding runs on
/// whatever thread loads the project, whose stack may be small.
const MAX_DEPTH: u32 = 256;

struct Dec<'a> {
    r: Reader<'a>,
    file: FileId,
}

type D<T> = Option<T>;

impl Dec<'_> {
    fn seq<T>(&mut self, mut f: impl FnMut(&mut Self) -> D<T>) -> D<Vec<T>> {
        let n = self.r.len()?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(f(self)?);
        }
        Some(out)
    }

    fn opt<T>(&mut self, f: impl FnOnce(&mut Self) -> D<T>) -> D<Option<T>> {
        match self.r.u8()? {
            0 => Some(None),
            1 => Some(Some(f(self)?)),
            _ => None,
        }
    }

    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> D<T>) -> D<T> {
        if self.r.depth >= MAX_DEPTH {
            return None;
        }
        self.r.depth += 1;
        let out = f(self);
        self.r.depth -= 1;
        out
    }

    fn span(&mut self) -> D<Span> {
        let file = match self.r.u8()? {
            0 => self.file,
            1 => NO_FILE,
            _ => return None,
        };
        let start = self.r.u32()?;
        let end = self.r.u32()?;
        Some(Span { file, start, end })
    }

    fn string(&mut self) -> D<String> {
        self.r.string()
    }

    fn diag(&mut self) -> D<Diagnostic> {
        let severity = if self.r.bool()? {
            Severity::Error
        } else {
            Severity::Warning
        };
        // A code like `E0201`: anything else is not kept for good.
        let code = self.r.str()?;
        if code.len() > 8 || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        let code = crate::diag::static_code(code);
        Some(Diagnostic {
            severity,
            code,
            message: self.string()?,
            span: self.span()?,
            label: self.opt(Self::string)?,
            notes: self.seq(Self::string)?,
        })
    }

    fn ident(&mut self) -> D<Ident> {
        Some(Ident {
            name: self.string()?,
            span: self.span()?,
        })
    }

    fn qual(&mut self) -> D<QualName> {
        Some(QualName {
            parts: self.seq(Self::ident)?,
            span: self.span()?,
        })
    }

    fn decl(&mut self) -> D<Decl> {
        Some(match self.r.u8()? {
            0 => Decl::Use(UseDecl {
                segments: self.seq(Self::ident)?,
                alias: self.opt(Self::ident)?,
                span: self.span()?,
            }),
            1 => Decl::Record(RecordDecl {
                name: self.ident()?,
                fields: self.seq(Self::field)?,
                end: self.span()?,
            }),
            2 => Decl::Choice(ChoiceDecl {
                name: self.ident()?,
                options: self.seq(|d| {
                    Some(ChoiceOption {
                        name: d.ident()?,
                        desc: d.opt(Self::string)?,
                        fields: d.opt(|d| d.seq(Self::field))?,
                        end: d.span()?,
                    })
                })?,
                end: self.span()?,
            }),
            3 => Decl::Knowledge(KnowledgeDecl {
                name: self.ident()?,
                path: self.string()?,
                path_span: self.span()?,
            }),
            4 => Decl::Flow(FlowDecl {
                name: self.ident()?,
                inputs: self.seq(|d| {
                    Some(Input {
                        name: d.ident()?,
                        ty: d.opt(Self::ty)?,
                    })
                })?,
                gives: self.opt(Self::ty)?,
                gives_optional: self.r.bool()?,
                body: self.stmts()?,
                has_syntax_errors: self.r.bool()?,
                end: self.span()?,
            }),
            5 => Decl::Test(TestDecl {
                name: self.string()?,
                span: self.span()?,
                flow: self.opt(Self::ident)?,
                inputs: self.seq(Self::arg)?,
                pretends: self.seq(|d| {
                    Some(Pretend {
                        target: d.qual()?,
                        values: d.seq(Self::expr)?,
                    })
                })?,
                expect: self.opt(|d| match d.r.u8()? {
                    0 => Some(Expect::Steps(d.seq(Self::qual)?)),
                    1 => Some(Expect::Stop(d.expr()?)),
                    _ => None,
                })?,
                expect_start: self.opt(Self::span)?,
                expect_result: self.opt(Self::expr)?,
                result_start: self.opt(Self::span)?,
                end: self.span()?,
            }),
            _ => return None,
        })
    }

    fn field(&mut self) -> D<Field> {
        Some(Field {
            name: self.ident()?,
            ty: self.ty()?,
            optional: self.r.bool()?,
            desc: self.opt(Self::string)?,
            end: self.span()?,
        })
    }

    fn ty(&mut self) -> D<TypeRef> {
        self.nested(|d| {
            Some(match d.r.u8()? {
                0 => TypeRef::Named(d.qual()?),
                1 => TypeRef::YesNo(d.span()?),
                2 => TypeRef::List(Box::new(d.ty()?), d.span()?),
                3 => TypeRef::OneOf(d.seq(Self::ident)?, d.span()?),
                4 => TypeRef::Table(Box::new(d.ty()?), Keys::Text, d.span()?),
                5 => TypeRef::Outcome(Box::new(d.ty()?), d.span()?),
                6 => TypeRef::Table(Box::new(d.ty()?), Keys::Integer, d.span()?),
                _ => return None,
            })
        })
    }

    fn arg(&mut self) -> D<(Ident, Expr)> {
        Some((self.ident()?, self.expr()?))
    }

    fn run(&mut self) -> D<Run> {
        Some(Run {
            target: self.qual()?,
            args: self.seq(Self::arg)?,
        })
    }

    fn stmts(&mut self) -> D<Vec<Stmt>> {
        self.nested(|d| d.seq(Self::stmt))
    }

    fn stmt(&mut self) -> D<Stmt> {
        Some(match self.r.u8()? {
            0 => Stmt::Ask(AskStmt {
                name: self.ident()?,
                about: self.opt(|d| d.seq(Self::expr))?,
                answer: self.ty()?,
                using: self.opt(Self::ident)?,
                with: self.seq(Self::qual)?,
                prompt: self.string()?,
                prompt_span: self.span()?,
                end: self.span()?,
            }),
            1 => Stmt::Set {
                name: self.ident()?,
                value: self.expr()?,
            },
            2 => Stmt::Add {
                value: self.expr()?,
                list: self.ident()?,
                span: self.span()?,
            },
            3 => Stmt::SetEntry {
                table: self.ident()?,
                key: self.expr()?,
                value: self.expr()?,
                span: self.span()?,
            },
            4 => Stmt::Remove {
                key: self.expr()?,
                table: self.ident()?,
                span: self.span()?,
            },
            5 => Stmt::If {
                cond: self.expr()?,
                then: self.stmts()?,
                otherwise: self.opt(Self::stmts)?,
                span: self.span()?,
                end: self.span()?,
            },
            6 => Stmt::When(WhenGroup {
                subject: self.expr()?,
                arms: self.seq(|d| {
                    Some(WhenArm {
                        values: d.seq(Self::expr)?,
                        body: d.stmts()?,
                        start: d.span()?,
                        end: d.span()?,
                    })
                })?,
                otherwise: self.opt(Self::stmts)?,
                span: self.span()?,
                end: self.span()?,
            }),
            7 => Stmt::ForEach {
                var: self.ident()?,
                iter: self.expr()?,
                body: self.stmts()?,
                span: self.span()?,
                end: self.span()?,
            },
            8 => Stmt::ForRange {
                var: self.ident()?,
                from: self.expr()?,
                to: self.expr()?,
                body: self.stmts()?,
                span: self.span()?,
                end: self.span()?,
            },
            9 => Stmt::RepeatWhile {
                cond: self.expr()?,
                body: self.stmts()?,
                span: self.span()?,
                end: self.span()?,
            },
            10 => Stmt::Finish {
                value: self.opt(Self::expr)?,
                span: self.span()?,
            },
            11 => Stmt::Stop {
                message: self.expr()?,
                span: self.span()?,
            },
            12 => Stmt::HandOver {
                run: self.run()?,
                span: self.span()?,
            },
            13 => Stmt::Together {
                branches: self.stmts()?,
                span: self.span()?,
                end: self.span()?,
            },
            14 => Stmt::Expr(self.expr()?),
            _ => return None,
        })
    }

    fn boxed(&mut self) -> D<Box<Expr>> {
        self.expr().map(Box::new)
    }

    fn expr(&mut self) -> D<Expr> {
        self.nested(|d| {
            let kind = match d.r.u8()? {
                0 => ExprKind::Int(d.r.int()?),
                1 => ExprKind::Float(d.r.f64()?),
                2 => ExprKind::Str(d.string()?),
                3 => ExprKind::Bool(d.r.bool()?),
                4 => ExprKind::Missing,
                5 => ExprKind::Var(d.string()?),
                6 => ExprKind::Field(d.boxed()?, d.ident()?),
                7 => ExprKind::Index(d.boxed()?, d.boxed()?),
                8 => ExprKind::Call(d.boxed()?, d.seq(Self::expr)?),
                9 => ExprKind::Run(d.run()?),
                10 => {
                    let op = match d.r.u8()? {
                        0 => UnOp::Neg,
                        1 => UnOp::Not,
                        _ => return None,
                    };
                    ExprKind::Unary(op, d.boxed()?)
                }
                11 => {
                    let op = *BINOPS.get(usize::from(d.r.u8()?))?;
                    ExprKind::Binary(op, d.boxed()?, d.boxed()?)
                }
                12 => ExprKind::OneOf {
                    value: d.boxed()?,
                    items: d.seq(Self::expr)?,
                    negated: d.r.bool()?,
                },
                13 => ExprKind::List(d.seq(Self::expr)?),
                14 => ExprKind::NewTable(d.ty()?, Keys::Text),
                15 => ExprKind::Has(d.boxed()?, d.boxed()?),
                16 => ExprKind::Update(d.boxed()?, d.seq(Self::arg)?),
                17 => ExprKind::Record {
                    ty: d.opt(Self::qual)?,
                    fields: d.seq(Self::arg)?,
                },
                18 => ExprKind::NewTable(d.ty()?, Keys::Integer),
                _ => return None,
            };
            Some(Expr {
                kind,
                span: d.span()?,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file's tree and syntax errors, as the parser written in prom reads
    /// them (`crate::cache::parse`).
    fn parse(file: FileId, src: &str) -> (File, Vec<Diagnostic>) {
        crate::cache::parse(file, src)
    }

    fn every_prom_file(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "target" {
                continue;
            }
            if p.is_dir() {
                every_prom_file(&p, out);
            } else if p.extension().is_some_and(|x| x == "prom") {
                out.push(p);
            }
        }
    }

    /// Every `.prom` file of the repository, read back from its bytes, is
    /// the tree and the syntax errors the parser gave, in another file.
    #[test]
    fn every_file_round_trips() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let mut files = vec![];
        for d in ["examples", "selfhost", "tests"] {
            every_prom_file(&root.join(d), &mut files);
        }
        assert!(files.len() > 20);
        for path in files {
            let src = std::fs::read_to_string(&path).unwrap();
            let (ast, diags) = parse(FileId(3), &src);
            let bytes = encode(FileId(3), &ast, &diags).unwrap();
            let (back, back_diags) = decode(FileId(7), &bytes).unwrap();
            let (want, want_diags) = parse(FileId(7), &src);
            assert_eq!(
                format!("{want:?}"),
                format!("{back:?}"),
                "{}",
                path.display()
            );
            assert_eq!(
                format!("{want_diags:?}"),
                format!("{back_diags:?}"),
                "{}",
                path.display()
            );
            // Cut short or with a byte changed, it is refused or read as
            // something; it never panics.
            for cut in [0, bytes.len() / 3, bytes.len().saturating_sub(1)] {
                assert!(decode(FileId(7), &bytes[..cut]).is_none());
            }
            let mut flipped = bytes.clone();
            for i in (0..flipped.len()).step_by(97) {
                flipped[i] ^= 0x5a;
                let _ = decode(FileId(7), &flipped);
            }
        }
    }
}
