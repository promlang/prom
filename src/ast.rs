//! Syntax tree of a `.prom` file.
//!
//! The tree only describes the *structure*. Prompt bodies are kept as opaque
//! text plus the span they came from; nothing here interprets them.

use crate::span::Span;

#[derive(Clone, Debug)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

/// A dotted name such as `Billing.handle` or `prom.aiProvider`.
#[derive(Clone, Debug)]
pub struct QualName {
    pub parts: Vec<Ident>,
    pub span: Span,
}

impl QualName {
    pub fn text(&self) -> String {
        self.parts
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(".")
    }
}

#[derive(Debug)]
pub struct Module {
    pub name: Ident,
    pub decls: Vec<Decl>,
}

#[derive(Debug)]
pub enum Decl {
    Use(UseDecl),
    Provider(ProviderDecl),
    Type(TypeDecl),
    Enum(EnumDecl),
    Knowledge(KnowledgeDecl),
    Fn(FnDecl),
}

#[derive(Debug)]
pub enum UseDecl {
    /// `use prom.aiProvider`
    Std { path: QualName },
    /// `use Billing from "./billing.prom"`
    Local {
        alias: Ident,
        path: String,
        path_span: Span,
    },
}

#[derive(Debug)]
pub struct ProviderDecl {
    pub name: Ident,
    pub value: Expr,
}

#[derive(Debug)]
pub struct TypeDecl {
    pub name: Ident,
    pub fields: Vec<Field>,
}

#[derive(Debug)]
pub struct Field {
    pub name: Ident,
    pub ty: TypeRef,
    pub desc: Option<String>,
}

#[derive(Debug)]
pub struct EnumDecl {
    pub name: Ident,
    pub variants: Vec<Variant>,
}

#[derive(Debug)]
pub struct Variant {
    pub name: Ident,
    pub desc: Option<String>,
}

#[derive(Debug)]
pub struct KnowledgeDecl {
    pub name: Ident,
    pub value: Expr,
}

#[derive(Clone, Debug)]
pub enum TypeRef {
    Named(QualName),
    List(Box<TypeRef>, Span),
    Optional(Box<TypeRef>, Span),
}

impl TypeRef {
    pub fn span(&self) -> Span {
        match self {
            TypeRef::Named(q) => q.span,
            TypeRef::List(_, s) | TypeRef::Optional(_, s) => *s,
        }
    }
}

#[derive(Debug)]
pub struct FnDecl {
    pub name: Ident,
    pub params: Vec<Param>,
    pub ret: TypeRef,
    pub body: Vec<Stmt>,
    pub examples: Vec<Example>,
}

#[derive(Debug)]
pub struct Param {
    pub name: Ident,
    pub ty: TypeRef,
}

#[derive(Debug)]
pub enum Stmt {
    Step(StepStmt),
    Let {
        name: Ident,
        value: Expr,
    },
    Assign {
        name: Ident,
        value: Expr,
    },
    If {
        cond: Expr,
        then: Vec<Stmt>,
        otherwise: Option<Vec<Stmt>>,
        span: Span,
    },
    Match {
        subject: Expr,
        arms: Vec<Arm>,
        span: Span,
    },
    For {
        var: Ident,
        iter: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    Return {
        value: Expr,
        span: Span,
    },
    Fail {
        message: Expr,
        span: Span,
    },
    Expr(Expr),
}

impl Stmt {
    pub fn span(&self) -> Span {
        match self {
            Stmt::Step(s) => s.name.span,
            Stmt::Let { name, .. } | Stmt::Assign { name, .. } => name.span,
            Stmt::If { span, .. }
            | Stmt::Match { span, .. }
            | Stmt::For { span, .. }
            | Stmt::Return { span, .. }
            | Stmt::Fail { span, .. } => *span,
            Stmt::Expr(e) => e.span,
        }
    }
}

#[derive(Debug)]
pub struct StepStmt {
    pub name: Ident,
    pub args: Vec<StepArg>,
    pub ret: TypeRef,
    pub using: Option<QualName>,
    pub with: Vec<QualName>,
    pub prompt: String,
    pub prompt_span: Span,
}

#[derive(Debug)]
pub struct StepArg {
    /// Explicit name (`total = a + b`); `None` means the argument is a plain variable.
    pub name: Option<Ident>,
    pub value: Expr,
}

#[derive(Debug)]
pub struct Arm {
    pub pattern: Pattern,
    pub body: Vec<Stmt>,
}

#[derive(Debug)]
pub enum Pattern {
    Wildcard(Span),
    Variant(Ident),
    Literal(Expr),
}

impl Pattern {
    pub fn span(&self) -> Span {
        match self {
            Pattern::Wildcard(s) => *s,
            Pattern::Variant(i) => i.span,
            Pattern::Literal(e) => e.span,
        }
    }
}

#[derive(Debug)]
pub struct Example {
    pub name: String,
    pub span: Span,
    pub input: Option<Expr>,
    pub given: Option<Expr>,
    pub path: Option<Vec<QualName>>,
    pub fails: Option<Expr>,
}

#[derive(Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug)]
pub enum ExprKind {
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
    Null,
    Var(String),
    Field(Box<Expr>, Ident),
    Index(Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    List(Vec<Expr>),
    /// Keys may be dotted (`Billing.handle.assess`) inside `given`.
    Record(Vec<(QualName, Expr)>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
}

impl Expr {
    /// `a.b.c` as a list of names, if the expression is only variables and field accesses.
    pub fn as_path(&self) -> Option<Vec<&str>> {
        match &self.kind {
            ExprKind::Var(n) => Some(vec![n.as_str()]),
            ExprKind::Field(base, f) => {
                let mut p = base.as_path()?;
                p.push(f.name.as_str());
                Some(p)
            }
            _ => None,
        }
    }
}
