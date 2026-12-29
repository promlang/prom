//! Syntax tree of a `.prom` file (spec 0.1).
//!
//! The tree only describes the *structure*. Prompt bodies are kept as opaque
//! text plus the span they came from; nothing here interprets them.

use crate::span::Span;

#[derive(Clone, Debug)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

/// A dotted name such as `billing.handle` or `billing.handle.assess`.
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

#[derive(Debug, Default)]
pub struct File {
    pub decls: Vec<Decl>,
}

#[derive(Debug)]
pub enum Decl {
    Use(UseDecl),
    Record(RecordDecl),
    Choice(ChoiceDecl),
    Knowledge(KnowledgeDecl),
    Flow(FlowDecl),
    Test(TestDecl),
}

/// `use /support/billing as b`
#[derive(Debug)]
pub struct UseDecl {
    pub segments: Vec<Ident>,
    pub alias: Option<Ident>,
    pub span: Span,
}

impl UseDecl {
    /// `/support/billing`
    pub fn path(&self) -> String {
        self.segments
            .iter()
            .map(|s| format!("/{}", s.name))
            .collect()
    }

    /// The name the module is known by in this file.
    pub fn local_name(&self) -> &Ident {
        self.alias
            .as_ref()
            .unwrap_or_else(|| self.segments.last().unwrap())
    }
}

/// `ticket has:` + fields
#[derive(Debug)]
pub struct RecordDecl {
    pub name: Ident,
    pub fields: Vec<Field>,
    /// The last token of the node, its indented block included (spec/ast.md §2).
    pub end: Span,
}

#[derive(Debug)]
pub struct Field {
    pub name: Ident,
    pub ty: TypeRef,
    pub optional: bool,
    pub desc: Option<String>,
    /// The last token of the line: the type, the description or `optional`.
    pub end: Span,
}

/// `category is one of:` + options
#[derive(Debug)]
pub struct ChoiceDecl {
    pub name: Ident,
    pub options: Vec<ChoiceOption>,
    /// The last token of the node, its indented block included (spec/ast.md §2).
    pub end: Span,
}

#[derive(Debug)]
pub struct ChoiceOption {
    /// The answer's label: a name, or the text of a quoted label
    /// (`"needs reply"`), kept verbatim.
    pub name: Ident,
    pub desc: Option<String>,
    /// `ask has:` + fields: an option that carries values (advanced).
    /// `None` for an option without fields.
    pub fields: Option<Vec<Field>>,
    /// The name, the description after it, or the last field.
    pub end: Span,
}

impl ChoiceDecl {
    /// Whether an option carries fields, which makes every value of the
    /// choice a record with a `kind` (a variant record).
    pub fn has_fields(&self) -> bool {
        self.options.iter().any(|o| o.fields.is_some())
    }
}

/// `knowledge policy from "docs/policy.md"`
#[derive(Debug)]
pub struct KnowledgeDecl {
    pub name: Ident,
    pub path: String,
    pub path_span: Span,
}

#[derive(Clone, Debug)]
pub enum TypeRef {
    /// `text`, `ticket`, `billing.assessment`
    Named(QualName),
    /// `yes/no`
    YesNo(Span),
    /// `list of X`
    List(Box<TypeRef>, Span),
    /// `one of a, b, c` (only after `answer is`). A quoted label
    /// (`"needs reply"`) is kept verbatim as the name.
    OneOf(Vec<Ident>, Span),
    /// `table of X`: a lookup table from text keys to values of type X;
    /// `table of X by integer`, from integers.
    Table(Box<TypeRef>, Keys, Span),
    /// `outcome of X` (spec/system.md §6.2): `done` with a value of type X,
    /// or `failed` with a `system problem`.
    Outcome(Box<TypeRef>, Span),
}

impl TypeRef {
    pub fn span(&self) -> Span {
        match self {
            TypeRef::Named(q) => q.span,
            TypeRef::YesNo(s)
            | TypeRef::List(_, s)
            | TypeRef::OneOf(_, s)
            | TypeRef::Table(_, _, s)
            | TypeRef::Outcome(_, s) => *s,
        }
    }
}

/// What a table is keyed by (spec/core.md §5.12): text (`table of X`) or
/// integers (`table of X by integer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Keys {
    Text,
    Integer,
}

/// `flow handle ticket and order, gives reply:`
#[derive(Debug)]
pub struct FlowDecl {
    pub name: Ident,
    pub inputs: Vec<Input>,
    pub gives: Option<TypeRef>,
    /// `gives text, optional`: a plain `finish` ends the flow with `missing`.
    pub gives_optional: bool,
    pub body: Vec<Stmt>,
    /// The body had syntax errors, so checks about its shape would mislead.
    pub has_syntax_errors: bool,
    /// The last token of the node, its indented block included (spec/ast.md §2).
    pub end: Span,
}

