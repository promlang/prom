//! The declarations of a module as run time reads them (PROM-156 step 4,
//! spec/typed.md §6.78, §6.97): what is read of the module's tree besides
//! the code of its flows. The flows by name with their inputs, the
//! record types and choices with their fields and options, the modules
//! `use` links, the documents `knowledge` names and the tests, with the
//! values written in them.
//!
//! Each module's declarations are in the order the file declares them,
//! one for each declaration of its tree: a declaration is known by its
//! module and its place (`decl`), as the checker's types
//! ([`crate::types::Type::Record`]) and the typed IR ([`crate::runtime::tir::Tir`])
//! know it. Read from the prom parser's tree ([`crate::decls_read`]) when
//! a project is read, and kept in its cache; or read from bytes
//! ([`codec`], spec/tir-codec.md §5) where a project runs a program
//! lowered already, without a tree (an executable made by `prom build`, the
//! selfhost programs linked into prom, spec/typed.md §6.79); nothing that
//! runs a flow, picks one or runs a test reads the tree.

pub mod codec;

/// The declarations of one module, in the order the file declares them.
#[derive(Debug, Default)]
pub struct ModuleDecls {
    pub decls: Vec<Decl>,
}

#[derive(Debug)]
pub enum Decl {
    Use(UseLink),
    Record(RecordShape),
    Choice(ChoiceShape),
    Knowledge(KnowledgeLink),
    Flow(FlowSig),
    Test(TestCase),
}

/// A type as written, its names as dotted parts: `text`, `billing.reply`,
/// `yes/no`, `list of X`, `one of a, b`, `table of X`.
#[derive(Clone, Debug, PartialEq)]
pub enum TypeName {
    Named(Vec<String>),
    YesNo,
    List(Box<TypeName>),
    /// The answers, a quoted label kept verbatim.
    OneOf(Vec<String>),
    /// `table of X`, `table of X by integer`.
    Table(Box<TypeName>, crate::types::Keys),
    /// `outcome of X` (spec/system.md §6.2).
    Outcome(Box<TypeName>),
}

/// `use /support/billing as b`: the module's path and the name it is
/// known by in this file.
#[derive(Debug)]
pub struct UseLink {
    pub path: String,
    pub local: String,
}

/// A field of a record type or of an option of a choice.
#[derive(Debug)]
pub struct FieldShape {
    pub name: String,
    pub ty: TypeName,
    pub optional: bool,
    pub desc: Option<String>,
}

/// `ticket has:` and its fields.
#[derive(Debug)]
pub struct RecordShape {
    pub name: String,
    pub fields: Vec<FieldShape>,
}

/// An option of a choice: its label, its description, and its fields when
/// it carries some.
#[derive(Debug)]
pub struct OptionShape {
    pub name: String,
    pub desc: Option<String>,
    pub fields: Option<Vec<FieldShape>>,
}

/// `category is one of:` and its options.
#[derive(Debug)]
pub struct ChoiceShape {
    pub name: String,
    pub options: Vec<OptionShape>,
}

impl ChoiceShape {
    /// Whether an option carries fields, which makes every value of the
    /// choice a record with a `kind` (a variant record).
    pub fn has_fields(&self) -> bool {
        self.options.iter().any(|o| o.fields.is_some())
    }
}

/// `knowledge policy from "docs/policy.md"`.
#[derive(Debug)]
pub struct KnowledgeLink {
    pub name: String,
    pub path: String,
}

/// An input of a flow: its name and its type (the type of its name when
/// none is written).
#[derive(Debug)]
pub struct InputSig {
    pub name: String,
    pub ty: TypeName,
}

/// A flow as run time knows it: its place among the module's
/// declarations, its name, its inputs, what it gives, and the names of
/// the questions it asks, in the order they are written.
#[derive(Debug)]
pub struct FlowSig {
    pub decl: usize,
    pub name: String,
    pub inputs: Vec<InputSig>,
    pub gives: Option<TypeName>,
    /// `gives text, optional`.
    pub gives_optional: bool,
    pub asks: Vec<String>,
}

/// `test "name" for handle:` and what it gives, pretends and expects.
#[derive(Debug)]
pub struct TestCase {
    pub name: String,
    pub flow: Option<String>,
    pub inputs: Vec<(String, Lit)>,
    pub pretends: Vec<PretendLine>,
    /// `expect steps:` or `expect stop:`.
    pub expect: Option<Expect>,
    /// `expect result: <value>`.
    pub expect_result: Option<Lit>,
}

/// `pretend account is office then software`.
#[derive(Debug)]
pub struct PretendLine {
    /// The question, as dotted parts.
    pub target: Vec<String>,
    pub values: Vec<Lit>,
}

#[derive(Debug)]
pub enum Expect {
    /// The questions, each as dotted parts.
    Steps(Vec<Vec<String>>),
    Stop(Lit),
}

/// A value written in a test, as written: tests hold plain values only.
#[derive(Debug)]
pub enum Lit {
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
    Missing,
    /// A bare name: an answer.
    Name(String),
    /// `-x`.
    Neg(Box<Lit>),
    List(Vec<Lit>),
    /// `{ a: 1 }` or `node.ask { a: 1 }`: the type written, as dotted
    /// parts, and the fields.
    Record {
        ty: Option<Vec<String>>,
        fields: Vec<(String, Lit)>,
    },
    /// `node.done`: a dotted name, an option of a choice with fields.
    Path(Vec<String>),
    /// Anything else, which a test cannot use.
    Other,
}

/// Dotted parts as written: `module.flow.question`.
pub fn dotted(parts: &[String]) -> String {
    parts.join(".")
}
