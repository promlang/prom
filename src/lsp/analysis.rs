//! What the language server knows about a loaded project: where a name is
//! defined, what type it has, the symbols of a file and what can be typed at
//! a position.
//!
//! This works on the syntax tree alone and never reports problems: `check`
//! stays the only source of diagnostics. When a name does not resolve, the
//! answer is simply "nothing here".

use super::pos::LineIndex;
use crate::ast::*;
use crate::project::{Project, name_key};
use crate::span::{FileId, Span};
use lsp_types::{
    CompletionItem, CompletionItemKind, DocumentSymbol, MarkupContent, MarkupKind, SymbolKind,
};
use std::collections::HashSet;
use std::path::PathBuf;

/// Where "go to definition" leads.
#[derive(Debug, PartialEq)]
pub enum Target {
    /// A place in a file of the project.
    Span(Span),
    /// A whole file that is not a module (a document such as `faq.md`).
    File(PathBuf),
}

/// The type of a value, as far as the syntax tree tells.
#[derive(Clone, Debug)]
pub enum Ty<'p> {
    Text,
    Number,
    Integer,
    YesNo,
    Missing,
    /// What a flow without `gives` returns.
    Nothing,
    List(Box<Ty<'p>>),
    Table(Box<Ty<'p>>),
    Optional(Box<Ty<'p>>),
    Record(usize, &'p RecordDecl),
    Choice(usize, &'p ChoiceDecl),
    /// `answer is one of a, b, c`
    OneOf(&'p [Ident]),
    Unknown,
}

impl<'p> Ty<'p> {
    pub fn show(&self) -> String {
        match self {
            Ty::Text => "text".into(),
            Ty::Number => "number".into(),
            Ty::Integer => "integer".into(),
            Ty::YesNo => "yes/no".into(),
            Ty::Missing => "missing".into(),
            Ty::Nothing => "nothing".into(),
            Ty::List(t) => format!("list of {}", t.show()),
            Ty::Table(t) => format!("table of {}", t.show()),
            Ty::Optional(t) => format!("{}, optional", t.show()),
            Ty::Record(_, r) => r.name.name.clone(),
            Ty::Choice(_, c) => c.name.name.clone(),
            Ty::OneOf(o) => format!("one of {}", names(o)),
            Ty::Unknown => "unknown".into(),
        }
    }

    /// Without `optional`.
    fn strip(&self) -> &Ty<'p> {
        match self {
            Ty::Optional(t) => t.strip(),
            t => t,
        }
    }

    /// The answers of a choice: name, and description if any.
    fn options(&self) -> Option<Vec<(&'p Ident, Option<&'p str>)>> {
        match self.strip() {
            Ty::Choice(_, c) => Some(
                c.options
                    .iter()
                    .map(|o| (&o.name, o.desc.as_deref()))
                    .collect(),
            ),
            Ty::OneOf(o) => Some(o.iter().map(|i| (i, None)).collect()),
            _ => None,
        }
    }

    fn element(&self) -> Ty<'p> {
        match self.strip() {
            Ty::List(t) => (**t).clone(),
            Ty::Text => Ty::Text,
            _ => Ty::Unknown,
        }
    }
}

fn names(ids: &[Ident]) -> String {
    ids.iter()
        .map(|i| label_text(&i.name))
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Clone, Copy)]
enum TypeDecl<'p> {
    Record(&'p RecordDecl),
    Choice(&'p ChoiceDecl),
}

/// Where a variable of a flow gets its value.
#[derive(Clone, Copy)]
enum Binding<'p> {
    Input(&'p Input),
    Ask(&'p AskStmt),
    Set(&'p Ident, &'p Expr),
    Each(&'p Ident, &'p Expr),
    Count(&'p Ident),
}

impl<'p> Binding<'p> {
    fn ident(self) -> &'p Ident {
        match self {
            Binding::Input(i) => &i.name,
            Binding::Ask(a) => &a.name,
            Binding::Set(n, _) | Binding::Each(n, _) | Binding::Count(n) => n,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum QualKind {
    Type,
    Flow,
    Document,
    Question,
}

/// Something with a meaning at a place in a file.
#[derive(Clone, Copy)]
enum OccKind<'p> {
    Flow(&'p FlowDecl),
    Record(&'p RecordDecl),
    Choice(&'p ChoiceDecl),
    Field(&'p RecordDecl, &'p Field),
    ChoiceOption(&'p ChoiceDecl, &'p ChoiceOption),
    Knowledge(&'p KnowledgeDecl),
    Input(&'p Input),
    Ask(&'p AskStmt),
    /// A variable, where it is read or set.
    Var(&'p str),
    /// `base.field`
    Member(&'p Expr, &'p Ident),
    /// Part `idx` of a dotted name.
    Qual(&'p QualName, usize, QualKind),
    Use(&'p UseDecl),
    /// `run x with name: value`: the `name`.
    RunArg(&'p Run, &'p Ident),
    TestFlow(&'p Ident),
    TestInput(&'p Ident),
    /// `when subject is value`: the `value`.
    WhenValue(&'p Expr, &'p Expr),
    Model(&'p Ident),
}

#[derive(Clone, Copy)]
struct Occ<'p> {
    span: Span,
    kind: OccKind<'p>,
    flow: Option<&'p FlowDecl>,
    test: Option<&'p TestDecl>,
}

/// The words that start a built-in phrase (spec §5.8), offered by completion
/// where a value starts, with the phrase they begin. Phrases that follow a
/// value (`as text`, `sorted`, `starts with`, ...) start with no word of
/// their own here.
const BUILTIN_PHRASE_WORDS: &[(&str, &str)] = &[
    ("count", "count of x"),
    ("sum", "sum of field in list"),
    ("length", "length of t"),
    ("characters", "characters of t, characters a to b of t"),
    ("items", "items a to b of list"),
    ("lines", "lines of t"),
    ("keys", "keys of t"),
    ("first", "first of list"),
    ("last", "last of list"),
    ("character", "character of n"),
    ("read", "read file path"),
];

/// Words offered by completion anywhere (spec §9), reserved words left out.
const KEYWORDS: &[&str] = &[
    "use",
    "flow",
    "ask",
    "set",
    "add",
    "if",
    "else",
    "when",
    "otherwise",
    "for each",
    "finish",
    "finish with",
    "stop with",
    "test",
    "pretend",
    "expect steps:",
    "expect stop:",
    "expect result:",
    "knowledge",
    "and",
    "or",
    "not",
    "is",
    "yes",
    "no",
    "missing",
    "together",
    "repeat while",
    "run",
    "hand over to",
    "about",
    "answer is",
    "one of",
    "using",
    "with",
    "gives",
    "has",
    "list of",
    "table of",
    "remove",
    "optional",
];

const BUILTIN_TYPES: &[&str] = &["text", "number", "integer", "yes/no"];

pub struct Index<'p> {
    p: &'p Project,
}

impl<'p> Index<'p> {
    pub fn new(p: &'p Project) -> Self {
        Index { p }
    }

    pub fn module_of(&self, file: FileId) -> Option<usize> {
        self.p.modules.iter().position(|m| m.file == file)
    }

    fn decls(&self, m: usize) -> &'p [Decl] {
        &self.p.modules[m].ast.decls
    }

    // ----- name lookup (spec §2.3) -----

    fn resolve_module(&self, m: usize, name: &str) -> Option<usize> {
        for d in self.decls(m) {
            if let Decl::Use(u) = d
                && u.local_name().name == name
            {
                let path = u.path();
                return self.p.modules.iter().position(|x| x.rel == path);
            }
        }
        let key = name_key(name);
        let mut hits = self
            .p
            .modules
            .iter()
            .enumerate()
            .filter(|(_, x)| x.short == key);
        match (hits.next(), hits.next()) {
            (Some((i, _)), None) => Some(i),
            _ => None,
        }
    }

    fn local_type(&self, m: usize, name: &str) -> Option<TypeDecl<'p>> {
        self.decls(m).iter().find_map(|d| match d {
            Decl::Record(r) if r.name.name == name => Some(TypeDecl::Record(r)),
            Decl::Choice(c) if c.name.name == name => Some(TypeDecl::Choice(c)),
            _ => None,
        })
    }

    fn find_type(&self, m: usize, parts: &[Ident]) -> Option<(usize, TypeDecl<'p>)> {
        match parts {
            [n] => {
                if let Some(t) = self.local_type(m, &n.name) {
                    return Some((m, t));
                }
                let mut hits = (0..self.p.modules.len())
                    .filter_map(|i| self.local_type(i, &n.name).map(|t| (i, t)));
                match (hits.next(), hits.next()) {
                    (Some(one), None) => Some(one),
                    _ => None,
                }
            }
            [module, n] => {
                let t = self.resolve_module(m, &module.name)?;
                self.local_type(t, &n.name).map(|d| (t, d))
            }
            _ => None,
        }
    }

    fn local_flow(&self, m: usize, name: &str) -> Option<&'p FlowDecl> {
        self.decls(m).iter().find_map(|d| match d {
            Decl::Flow(f) if f.name.name == name => Some(f),
            _ => None,
        })
    }

    fn flows(&self, m: usize) -> impl Iterator<Item = &'p FlowDecl> + use<'p> {
        self.decls(m).iter().filter_map(|d| match d {
            Decl::Flow(f) => Some(f),
            _ => None,
        })
    }

    fn find_flow(&self, m: usize, parts: &[Ident]) -> Option<(usize, &'p FlowDecl)> {
        match parts {
            [f] => self.local_flow(m, &f.name).map(|d| (m, d)),
            [module, f] => {
                let t = self.resolve_module(m, &module.name)?;
                self.local_flow(t, &f.name).map(|d| (t, d))
            }
            _ => None,
        }
    }

    fn find_document(&self, m: usize, parts: &[Ident]) -> Option<(String, PathBuf)> {
        let local = |m: usize, name: &str| {
            self.decls(m).iter().find_map(|d| match d {
                Decl::Knowledge(k) if k.name.name == name => {
                    Some((k.path.clone(), self.p.root.join(&k.path)))
                }
                _ => None,
            })
        };
        match parts {
            [n] => local(m, &n.name).or_else(|| {
                let key = name_key(&n.name);
                let mut hits = self.p.knowledge.iter().filter(|k| k.key == key);
                match (hits.next(), hits.next()) {
                    (Some(k), None) => Some((k.rel.clone(), self.p.root.join(&k.rel))),
                    _ => None,
                }
            }),
            [module, n] => local(self.resolve_module(m, &module.name)?, &n.name),
            _ => None,
        }
    }

    /// The flow a test is for: the one it names, or the only one in the file.
    fn test_flow(&self, m: usize, t: &TestDecl) -> Option<&'p FlowDecl> {
        match &t.flow {
            Some(f) => self.local_flow(m, &f.name),
            None => {
                let mut flows = self.flows(m);
                match (flows.next(), flows.next()) {
                    (Some(f), None) => Some(f),
                    _ => None,
                }
            }
        }
    }

    /// A question named in `pretend` or `expect steps`: `q`, `module.q`,
    /// `flow.q` or `module.flow.q`.
    fn find_question(
        &self,
        m: usize,
        test: Option<&TestDecl>,
        parts: &[Ident],
    ) -> Option<(usize, &'p FlowDecl, &'p AskStmt)> {
        let in_flow = |fm: usize, f: &'p FlowDecl, q: &str| {
            asks(&f.body)
                .into_iter()
                .find(|a| a.name.name == q)
                .map(|a| (fm, f, a))
        };
        let in_module = |fm: usize, q: &str| self.flows(fm).find_map(|f| in_flow(fm, f, q));
        match parts {
            [q] => match test.and_then(|t| self.test_flow(m, t)) {
                Some(f) => in_flow(m, f, &q.name),
                None => in_module(m, &q.name),
            },
            [a, q] => match self.local_flow(m, &a.name) {
                Some(f) => in_flow(m, f, &q.name),
                None => in_module(self.resolve_module(m, &a.name)?, &q.name),
            },
            [module, f, q] => {
                let t = self.resolve_module(m, &module.name)?;
                in_flow(t, self.local_flow(t, &f.name)?, &q.name)
            }
            _ => None,
        }
    }

    // ----- types -----

    fn type_of_ref(&self, m: usize, t: &'p TypeRef) -> Ty<'p> {
        match t {
            TypeRef::YesNo(_) => Ty::YesNo,
            TypeRef::List(i, _) => Ty::List(Box::new(self.type_of_ref(m, i))),
            TypeRef::Table(i, _) => Ty::Table(Box::new(self.type_of_ref(m, i))),
            TypeRef::OneOf(o, _) => Ty::OneOf(o),
            TypeRef::Named(q) => {
                if let [one] = q.parts.as_slice() {
                    match one.name.as_str() {
                        "text" => return Ty::Text,
                        "number" => return Ty::Number,
                        "integer" => return Ty::Integer,
                        _ => {}
                    }
                }
                match self.find_type(m, &q.parts) {
                    Some((tm, TypeDecl::Record(r))) => Ty::Record(tm, r),
                    Some((tm, TypeDecl::Choice(c))) => Ty::Choice(tm, c),
                    None => Ty::Unknown,
                }
            }
        }
    }

    fn input_type(&self, m: usize, i: &'p Input) -> Ty<'p> {
        match &i.ty {
            Some(t) => self.type_of_ref(m, t),
            None => match self.find_type(m, std::slice::from_ref(&i.name)) {
                Some((tm, TypeDecl::Record(r))) => Ty::Record(tm, r),
                Some((tm, TypeDecl::Choice(c))) => Ty::Choice(tm, c),
                None => Ty::Unknown,
            },
        }
    }

    fn flow_gives(&self, m: usize, f: &'p FlowDecl) -> Ty<'p> {
        match &f.gives {
            None => Ty::Nothing,
            Some(g) if f.gives_optional => Ty::Optional(Box::new(self.type_of_ref(m, g))),
            Some(g) => self.type_of_ref(m, g),
        }
    }

    fn binding(&self, flow: &'p FlowDecl, name: &str) -> Option<Binding<'p>> {
        if let Some(i) = flow.inputs.iter().find(|i| i.name.name == name) {
            return Some(Binding::Input(i));
        }
        let mut found = None;
        each_stmt(&flow.body, &mut |s| {
            if found.is_some() {
                return;
            }
            found = match s {
                Stmt::Ask(a) if a.name.name == name => Some(Binding::Ask(a)),
                Stmt::Set { name: n, value } if n.name == name => Some(Binding::Set(n, value)),
                Stmt::ForEach { var, iter, .. } if var.name == name => {
                    Some(Binding::Each(var, iter))
                }
                Stmt::ForRange { var, .. } if var.name == name => Some(Binding::Count(var)),
                _ => None,
            };
        });
        found
    }

    fn binding_type(&self, m: usize, flow: &'p FlowDecl, b: Binding<'p>, depth: u8) -> Ty<'p> {
        match b {
            Binding::Input(i) => self.input_type(m, i),
            Binding::Ask(a) => self.type_of_ref(m, &a.answer),
            Binding::Set(_, v) => self.infer(m, flow, v, depth + 1),
            Binding::Each(_, iter) => self.infer(m, flow, iter, depth + 1).element(),
            Binding::Count(_) => Ty::Integer,
        }
    }

    fn var_type(&self, m: usize, flow: &'p FlowDecl, name: &str, depth: u8) -> Ty<'p> {
        match self.binding(flow, name) {
            Some(b) => self.binding_type(m, flow, b, depth),
            None => Ty::Unknown,
        }
    }

    fn field(&self, t: &Ty<'p>, name: &str) -> Option<(Ty<'p>, &'p RecordDecl, &'p Field)> {
        let Ty::Record(rm, r) = t.strip() else {
            return None;
        };
        let f = r.fields.iter().find(|f| f.name.name == name)?;
        let ft = self.type_of_ref(*rm, &f.ty);
        let ft = if f.optional {
            Ty::Optional(Box::new(ft))
        } else {
            ft
        };
        Some((ft, r, f))
    }

    fn infer(&self, m: usize, flow: &'p FlowDecl, e: &'p Expr, depth: u8) -> Ty<'p> {
        if depth > 24 {
            return Ty::Unknown;
        }
        let go = |e: &'p Expr| self.infer(m, flow, e, depth + 1);
        match &e.kind {
            ExprKind::Int(_) => Ty::Integer,
            ExprKind::Float(_) => Ty::Number,
            ExprKind::Str(_) => Ty::Text,
            ExprKind::Bool(_) => Ty::YesNo,
            ExprKind::Missing => Ty::Missing,
            ExprKind::Var(n) => self.var_type(m, flow, n, depth + 1),
            ExprKind::Field(base, f) => self
                .field(&go(base), &f.name)
                .map_or(Ty::Unknown, |(t, _, _)| t),
            ExprKind::Index(a, _) => match go(a).strip() {
                Ty::Table(t) => Ty::Optional(t.clone()),
                other => other.element(),
            },
            ExprKind::NewTable(t) => Ty::Table(Box::new(self.type_of_ref(m, t))),
            ExprKind::Has(..) => Ty::YesNo,
            ExprKind::Call(f, args) => {
                let ExprKind::Var(name) = &f.kind else {
                    return Ty::Unknown;
                };
                let arg = |i: usize| args.get(i).map_or(Ty::Unknown, go);
                match name.as_str() {
                    "count" | "length" => Ty::Integer,
                    "sum" | "number_of" => Ty::Number,
                    "integer_of" => Ty::Optional(Box::new(Ty::Integer)),
                    "keys" => Ty::List(Box::new(Ty::Text)),
                    "characters" | "split" | "lines" => Ty::List(Box::new(Ty::Text)),
                    "starts_with" | "ends_with" | "contains" | "is_letter" | "is_numeric"
                    | "is_mark" => Ty::YesNo,
                    "join" | "trim" | "lower" | "upper" | "text_of" | "read_file" | "normalize"
                    | "decompose" | "character_of" => Ty::Text,
                    "part" | "sort" => arg(0),
                    "value_or" => arg(0).strip().clone(),
                    "div" | "rem" => Ty::Integer,
                    "item" | "first" | "last" => arg(0).element(),
                    _ => Ty::Unknown,
                }
            }
            ExprKind::Run(r) => self
                .find_flow(m, &r.target.parts)
                .map_or(Ty::Unknown, |(fm, fd)| self.flow_gives(fm, fd)),
            ExprKind::Unary(UnOp::Not, _) => Ty::YesNo,
            ExprKind::Unary(UnOp::Neg, x) => go(x),
            ExprKind::Binary(op, l, r) => match op {
                BinOp::Or
                | BinOp::And
                | BinOp::Eq
                | BinOp::Ne
                | BinOp::Lt
                | BinOp::Le
                | BinOp::Gt
                | BinOp::Ge => Ty::YesNo,
                BinOp::Div => Ty::Number,
                BinOp::Add | BinOp::Sub | BinOp::Mul => {
                    let lt = go(l);
                    match lt.strip() {
                        Ty::Text | Ty::List(_) if *op == BinOp::Add => lt,
                        Ty::Integer => match go(r).strip() {
                            Ty::Integer => Ty::Integer,
                            _ => Ty::Number,
                        },
                        Ty::Number => Ty::Number,
                        _ => Ty::Unknown,
                    }
                }
            },
            ExprKind::OneOf { .. } => Ty::YesNo,
            ExprKind::List(items) => Ty::List(Box::new(items.first().map_or(Ty::Unknown, go))),
            ExprKind::Record { ty: Some(q), .. } => match self.find_type(m, &q.parts) {
                Some((tm, TypeDecl::Record(r))) => Ty::Record(tm, r),
                // `node.ask { ... }`: a value of the choice `node`.
                _ if q.parts.len() > 1 => match self.find_type(m, &q.parts[..q.parts.len() - 1]) {
                    Some((tm, TypeDecl::Choice(c))) => Ty::Choice(tm, c),
                    _ => Ty::Unknown,
                },
                _ => Ty::Unknown,
            },
            ExprKind::Record { ty: None, .. } => Ty::Unknown,
            ExprKind::Update(base, _) => go(base),
        }
    }

    // ----- what is at a position -----

    fn occurrences(&self, m: usize) -> Vec<Occ<'p>> {
        let mut w = Walker {
            out: vec![],
            flow: None,
            test: None,
        };
        for d in self.decls(m) {
            w.decl(d);
        }
        w.out
    }

    fn occ_at(&self, m: usize, offset: usize) -> Option<Occ<'p>> {
        let offset = offset as u32;
        self.occurrences(m)
            .into_iter()
            .filter(|o| o.span.start <= offset && offset <= o.span.end)
            .min_by_key(|o| o.span.end - o.span.start)
    }

    /// The declaration of what is at `offset` in module `m`.
    pub fn definition(&self, m: usize, offset: usize) -> Option<Target> {
        let o = self.occ_at(m, offset)?;
        let at = |s: Span| Some(Target::Span(s));
        let module_start = |t: usize| at(Span::new(self.p.modules[t].file, 0, 0));
        match o.kind {
            OccKind::Flow(f) => at(f.name.span),
            OccKind::Record(r) => at(r.name.span),
            OccKind::Choice(c) => at(c.name.span),
            OccKind::Field(_, f) => at(f.name.span),
            OccKind::ChoiceOption(_, opt) => at(opt.name.span),
            OccKind::Knowledge(k) => Some(Target::File(self.p.root.join(&k.path))),
            OccKind::Input(i) => at(i.name.span),
            OccKind::Ask(a) => at(a.name.span),
            OccKind::Var(n) => at(self.binding(o.flow?, n)?.ident().span),
            OccKind::Member(base, f) => {
                let t = self.infer(m, o.flow?, base, 0);
                at(self.field(&t, &f.name)?.2.name.span)
            }
            OccKind::Qual(q, idx, kind) => {
                let last = idx + 1 == q.parts.len();
                match kind {
                    _ if !last && idx == 0 && kind != QualKind::Question => {
                        module_start(self.resolve_module(m, &q.parts[0].name)?)
                    }
                    QualKind::Type => match self.find_type(m, &q.parts)?.1 {
                        TypeDecl::Record(r) => at(r.name.span),
                        TypeDecl::Choice(c) => at(c.name.span),
                    },
                    QualKind::Flow => at(self.find_flow(m, &q.parts)?.1.name.span),
                    QualKind::Document => Some(Target::File(self.find_document(m, &q.parts)?.1)),
                    QualKind::Question if last => {
                        at(self.find_question(m, o.test, &q.parts)?.2.name.span)
                    }
                    QualKind::Question => {
                        // A flow or module name in front of the question.
                        let first = &q.parts[..=idx];
                        if let Some((_, f)) = self.find_flow(m, first) {
                            return at(f.name.span);
                        }
                        module_start(self.resolve_module(m, &q.parts[0].name)?)
                    }
                }
            }
            OccKind::Use(u) => {
                let path = u.path();
                module_start(self.p.modules.iter().position(|x| x.rel == path)?)
            }
            OccKind::RunArg(r, n) => {
                let (_, f) = self.find_flow(m, &r.target.parts)?;
                at(f.inputs.iter().find(|i| i.name.name == n.name)?.name.span)
            }
            OccKind::TestFlow(n) => at(self.local_flow(m, &n.name)?.name.span),
            OccKind::TestInput(n) => {
                let f = self.test_flow(m, o.test?)?;
                at(f.inputs.iter().find(|i| i.name.name == n.name)?.name.span)
            }
            OccKind::WhenValue(subject, value) => {
                let (ExprKind::Var(name) | ExprKind::Str(name)) = &value.kind else {
                    return None;
                };
                let flow = o.flow?;
                match self.infer(m, flow, subject, 0).options() {
                    Some(opts) => at(opts.into_iter().find(|(i, _)| i.name == *name)?.0.span),
                    None => at(self.binding(flow, name)?.ident().span),
                }
            }
            OccKind::Model(_) => None,
        }
    }

    /// Hover text for what is at `offset`, and the span it covers.
    pub fn hover(&self, m: usize, offset: usize) -> Option<(String, Span)> {
        let o = self.occ_at(m, offset)?;
        let text = self.hover_text(m, o)?;
        Some((text, o.span))
    }

    fn hover_text(&self, m: usize, o: Occ<'p>) -> Option<String> {
        Some(match o.kind {
            OccKind::Flow(f) => self.flow_hover(m, f),
            OccKind::Record(r) => self.record_hover(m, r),
            OccKind::Choice(c) => choice_hover(c),
            OccKind::Field(r, f) => {
                let t = self.field(&Ty::Record(m, r), &f.name.name)?.0;
                field_hover(r, f, &t)
            }
            OccKind::ChoiceOption(c, opt) => {
                option_hover(&opt.name.name, &c.name.name, opt.desc.as_deref())
            }
            OccKind::Knowledge(k) => format!("document `{}`: `{}`", k.name.name, k.path),
            OccKind::Input(i) => {
                let t = self.input_type(m, i);
                format!(
                    "{}\n\ninput of flow `{}`",
                    code(&format!("{}: {}", i.name.name, t.show())),
                    o.flow.map_or("", |f| f.name.name.as_str())
                ) + &self.shape(&t)
            }
            OccKind::Ask(a) => self.ask_hover(m, a),
            OccKind::Var(n) => {
                let flow = o.flow?;
                let b = self.binding(flow, n)?;
                if let Binding::Ask(a) = b {
                    return Some(self.ask_hover(m, a));
                }
                let t = self.binding_type(m, flow, b, 0);
                let what = match b {
                    Binding::Input(_) => "input",
                    Binding::Each(..) | Binding::Count(_) => "loop variable",
                    _ => "variable",
                };
                format!("{}\n\n{what}", code(&format!("{n}: {}", t.show()))) + &self.shape(&t)
            }
            OccKind::Member(base, f) => {
                let t = self.infer(m, o.flow?, base, 0);
                let (ft, r, fd) = self.field(&t, &f.name)?;
                field_hover(r, fd, &ft)
            }
            OccKind::Qual(q, idx, kind) => {
                let last = idx + 1 == q.parts.len();
                if !last && (idx == 0 && kind != QualKind::Question) {
                    let t = self.resolve_module(m, &q.parts[0].name)?;
                    return Some(format!("module `{}`", self.p.modules[t].rel));
                }
                match kind {
                    QualKind::Type => {
                        if let [one] = q.parts.as_slice()
                            && BUILTIN_TYPES.contains(&one.name.as_str())
                        {
                            return Some(format!("built-in type `{}`", one.name));
                        }
                        match self.find_type(m, &q.parts)? {
                            (tm, TypeDecl::Record(r)) => self.record_hover(tm, r),
                            (_, TypeDecl::Choice(c)) => choice_hover(c),
                        }
                    }
                    QualKind::Flow => {
                        let (fm, f) = self.find_flow(m, &q.parts)?;
                        self.flow_hover(fm, f)
                    }
                    QualKind::Document => {
                        let (rel, _) = self.find_document(m, &q.parts)?;
                        format!("document `{}`: `{rel}`", q.text())
                    }
                    QualKind::Question if last => {
                        let (fm, _, a) = self.find_question(m, o.test, &q.parts)?;
                        self.ask_hover(fm, a)
                    }
                    QualKind::Question => {
                        let first = &q.parts[..=idx];
                        if let Some((fm, f)) = self.find_flow(m, first) {
                            return Some(self.flow_hover(fm, f));
                        }
                        let t = self.resolve_module(m, &q.parts[0].name)?;
                        format!("module `{}`", self.p.modules[t].rel)
                    }
                }
            }
            OccKind::Use(u) => format!("module `{}`", u.path()),
            OccKind::RunArg(r, n) => {
                let (fm, f) = self.find_flow(m, &r.target.parts)?;
                let i = f.inputs.iter().find(|i| i.name.name == n.name)?;
                format!(
                    "{}\n\ninput of flow `{}`",
                    code(&format!("{}: {}", n.name, self.input_type(fm, i).show())),
                    r.target.text()
                )
            }
            OccKind::TestFlow(n) => self.flow_hover(m, self.local_flow(m, &n.name)?),
            OccKind::TestInput(n) => {
                let f = self.test_flow(m, o.test?)?;
                let i = f.inputs.iter().find(|i| i.name.name == n.name)?;
                let t = self.input_type(m, i);
                format!(
                    "{}\n\ninput of flow `{}`",
                    code(&format!("{}: {}", n.name, t.show())),
                    f.name.name
                ) + &self.shape(&t)
            }
            OccKind::WhenValue(subject, value) => {
                let (ExprKind::Var(name) | ExprKind::Str(name)) = &value.kind else {
                    return None;
                };
                let flow = o.flow?;
                let t = self.infer(m, flow, subject, 0);
                match t.options() {
                    Some(opts) => {
                        let (_, desc) = opts.into_iter().find(|(i, _)| i.name == *name)?;
                        let of = subject.as_path().map(|p| p.join(".")).unwrap_or_default();
                        option_hover(&label_text(name), &of, desc)
                    }
                    None => {
                        return self.hover_text(
                            m,
                            Occ {
                                kind: OccKind::Var(name),
                                ..o
                            },
                        );
                    }
                }
            }
            OccKind::Model(n) => match self.p.config.models.get(&n.name) {
                Some(md) => format!(
                    "model `{}`: `{}` (provider `{}`)",
                    n.name, md.model, md.provider
                ),
                None => format!("model `{}`", n.name),
            },
        })
    }

    /// The fields of a record or the answers of a choice, below a hover.
    fn shape(&self, t: &Ty<'p>) -> String {
        match t.strip() {
            Ty::Record(rm, r) => format!("\n\n{}", self.record_hover(*rm, r)),
            Ty::List(inner) => self.shape(inner),
            Ty::Choice(_, c) => format!("\n\n{}", choice_hover(c)),
            _ => String::new(),
        }
    }

    fn record_hover(&self, m: usize, r: &'p RecordDecl) -> String {
        let mut s = format!("{} has:\n", r.name.name);
        for f in &r.fields {
            s.push_str(&format!("    {}: {}", f.name.name, type_text(&f.ty)));
            if f.optional {
                s.push_str(", optional");
            }
            if let Some(d) = &f.desc {
                s.push_str(&format!("  {}", quote(d)));
            }
            s.push('\n');
        }
        code(s.trim_end()) + &format!("\n\ndeclared in `{}`", self.p.modules[m].rel)
    }

    fn flow_hover(&self, m: usize, f: &'p FlowDecl) -> String {
        let mut s = code(&flow_signature(f));
        let inputs: Vec<String> = f
            .inputs
            .iter()
            .map(|i| format!("`{}`: {}", i.name.name, self.input_type(m, i).show()))
            .collect();
        if !inputs.is_empty() {
            s.push_str(&format!("\n\ninputs: {}", inputs.join(", ")));
        }
        s.push_str(&format!("\n\ngives: {}", self.flow_gives(m, f).show()));
        let qs: Vec<String> = asks(&f.body)
            .iter()
            .map(|a| format!("`{}`", a.name.name))
            .collect();
        if !qs.is_empty() {
            s.push_str(&format!("\n\nasks: {}", qs.join(", ")));
        }
        s + &format!("\n\nin `{}`", self.p.modules[m].rel)
    }

    fn ask_hover(&self, m: usize, a: &'p AskStmt) -> String {
        let t = self.type_of_ref(m, &a.answer);
        let mut s = code(&format!(
            "ask {}, answer is {}",
            a.name.name,
            type_text(&a.answer)
        ));
        s.push_str(&format!(
            "\n\nquestion `{}`: the answer is {}",
            a.name.name,
            t.show()
        ));
        if let Some(u) = &a.using {
            s.push_str(&format!(", using `{}`", u.name));
        }
        if !a.with.is_empty() {
            let docs: Vec<String> = a.with.iter().map(|q| format!("`{}`", q.text())).collect();
            s.push_str(&format!(", with {}", docs.join(" and ")));
        }
        s + &self.shape(&t)
    }

    // ----- symbols -----

    pub fn symbols(&self, m: usize, ix: &LineIndex) -> Vec<DocumentSymbol> {
        let decls = self.decls(m);
        let text_len = self.p.sources.get(self.p.modules[m].file).text().len();
        let starts: Vec<usize> = decls.iter().map(|d| decl_start(d) as usize).collect();
        let mut out = vec![];
        for (i, d) in decls.iter().enumerate() {
            let start = ix.line_start(starts[i]);
            let end = starts.get(i + 1).map_or(text_len, |&n| ix.line_start(n));
            let range = ix.range(start, end);
            let sym = |name: &str, detail: Option<String>, kind, sel: Span, children| {
                #[allow(deprecated)]
                DocumentSymbol {
                    name: name.to_string(),
                    detail,
                    kind,
                    tags: None,
                    deprecated: None,
                    range,
                    selection_range: ix.range(sel.start as usize, sel.end as usize),
                    children,
                }
            };
            let child =
                |name: &str, detail: Option<String>, kind, full: (usize, usize), sel: Span| {
                    let full = ix.range(full.0.max(start), full.1.max(sel.end as usize).min(end));
                    #[allow(deprecated)]
                    DocumentSymbol {
                        name: name.to_string(),
                        detail,
                        kind,
                        tags: None,
                        deprecated: None,
                        range: full,
                        selection_range: ix.range(sel.start as usize, sel.end as usize),
                        children: None,
                    }
                };
            match d {
                Decl::Use(u) => out.push(sym(
                    &u.path(),
                    Some("use".into()),
                    SymbolKind::MODULE,
                    u.span,
                    None,
                )),
                Decl::Record(r) => {
                    let fields = r
                        .fields
                        .iter()
                        .map(|f| {
                            let s = f.name.span;
                            child(
                                &f.name.name,
                                Some(type_text(&f.ty)),
                                SymbolKind::FIELD,
                                (ix.line_start(s.start as usize), s.end as usize),
                                s,
                            )
                        })
                        .collect();
                    out.push(sym(
                        &r.name.name,
                        Some("has".into()),
                        SymbolKind::STRUCT,
                        r.name.span,
                        Some(fields),
                    ));
                }
                Decl::Choice(c) => {
                    let opts = c
                        .options
                        .iter()
                        .map(|o| {
                            let s = o.name.span;
                            child(
                                &o.name.name,
                                None,
                                SymbolKind::ENUM_MEMBER,
                                (ix.line_start(s.start as usize), s.end as usize),
                                s,
                            )
                        })
                        .collect();
                    out.push(sym(
                        &c.name.name,
                        Some("is one of".into()),
                        SymbolKind::ENUM,
                        c.name.span,
                        Some(opts),
                    ));
                }
                Decl::Knowledge(k) => out.push(sym(
                    &k.name.name,
                    Some(k.path.clone()),
                    SymbolKind::FILE,
                    k.name.span,
                    None,
                )),
                Decl::Flow(f) => {
                    let qs = asks(&f.body)
                        .into_iter()
                        .map(|a| {
                            let s = a.name.span;
                            let full_end = (a.prompt_span.end as usize).max(s.end as usize);
                            child(
                                &a.name.name,
                                Some(format!("answer is {}", type_text(&a.answer))),
                                SymbolKind::EVENT,
                                (ix.line_start(s.start as usize), full_end),
                                s,
                            )
                        })
                        .collect();
                    out.push(sym(
                        &f.name.name,
                        Some(flow_signature(f)),
                        SymbolKind::FUNCTION,
                        f.name.span,
                        Some(qs),
                    ));
                }
                Decl::Test(t) => out.push(sym(
                    &t.name,
                    Some(match &t.flow {
                        Some(f) => format!("test for {}", f.name),
                        None => "test".into(),
                    }),
                    SymbolKind::METHOD,
                    t.span,
                    None,
                )),
            }
        }
        out
    }

    // ----- completion -----

    /// The flow whose body holds `offset`, if any.
    fn flow_at(&self, m: usize, offset: usize) -> Option<&'p FlowDecl> {
        let decls = self.decls(m);
        let offset = offset as u32;
        decls.iter().enumerate().find_map(|(i, d)| match d {
            Decl::Flow(f)
                if decl_start(d) <= offset
                    && decls.get(i + 1).is_none_or(|n| offset < decl_start(n)) =>
            {
                Some(f)
            }
            _ => None,
        })
    }

    fn test_at(&self, m: usize, offset: usize) -> Option<&'p TestDecl> {
        let decls = self.decls(m);
        let offset = offset as u32;
        decls.iter().enumerate().find_map(|(i, d)| match d {
            Decl::Test(t)
                if decl_start(d) <= offset
                    && decls.get(i + 1).is_none_or(|n| offset < decl_start(n)) =>
            {
                Some(t)
            }
            _ => None,
        })
    }

    /// The type of `a.b.c` written in a flow.
    fn path_type(&self, m: usize, flow: &'p FlowDecl, path: &str) -> Ty<'p> {
        let mut parts = path.split('.');
        let Some(first) = parts.next() else {
            return Ty::Unknown;
        };
        let mut t = self.var_type(m, flow, first.trim(), 0);
        for p in parts {
            t = match self.field(&t, p.trim()) {
                Some((ft, _, _)) => ft,
                None => return Ty::Unknown,
            };
        }
        t
    }

    /// What can be written at `offset`, given the text of its line before it.
    pub fn completion(&self, m: usize, offset: usize, before: &str) -> Vec<CompletionItem> {
        let word_len: usize = before
            .chars()
            .rev()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .map(char::len_utf8)
            .sum();
        let before = &before[..before.len() - word_len];
        let flow = self.flow_at(m, offset);
        let trimmed = before.trim_start();
        let mut out = Items::default();

        // `x.` : fields of a record, or flows of a module.
        if let Some(base) = before.strip_suffix('.') {
            let path: String = base
                .chars()
                .rev()
                .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.')
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            if path.is_empty() {
                return vec![];
            }
            if let Some(flow) = flow
                && let Ty::Record(rm, r) = self.path_type(m, flow, &path).strip()
            {
                for f in &r.fields {
                    let t = self.type_of_ref(*rm, &f.ty).show();
                    out.add(&f.name.name, CompletionItemKind::FIELD, Some(t));
                }
                return out.0;
            }
            if !path.contains('.')
                && let Some(t) = self.resolve_module(m, &path)
            {
                for f in self.flows(t) {
                    out.add(
                        &f.name.name,
                        CompletionItemKind::FUNCTION,
                        Some(flow_signature(f)),
                    );
                }
                for d in self.decls(t) {
                    match d {
                        Decl::Record(r) => out.add(&r.name.name, CompletionItemKind::STRUCT, None),
                        Decl::Choice(c) => out.add(&c.name.name, CompletionItemKind::ENUM, None),
                        _ => {}
                    }
                }
            }
            return out.0;
        }

        // `when x is ` : the answers of `x`.
        if let Some(rest) = trimmed.strip_prefix("when ")
            && let Some((subject, values)) = rest.split_once(" is ")
            && (values.trim().is_empty() || values.ends_with(" or "))
        {
            if let Some(flow) = flow
                && let Some(opts) = self.path_type(m, flow, subject.trim()).options()
            {
                for (o, desc) in opts {
                    out.add(
                        &label_text(&o.name),
                        CompletionItemKind::ENUM_MEMBER,
                        desc.map(String::from),
                    );
                }
            }
            return out.0;
        }

        // `pretend q is ` : the answers of question `q`.
        if let Some(rest) = trimmed.strip_prefix("pretend ")
            && let Some((q, values)) = rest.split_once(" is ")
            && (values.trim().is_empty() || values.ends_with(" then "))
        {
            let parts: Vec<Ident> = q
                .trim()
                .split('.')
                .map(|n| Ident {
                    name: n.to_string(),
                    span: Span::new(FileId(0), 0, 0),
                })
                .collect();
            let test = self.test_at(m, offset);
            if let Some((qm, _, a)) = self.find_question(m, test, &parts) {
                let t = self.type_of_ref(qm, &a.answer);
                if let Some(opts) = t.options() {
                    for (o, desc) in opts {
                        out.add(
                            &label_text(&o.name),
                            CompletionItemKind::ENUM_MEMBER,
                            desc.map(String::from),
                        );
                    }
                } else if let Ty::Record(_, r) = t.strip() {
                    out.add(&r.name.name, CompletionItemKind::STRUCT, None);
                }
            }
            return out.0;
        }

        // `run ` and `hand over to ` : flows.
        if before.ends_with("run ") || before.ends_with("hand over to ") {
            self.add_flows(m, &mut out);
            return out.0;
        }

        // Types.
        if before.ends_with("answer is ")
            || before.ends_with("gives ")
            || before.ends_with("list of ")
            || before.ends_with(" as ")
            || (flow.is_none() && before.ends_with(": "))
        {
            self.add_types(&mut out);
            return out.0;
        }

        // Documents and models on an `ask` line.
        if trimmed.starts_with("ask ") {
            if before.ends_with("using ") {
                for name in self.p.config.models.keys() {
                    out.add(name, CompletionItemKind::CONSTANT, Some("model".into()));
                }
                return out.0;
            }
            if before.ends_with("with ") || (before.contains(" with ") && before.ends_with(" and "))
            {
                for d in self.decls(m) {
                    if let Decl::Knowledge(k) = d {
                        out.add(&k.name.name, CompletionItemKind::FILE, Some(k.path.clone()));
                    }
                }
                for k in &self.p.knowledge {
                    out.add(&k.key, CompletionItemKind::FILE, Some(k.rel.clone()));
                }
                return out.0;
            }
        }

        // Anywhere else: names in scope, then keywords.
        if let Some(flow) = flow {
            for i in &flow.inputs {
                let t = self.input_type(m, i).show();
                out.add(&i.name.name, CompletionItemKind::VARIABLE, Some(t));
            }
            each_stmt(&flow.body, &mut |s| {
                let b = match s {
                    Stmt::Ask(a) => Some(Binding::Ask(a)),
                    Stmt::Set { name, value } => Some(Binding::Set(name, value)),
                    Stmt::ForEach { var, iter, .. } => Some(Binding::Each(var, iter)),
                    Stmt::ForRange { var, .. } => Some(Binding::Count(var)),
                    _ => None,
                };
                if let Some(b) = b {
                    let t = self.binding_type(m, flow, b, 0).show();
                    out.add(&b.ident().name, CompletionItemKind::VARIABLE, Some(t));
                }
            });
            for (word, phrase) in BUILTIN_PHRASE_WORDS {
                out.add(word, CompletionItemKind::FUNCTION, Some((*phrase).into()));
            }
            self.add_flows(m, &mut out);
        }
        self.add_types(&mut out);
        for k in KEYWORDS {
            out.add(k, CompletionItemKind::KEYWORD, None);
        }
        out.0
    }

    fn add_flows(&self, m: usize, out: &mut Items) {
        for f in self.flows(m) {
            out.add(
                &f.name.name,
                CompletionItemKind::FUNCTION,
                Some(flow_signature(f)),
            );
        }
        let mut seen = HashSet::new();
        for (i, x) in self.p.modules.iter().enumerate() {
            if i != m && seen.insert(x.short.clone()) && self.flows(i).next().is_some() {
                out.add(&x.short, CompletionItemKind::MODULE, Some(x.rel.clone()));
            }
        }
    }

    fn add_types(&self, out: &mut Items) {
        for t in BUILTIN_TYPES {
            out.add(
                t,
                CompletionItemKind::TYPE_PARAMETER,
                Some("built-in type".into()),
            );
        }
        for x in &self.p.modules {
            for d in &x.ast.decls {
                match d {
                    Decl::Record(r) => out.add(
                        &r.name.name,
                        CompletionItemKind::STRUCT,
                        Some(x.rel.clone()),
                    ),
                    Decl::Choice(c) => {
                        out.add(&c.name.name, CompletionItemKind::ENUM, Some(x.rel.clone()))
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Completion items without duplicate labels.
#[derive(Default)]
struct Items(Vec<CompletionItem>);

impl Items {
    fn add(&mut self, label: &str, kind: CompletionItemKind, detail: Option<String>) {
        if label.is_empty() || self.0.iter().any(|i| i.label == label) {
            return;
        }
        self.0.push(CompletionItem {
            label: label.to_string(),
            kind: Some(kind),
            detail,
            ..Default::default()
        });
    }
}

pub fn markdown(value: String) -> MarkupContent {
    MarkupContent {
        kind: MarkupKind::Markdown,
        value,
    }
}

fn code(s: &str) -> String {
    format!("```prom\n{s}\n```")
}

fn quote(s: &str) -> String {
    serde_json::Value::String(s.to_string()).to_string()
}

fn choice_hover(c: &ChoiceDecl) -> String {
    let mut s = format!("{} is one of:\n", c.name.name);
    for o in &c.options {
        s.push_str(&format!("    {}", label_text(&o.name.name)));
        if let Some(d) = &o.desc {
            s.push_str(&format!("  {}", quote(d)));
        }
        if let Some(fields) = &o.fields {
            s.push_str(" has:");
            for f in fields {
                s.push_str(&format!("\n        {}: {}", f.name.name, type_text(&f.ty)));
                if f.optional {
                    s.push_str(", optional");
                }
            }
        }
        s.push('\n');
    }
    code(s.trim_end())
}

fn option_hover(name: &str, of: &str, desc: Option<&str>) -> String {
    let mut s = format!("`{name}`: an answer of `{of}`");
    if let Some(d) = desc {
        s.push_str(&format!("\n\n{d}"));
    }
    s
}

fn field_hover(r: &RecordDecl, f: &Field, t: &Ty) -> String {
    let mut s = code(&format!("{}: {}", f.name.name, t.show()));
    s.push_str(&format!("\n\nfield of `{}`", r.name.name));
    if let Some(d) = &f.desc {
        s.push_str(&format!("\n\n{d}"));
    }
    s
}

/// A type as written in the source.
fn type_text(t: &TypeRef) -> String {
    match t {
        TypeRef::Named(q) => q.text(),
        TypeRef::YesNo(_) => "yes/no".into(),
        TypeRef::List(i, _) => format!("list of {}", type_text(i)),
        TypeRef::Table(i, _) => format!("table of {}", type_text(i)),
        TypeRef::OneOf(o, _) => format!("one of {}", names(o)),
    }
}

/// `flow handle ticket and order as text, gives reply`
pub fn flow_signature(f: &FlowDecl) -> String {
    let mut s = format!("flow {}", f.name.name);
    let inputs: Vec<String> = f
        .inputs
        .iter()
        .map(|i| match &i.ty {
            Some(t) => format!("{} as {}", i.name.name, type_text(t)),
            None => i.name.name.clone(),
        })
        .collect();
    if !inputs.is_empty() {
        s.push(' ');
        s.push_str(&inputs.join(" and "));
    }
    if let Some(g) = &f.gives {
        s.push_str(&format!(", gives {}", type_text(g)));
        if f.gives_optional {
            s.push_str(", optional");
        }
    }
    s
}

fn decl_start(d: &Decl) -> u32 {
    match d {
        Decl::Use(u) => u.span.start,
        Decl::Record(r) => r.name.span.start,
        Decl::Choice(c) => c.name.span.start,
        Decl::Knowledge(k) => k.name.span.start,
        Decl::Flow(f) => f.name.span.start,
        Decl::Test(t) => t.span.start,
    }
}

/// Every statement, nested ones included, in written order.
fn each_stmt<'p>(stmts: &'p [Stmt], f: &mut dyn FnMut(&'p Stmt)) {
    for s in stmts {
        f(s);
        match s {
            Stmt::If {
                then, otherwise, ..
            } => {
                each_stmt(then, f);
                if let Some(o) = otherwise {
                    each_stmt(o, f);
                }
            }
            Stmt::When(w) => {
                for a in &w.arms {
                    each_stmt(&a.body, f);
                }
                if let Some(o) = &w.otherwise {
                    each_stmt(o, f);
                }
            }
            Stmt::ForEach { body, .. }
            | Stmt::ForRange { body, .. }
            | Stmt::RepeatWhile { body, .. } => each_stmt(body, f),
            Stmt::Together { branches, .. } => each_stmt(branches, f),
            _ => {}
        }
    }
}

fn asks(stmts: &[Stmt]) -> Vec<&AskStmt> {
    let mut out = vec![];
    each_stmt(stmts, &mut |s| {
        if let Stmt::Ask(a) = s {
            out.push(a);
        }
    });
    out
}

/// Collects every [`Occ`] of a module.
struct Walker<'p> {
    out: Vec<Occ<'p>>,
    flow: Option<&'p FlowDecl>,
    test: Option<&'p TestDecl>,
}

impl<'p> Walker<'p> {
    fn push(&mut self, span: Span, kind: OccKind<'p>) {
        self.out.push(Occ {
            span,
            kind,
            flow: self.flow,
            test: self.test,
        });
    }

    fn qual(&mut self, q: &'p QualName, kind: QualKind) {
        for (i, p) in q.parts.iter().enumerate() {
            self.push(p.span, OccKind::Qual(q, i, kind));
        }
    }

    fn ty(&mut self, t: &'p TypeRef) {
        match t {
            TypeRef::Named(q) => self.qual(q, QualKind::Type),
            TypeRef::List(i, _) | TypeRef::Table(i, _) => self.ty(i),
            TypeRef::YesNo(_) | TypeRef::OneOf(..) => {}
        }
    }

    fn decl(&mut self, d: &'p Decl) {
        self.flow = None;
        self.test = None;
        match d {
            Decl::Use(u) => self.push(u.span, OccKind::Use(u)),
            Decl::Record(r) => {
                self.push(r.name.span, OccKind::Record(r));
                for f in &r.fields {
                    self.push(f.name.span, OccKind::Field(r, f));
                    self.ty(&f.ty);
                }
            }
            Decl::Choice(c) => {
                self.push(c.name.span, OccKind::Choice(c));
                for o in &c.options {
                    self.push(o.name.span, OccKind::ChoiceOption(c, o));
                }
            }
            Decl::Knowledge(k) => {
                self.push(k.name.span, OccKind::Knowledge(k));
                self.push(k.path_span, OccKind::Knowledge(k));
            }
            Decl::Flow(f) => {
                self.flow = Some(f);
                self.push(f.name.span, OccKind::Flow(f));
                for i in &f.inputs {
                    self.push(i.name.span, OccKind::Input(i));
                    if let Some(t) = &i.ty {
                        self.ty(t);
                    }
                }
                if let Some(g) = &f.gives {
                    self.ty(g);
                }
                self.stmts(&f.body);
            }
            Decl::Test(t) => {
                self.test = Some(t);
                if let Some(f) = &t.flow {
                    self.push(f.span, OccKind::TestFlow(f));
                }
                for (n, v) in &t.inputs {
                    self.push(n.span, OccKind::TestInput(n));
                    self.expr(v);
                }
                for p in &t.pretends {
                    self.qual(&p.target, QualKind::Question);
                    for v in &p.values {
                        self.expr(v);
                    }
                }
                match &t.expect {
                    Some(Expect::Steps(steps)) => {
                        for q in steps {
                            self.qual(q, QualKind::Question);
                        }
                    }
                    Some(Expect::Stop(e)) => self.expr(e),
                    None => {}
                }
                if let Some(e) = &t.expect_result {
                    self.expr(e);
                }
            }
        }
    }

    fn stmts(&mut self, stmts: &'p [Stmt]) {
        for s in stmts {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &'p Stmt) {
        match s {
            Stmt::Ask(a) => {
                self.push(a.name.span, OccKind::Ask(a));
                for e in a.about.iter().flatten() {
                    self.expr(e);
                }
                self.ty(&a.answer);
                if let Some(u) = &a.using {
                    self.push(u.span, OccKind::Model(u));
                }
                for q in &a.with {
                    self.qual(q, QualKind::Document);
                }
            }
            Stmt::Set { name, value } => {
                self.push(name.span, OccKind::Var(&name.name));
                self.expr(value);
            }
            Stmt::Add { value, list, .. } => {
                self.expr(value);
                self.push(list.span, OccKind::Var(&list.name));
            }
            Stmt::SetEntry {
                table, key, value, ..
            } => {
                self.push(table.span, OccKind::Var(&table.name));
                self.expr(key);
                self.expr(value);
            }
            Stmt::Remove { key, table, .. } => {
                self.expr(key);
                self.push(table.span, OccKind::Var(&table.name));
            }
            Stmt::If {
                cond,
                then,
                otherwise,
                ..
            } => {
                self.expr(cond);
                self.stmts(then);
                if let Some(o) = otherwise {
                    self.stmts(o);
                }
            }
            Stmt::When(w) => {
                self.expr(&w.subject);
                for arm in &w.arms {
                    for v in &arm.values {
                        match v.kind {
                            ExprKind::Var(_) | ExprKind::Str(_) => {
                                self.push(v.span, OccKind::WhenValue(&w.subject, v))
                            }
                            _ => self.expr(v),
                        }
                    }
                    self.stmts(&arm.body);
                }
                if let Some(o) = &w.otherwise {
                    self.stmts(o);
                }
            }
            Stmt::ForEach {
                var, iter, body, ..
            } => {
                self.push(var.span, OccKind::Var(&var.name));
                self.expr(iter);
                self.stmts(body);
            }
            Stmt::ForRange {
                var,
                from,
                to,
                body,
                ..
            } => {
                self.push(var.span, OccKind::Var(&var.name));
                self.expr(from);
                self.expr(to);
                self.stmts(body);
            }
            Stmt::RepeatWhile { cond, body, .. } => {
                self.expr(cond);
                self.stmts(body);
            }
            Stmt::Finish { value, .. } => {
                if let Some(v) = value {
                    self.expr(v);
                }
            }
            Stmt::Stop { message, .. } => self.expr(message),
            Stmt::HandOver { run, .. } => self.run(run),
            Stmt::Together { branches, .. } => self.stmts(branches),
            Stmt::Expr(e) => self.expr(e),
        }
    }

    fn run(&mut self, r: &'p Run) {
        self.qual(&r.target, QualKind::Flow);
        for (n, v) in &r.args {
            self.push(n.span, OccKind::RunArg(r, n));
            self.expr(v);
        }
    }

    fn expr(&mut self, e: &'p Expr) {
        match &e.kind {
            ExprKind::Var(n) => self.push(e.span, OccKind::Var(n)),
            ExprKind::Field(base, f) => {
                self.expr(base);
                self.push(f.span, OccKind::Member(base, f));
            }
            ExprKind::Index(a, b) | ExprKind::Has(a, b) | ExprKind::Binary(_, a, b) => {
                self.expr(a);
                self.expr(b);
            }
            ExprKind::NewTable(t) => self.ty(t),
            ExprKind::Call(f, args) => {
                if !matches!(f.kind, ExprKind::Var(_)) {
                    self.expr(f);
                }
                for a in args {
                    self.expr(a);
                }
            }
            ExprKind::Run(r) => self.run(r),
            ExprKind::Unary(_, x) => self.expr(x),
            ExprKind::OneOf { value, items, .. } => {
                self.expr(value);
                for i in items {
                    self.expr(i);
                }
            }
            ExprKind::List(items) => {
                for i in items {
                    self.expr(i);
                }
            }
            ExprKind::Record { ty, fields } => {
                if let Some(q) = ty {
                    self.qual(q, QualKind::Type);
                }
                for (_, v) in fields {
                    self.expr(v);
                }
            }
            ExprKind::Update(base, fields) => {
                self.expr(base);
                for (_, v) in fields {
                    self.expr(v);
                }
            }
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Bool(_)
            | ExprKind::Missing => {}
        }
    }
}