#[derive(Debug)]
pub struct Input {
    pub name: Ident,
    /// `None`: the type with the same name as the input.
    pub ty: Option<TypeRef>,
}

#[derive(Debug)]
pub enum Stmt {
    Ask(AskStmt),
    Set {
        name: Ident,
        value: Expr,
    },
    Add {
        value: Expr,
        list: Ident,
        span: Span,
    },
    /// `set prices["apple"] to 30000`: adds or replaces a key of a table
    /// (advanced). `span` is that of `set`.
    SetEntry {
        table: Ident,
        key: Expr,
        value: Expr,
        span: Span,
    },
    /// `remove "apple" from prices` (advanced).
    Remove {
        key: Expr,
        table: Ident,
        span: Span,
    },
    If {
        cond: Expr,
        then: Vec<Stmt>,
        otherwise: Option<Vec<Stmt>>,
        span: Span,
        /// The last token of the statement, its block included.
        end: Span,
    },
    When(WhenGroup),
    ForEach {
        var: Ident,
        iter: Expr,
        body: Vec<Stmt>,
        span: Span,
        /// The last token of the statement, its block included.
        end: Span,
    },
    /// `for each n from 1 to count(items):` counts from `from` to `to`, both
    /// included.
    ForRange {
        var: Ident,
        from: Expr,
        to: Expr,
        body: Vec<Stmt>,
        span: Span,
        /// The last token of the statement, its block included.
        end: Span,
    },
    /// `repeat while <condition>:` (advanced).
    RepeatWhile {
        cond: Expr,
        body: Vec<Stmt>,
        span: Span,
        /// The last token of the statement, its block included.
        end: Span,
    },
    Finish {
        value: Option<Expr>,
        span: Span,
    },
    Stop {
        message: Expr,
        span: Span,
    },
    HandOver {
        run: Run,
        span: Span,
    },
    /// `together:` runs each line below it at the same time and waits for all.
    Together {
        branches: Vec<Stmt>,
        span: Span,
        /// The last token of the statement, its block included.
        end: Span,
    },
    Expr(Expr),
}

impl Stmt {
    pub fn span(&self) -> Span {
        match self {
            Stmt::Ask(a) => a.name.span,
            Stmt::Set { name, .. } => name.span,
            Stmt::When(w) => w.span,
            Stmt::Add { span, .. }
            | Stmt::SetEntry { span, .. }
            | Stmt::Remove { span, .. }
            | Stmt::If { span, .. }
            | Stmt::ForEach { span, .. }
            | Stmt::ForRange { span, .. }
            | Stmt::RepeatWhile { span, .. }
            | Stmt::Finish { span, .. }
            | Stmt::Stop { span, .. }
            | Stmt::HandOver { span, .. }
            | Stmt::Together { span, .. } => *span,
            Stmt::Expr(e) => e.span,
        }
    }
}

/// `ask topic about ticket, answer is category, using fast, with faq:` + prompt
#[derive(Debug)]
pub struct AskStmt {
    pub name: Ident,
    /// `None`: the model sees every input of the flow.
    pub about: Option<Vec<Expr>>,
    pub answer: TypeRef,
    pub using: Option<Ident>,
    pub with: Vec<QualName>,
    pub prompt: String,
    pub prompt_span: Span,
    /// The end of the prompt block, or the `:` when there is none.
    pub end: Span,
}

/// Consecutive `when <subject> is <value>:` lines on the same subject, plus an
/// optional `otherwise:`.
#[derive(Debug)]
pub struct WhenGroup {
    pub subject: Expr,
    pub arms: Vec<WhenArm>,
    pub otherwise: Option<Vec<Stmt>>,
    pub span: Span,
    /// The last token of the node, its indented block included (spec/ast.md §2).
    pub end: Span,
}

#[derive(Debug)]
pub struct WhenArm {
    /// `when topic is billing or refund:` has two values.
    pub values: Vec<Expr>,
    pub body: Vec<Stmt>,
    /// The `when` keyword of this arm.
    pub start: Span,
    /// The last token of the node, its indented block included (spec/ast.md §2).
    pub end: Span,
}

/// `run billing.handle with ticket: t`
#[derive(Debug)]
pub struct Run {
    pub target: QualName,
    pub args: Vec<(Ident, Expr)>,
}

