//! The syntax tree of one file and its syntax errors, as bytes: how a seed
//! of format 2 holds each file's tree, read while the seed is refreshed to
//! format 3, which holds declarations (spec/typed.md §6.97). Only reading
//! is left.

use super::bytes::Reader;
use crate::ast::*;
use crate::diag::{Diagnostic, Severity};
use crate::span::{FileId, Span};

/// The tree and syntax errors of a file, with every span in `file`.
pub fn decode(file: FileId, bytes: &[u8]) -> Option<(File, Vec<Diagnostic>)> {
    let mut d = Dec {
        r: Reader::new(bytes),
        file,
    };
    let decls = d.seq(Dec::decl)?;
    let diags = d.seq(Dec::diag)?;
    d.r.at_end().then_some((File { decls }, diags))
}

const NO_FILE: FileId = FileId(u32::MAX);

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