/// `test "name" for handle:`
#[derive(Debug)]
pub struct TestDecl {
    pub name: String,
    pub span: Span,
    pub flow: Option<Ident>,
    pub inputs: Vec<(Ident, Expr)>,
    pub pretends: Vec<Pretend>,
    /// `expect steps:` or `expect stop:`.
    pub expect: Option<Expect>,
    /// The `expect` keyword of the (last) `expect steps` or `expect stop` line.
    pub expect_start: Option<Span>,
    /// `expect result: <value>`.
    pub expect_result: Option<Expr>,
    /// The `expect` keyword of the (last) `expect result` line.
    pub result_start: Option<Span>,
    /// The last token of the node, its indented block included (spec/ast.md §2).
    pub end: Span,
}

/// `pretend account is office then software`
#[derive(Debug)]
pub struct Pretend {
    pub target: QualName,
    pub values: Vec<Expr>,
}

#[derive(Debug)]
pub enum Expect {
    Steps(Vec<QualName>),
    Stop(Expr),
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
    Missing,
    Var(String),
    Field(Box<Expr>, Ident),
    Index(Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    Run(Run),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// `x is one of "(", "["`, or `x is not one of brackets` (a list).
    OneOf {
        value: Box<Expr>,
        items: Vec<Expr>,
        negated: bool,
    },
    List(Vec<Expr>),
    /// `table of number`: a new, empty table (advanced); `table of number
    /// by integer`, keyed by integers.
    NewTable(TypeRef, Keys),
    /// `prices has "apple"`: whether a table has a key (advanced).
    Has(Box<Expr>, Box<Expr>),
    /// `w with ends: yes, depth: d + 1`: a copy of a record with some
    /// fields replaced (advanced).
    Update(Box<Expr>, Vec<(Ident, Expr)>),
    /// `{ a: 1 }` (type from context), `reply { a: 1 }` or a block under
    /// `reply:` (type given). The type may name an option of a choice with
    /// fields: `node.ask { name: "x" }`.
    Record {
        ty: Option<QualName>,
        fields: Vec<(Ident, Expr)>,
    },
}

/// The operators, shared with the typed IR, which outlives this tree
/// (PROM-156).
pub use crate::ops::{BinOp, UnOp};

impl Expr {
    /// `a.b.c` as a list of names, if the expression is only a variable and field accesses.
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

impl Expr {
    /// `a.b.c` as a dotted name, if the expression is only a name and
    /// field accesses.
    pub fn as_qual(&self) -> Option<QualName> {
        match &self.kind {
            ExprKind::Var(n) => Some(QualName {
                parts: vec![Ident {
                    name: n.clone(),
                    span: self.span,
                }],
                span: self.span,
            }),
            ExprKind::Field(base, f) => {
                let mut q = base.as_qual()?;
                q.parts.push(f.clone());
                q.span = self.span;
                Some(q)
            }
            _ => None,
        }
    }

    /// The names this expression reads, with where each is read.
    pub fn reads<'e>(&'e self, out: &mut Vec<(&'e str, Span)>) {
        match &self.kind {
            ExprKind::Var(n) => out.push((n, self.span)),
            ExprKind::Field(base, _) => base.reads(out),
            ExprKind::Index(a, b) | ExprKind::Has(a, b) | ExprKind::Binary(_, a, b) => {
                a.reads(out);
                b.reads(out);
            }
            ExprKind::Call(f, args) => {
                // A called function's name is not a value.
                if !matches!(f.kind, ExprKind::Var(_)) {
                    f.reads(out);
                }
                args.iter().for_each(|a| a.reads(out));
            }
            ExprKind::Run(r) => r.args.iter().for_each(|(_, a)| a.reads(out)),
            ExprKind::Unary(_, e) => e.reads(out),
            ExprKind::OneOf { value, items, .. } => {
                value.reads(out);
                // A bare name may be an answer of a choice; reading it as a
                // name is harmless here (only `together` uses this).
                items.iter().for_each(|i| i.reads(out));
            }
            ExprKind::List(items) => items.iter().for_each(|i| i.reads(out)),
            ExprKind::Record { fields, .. } => fields.iter().for_each(|(_, v)| v.reads(out)),
            ExprKind::Update(base, fields) => {
                base.reads(out);
                fields.iter().for_each(|(_, v)| v.reads(out));
            }
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Bool(_)
            | ExprKind::Missing
            | ExprKind::NewTable(..) => {}
        }
    }
}

/// An answer of a choice as prom source writes it: the bare name when it is
/// a valid name (`spam`), in quotes otherwise (`"needs reply"`). Used in
/// messages, so a quoted label is shown quoted.
pub fn label_text(label: &str) -> String {
    if crate::token::is_plain_name(label) {
        label.to_string()
    } else {
        crate::trace::quote(label)
    }
}
