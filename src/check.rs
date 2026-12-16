//! Semantic checks behind `prom check` (spec 0.1).
//!
//! Everything here is deterministic and never looks inside prompt text.
//! What it guarantees is about structure: every name resolves, every `when`
//! covers all answers, every path through a flow ends, and tests refer to
//! questions that exist.

use crate::ast::*;
use crate::diag::Diagnostic;
use crate::project::{Project, name_key};
use crate::span::Span;
use crate::types::{Type, TypeId, Types};
use std::collections::{HashMap, HashSet};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Ty {
    Text,
    Num,
    Int,
    Bool,
    Null,
    /// What a flow without `gives` returns.
    Nothing,
    List(Box<Ty>),
    /// `table of T`: text keys to values of type T.
    Table(Box<Ty>),
    Opt(Box<Ty>),
    Record(usize),
    Choice(usize),
    Unknown,
}

impl Ty {
    fn is_numeric(&self) -> bool {
        matches!(self, Ty::Int | Ty::Num | Ty::Unknown)
    }

    fn has_unknown(&self) -> bool {
        match self {
            Ty::Unknown => true,
            Ty::List(t) | Ty::Table(t) | Ty::Opt(t) => t.has_unknown(),
            _ => false,
        }
    }
}

fn assignable(expected: &Ty, actual: &Ty) -> bool {
    match (expected, actual) {
        (Ty::Unknown, _) | (_, Ty::Unknown) => true,
        (Ty::Num, Ty::Int) => true,
        (Ty::Opt(_), Ty::Null) => true,
        (Ty::Opt(e), Ty::Opt(a)) => assignable(e, a),
        (Ty::Opt(e), a) => assignable(e, a),
        (Ty::List(e), Ty::List(a)) => assignable(e, a),
        (Ty::Table(e), Ty::Table(a)) => assignable(e, a),
        (e, a) => e == a,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TypeSym {
    Record(usize),
    Choice(usize),
}

struct RecordInfo<'a> {
    module: usize,
    decl: &'a RecordDecl,
}

struct ChoiceInfo<'a> {
    /// `category`, or `one of a, b, c` for an inline choice.
    name: String,
    options: Vec<String>,
    /// The declaration and its module; `None` for an inline choice.
    decl: Option<(usize, &'a ChoiceDecl)>,
}

/// A type that holds fields: a record, or a choice whose options carry
/// fields (a variant record).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Holder {
    Record(usize),
    Choice(usize),
}

/// One field of a [`Holder`]: who holds it (`ticket`, `node.ask`), how a
/// path through it is written (`body`, `ask.body`), its name and type.
struct HeldField {
    owner: String,
    label: String,
    name: String,
    ty: Ty,
}

#[derive(Clone)]
struct StepInfo {
    name: String,
    ty: Ty,
    in_loop: bool,
    /// The name after `ask`.
    span: Span,
    /// Where in the flow's branches it is asked.
    branch: Branch,
}

/// Where a line sits among the branches of a flow: for each `if` or `when`
/// group around it, innermost last, the group and the branch it is in.
type Branch = Vec<(u32, u32)>;

/// Whether two places are in branches that never both run: different
/// branches of the same `if` or `when` group.
fn exclusive(a: &Branch, b: &Branch) -> bool {
    a.iter()
        .any(|(g, i)| b.iter().any(|(h, j)| g == h && i != j))
}

/// What `prom check` reports about each flow.
#[derive(Clone, Debug)]
pub struct FlowSummary {
    pub module: String,
    pub name: String,
    pub steps: Vec<String>,
    /// Uses AI, directly through `ask` or by running a flow that does.
    pub uses_ai: bool,
    pub tests: usize,
    /// Tests whose every question is pinned with `pretend`.
    pub offline_tests: usize,
}

pub struct CheckResult {
    pub diagnostics: Vec<Diagnostic>,
    pub flows: Vec<FlowSummary>,
    /// For each module, the modules it uses (`use`, `run`, `hand over to`).
    pub uses: Vec<HashSet<usize>>,
    /// For each flow (module, name), the flows it runs or hands over to,
    /// in the order they are written (`prom run --estimate`).
    pub calls: HashMap<(usize, String), Vec<(usize, String)>>,
}

pub fn check(project: &Project) -> CheckResult {
    check_and_type(project, false).0
}

/// The types of a project as the checker works them out, its diagnostics
/// left out (spec/typed.md §2.6). The runtime asks for them when it first
/// lowers a flow of the project (`crate::runtime::Runtime::checked_types`):
/// `prom check` never pays for them, and with `--selfhost`, where
/// `selfhost/checker.prom` does the checking, they come from the Rust
/// checker all the same.
pub fn types(project: &Project) -> Types {
    check_and_type(project, true).1
}

/// Checks `project`; with `record`, keeps its types too.
fn check_and_type(project: &Project, record: bool) -> (CheckResult, Types) {
    let n = project.modules.len();
    let mut c = Checker {
        p: project,
        diags: vec![],
        records: vec![],
        choices: vec![],
        local_types: vec![HashMap::new(); n],
        global_types: HashMap::new(),
        aliases: vec![HashMap::new(); n],
        flows: vec![HashMap::new(); n],
        local_knowledge: vec![HashMap::new(); n],
        steps: HashMap::new(),
        calls: HashMap::new(),
        types: Types::default(),
        record,
        record_ids: HashMap::new(),
        choice_ids: HashMap::new(),
        leaf_ids: [None; 7],
    };
    if record {
        // About one expression for every 8 bytes of source.
        let bytes: usize = project
            .modules
            .iter()
            .map(|m| project.sources.get(m.file).text.len())
            .sum();
        c.types.reserve(bytes / 8);
        // The types typed code needs whatever the program says
        // (spec/typed.md §2.7): scalars, `dyn`, and what built-ins give.
        for t in [
            Ty::Int,
            Ty::Num,
            Ty::Bool,
            Ty::Text,
            Ty::Null,
            Ty::Nothing,
            Ty::Unknown,
            Ty::List(Box::new(Ty::Unknown)),
            Ty::List(Box::new(Ty::Text)),
            Ty::Opt(Box::new(Ty::Int)),
            Ty::Opt(Box::new(Ty::Num)),
        ] {
            c.type_id(&t);
        }
    }
    c.collect();
    for m in 0..n {
        c.check_declarations(m);
    }
    for (m, module) in project.modules.iter().enumerate() {
        for d in &module.ast.decls {
            if let Decl::Flow(f) = d {
                let before = c.diags.len();
                c.check_flow(m, f);
                if record && c.diags[before..].iter().any(|d| d.code == "W0280") {
                    c.types.set_unsound(f);
                }
            }
        }
    }
    if record {
        // Only the types are wanted: tests and summaries type nothing a
        // flow runs.
        let none = CheckResult {
            diagnostics: vec![],
            flows: vec![],
            uses: vec![],
            calls: HashMap::new(),
        };
        return (none, c.types);
    }
    let mut test_counts: HashMap<(usize, String), (usize, usize)> = HashMap::new();
    for (m, module) in project.modules.iter().enumerate() {
        for d in &module.ast.decls {
            if let Decl::Test(t) = d
                && let Some((flow, offline)) = c.check_test(m, t)
            {
                let e = test_counts.entry((m, flow)).or_default();
                e.0 += 1;
                e.1 += offline as usize;
            }
        }
    }
    let flows = c.summaries(&test_counts);
    let mut uses: Vec<HashSet<usize>> = c
        .aliases
        .iter()
        .map(|a| a.values().copied().collect())
        .collect();
    for ((m, _), callees) in &c.calls {
        uses[*m].extend(callees.iter().map(|(t, _)| *t));
    }
    let result = CheckResult {
        diagnostics: c.diags,
        flows,
        uses,
        calls: c.calls,
    };
    (result, c.types)
}

impl CheckResult {
    /// The modules `prom check <file>` and `prom test <file>` report on when
    /// there is no `prom.toml`: the file and every module it uses, through
    /// `use`, `run` or `hand over to` (spec §2.1). `None`: the whole project.
    pub fn focus(&self, p: &Project) -> Option<HashSet<usize>> {
        if p.has_config {
            return None;
        }
        let entry = p.entry?;
        let mut seen = HashSet::from([entry]);
        let mut todo = vec![entry];
        while let Some(m) = todo.pop() {
            for &t in self.uses.get(m).into_iter().flatten() {
                if seen.insert(t) {
                    todo.push(t);
                }
            }
        }
        Some(seen)
    }
}

struct Checker<'a> {
    p: &'a Project,
    diags: Vec<Diagnostic>,
    records: Vec<RecordInfo<'a>>,
    choices: Vec<ChoiceInfo<'a>>,
    local_types: Vec<HashMap<String, TypeSym>>,
    global_types: HashMap<String, Vec<(usize, TypeSym)>>,
    aliases: Vec<HashMap<String, usize>>,
    flows: Vec<HashMap<String, &'a FlowDecl>>,
    local_knowledge: Vec<HashMap<String, &'a KnowledgeDecl>>,
    steps: HashMap<(usize, String), Vec<StepInfo>>,
    calls: HashMap<(usize, String), Vec<(usize, String)>>,
    /// What lowering is given: the type of every expression looked at, of
    /// every `ask` and of every variable (spec/typed.md §2.1).
    types: Types,
    /// Whether `types` is kept ([`types`]); not for `prom check`.
    record: bool,
    /// The [`TypeId`] of each record type (by its number in `records`).
    record_ids: HashMap<usize, TypeId>,
    /// The [`TypeId`] of each choice (by its number in `choices`).
    choice_ids: HashMap<usize, TypeId>,
    /// The [`TypeId`] of `text`, `number`, `integer`, `yes/no`, `missing`,
    /// `nothing` and `unknown`, once met.
    leaf_ids: [Option<TypeId>; 7],
}

// ---------------------------------------------------------------------------
// Per-flow context
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum VarKind {
    Input,
    Ask,
    Set,
    Loop,
}

#[derive(Clone)]
struct Var {
    ty: Ty,
    kind: VarKind,
}

struct FlowCtx {
    m: usize,
    gives: Option<Ty>,
    vars: HashMap<String, Var>,
    loops: Vec<HashMap<String, Var>>,
    /// Paths known to have a value here (`x is not missing` was checked).
    nonnull: Vec<String>,
    loop_depth: usize,
    steps: Vec<StepInfo>,
    calls: Vec<(usize, String)>,
    /// Where the walk is among the branches of the flow.
    branch: Branch,
    /// How many `if` and `when` groups the walk has entered.
    groups: u32,
    /// Where each name made by `ask` or `set` was made.
    made_at: HashMap<String, Vec<(Branch, Span)>>,
    /// Names made in some branches of a group but not all, so unknown after it.
    partial: HashSet<String>,
    /// Values known to hold one option of a choice with fields, here
    /// (`when n is ask:`): the path, the choice and the option.
    narrowed: Vec<(String, usize, String)>,
    /// Checking a value compared with another (`is`, `is one of`, a value
    /// in a test), where an answer may be written bare (`n is done`).
    comparing: bool,
}

impl FlowCtx {
    fn new(m: usize) -> Self {
        FlowCtx {
            m,
            gives: None,
            vars: HashMap::new(),
            loops: vec![],
            nonnull: vec![],
            loop_depth: 0,
            steps: vec![],
            calls: vec![],
            branch: vec![],
            groups: 0,
            made_at: HashMap::new(),
            partial: HashSet::new(),
            narrowed: vec![],
            comparing: false,
        }
    }

    /// Where `name` was made, when every place it was made is in a branch
    /// that never runs together with this one (PROM-29). `None` when it was
    /// never made by `ask` or `set`, or when one of those places can run
    /// before this one.
    fn made_elsewhere(&self, name: &str) -> Option<Span> {
        let defs = self.made_at.get(name)?;
        (!defs.is_empty() && defs.iter().all(|(b, _)| exclusive(b, &self.branch)))
            .then(|| defs[0].1)
    }

    fn made(&mut self, name: &Ident) {
        self.partial.remove(&name.name);
        self.made_at
            .entry(name.name.clone())
            .or_default()
            .push((self.branch.clone(), name.span));
    }

    /// Start a new `if` or `when` group.
    fn open_group(&mut self) -> u32 {
        self.groups += 1;
        self.groups
    }

    /// What is known here about values that may be missing and about
    /// options of choices with fields.
    fn facts(&self) -> Facts {
        Facts {
            nonnull: self.nonnull.clone(),
            narrowed: self.narrowed.clone(),
        }
    }

    fn restore(&mut self, f: Facts) {
        self.nonnull = f.nonnull;
        self.narrowed = f.narrowed;
    }

    fn lookup(&self, name: &str) -> Option<&Var> {
        self.loops
            .iter()
            .rev()
            .find_map(|s| s.get(name))
            .or_else(|| self.vars.get(name))
    }
}

/// What the walk knows at one point of a flow: the paths checked with `is
/// not missing` and the options values are known to hold (`FlowCtx`).
#[derive(Clone)]
struct Facts {
    nonnull: Vec<String>,
    narrowed: Vec<(String, usize, String)>,
}

impl Facts {
    /// What holds on both of two paths that meet again.
    fn meet(mut self, other: &Facts) -> Facts {
        self.nonnull.retain(|p| other.nonnull.contains(p));
        self.narrowed.retain(|n| other.narrowed.contains(n));
        self
    }
}

enum Resolved<T> {
    Found(T),
    Ambiguous(Vec<String>),
    Missing,
}

impl<'a> Checker<'a> {
    fn err(&mut self, code: &'static str, span: Span, msg: impl Into<String>) -> &mut Diagnostic {
        self.diags.push(Diagnostic::error(code, span, msg));
        self.diags.last_mut().unwrap()
    }

    fn warn(&mut self, code: &'static str, span: Span, msg: impl Into<String>) -> &mut Diagnostic {
        self.diags.push(Diagnostic::warning(code, span, msg));
        self.diags.last_mut().unwrap()
    }

    fn show(&self, t: &Ty) -> String {
        match t {
            Ty::Text => "text".into(),
            Ty::Num => "number".into(),
            Ty::Int => "integer".into(),
            Ty::Bool => "yes/no".into(),
            Ty::Null => "missing".into(),
            Ty::Nothing => "nothing".into(),
            Ty::List(i) => format!("list of {}", self.show(i)),
            Ty::Table(i) => format!("table of {}", self.show(i)),
            Ty::Opt(i) => format!("{} (optional)", self.show(i)),
            Ty::Record(i) => self.records[*i].decl.name.name.clone(),
            Ty::Choice(i) => self.choices[*i].name.clone(),
            Ty::Unknown => "unknown".into(),
        }
    }

    // ----- collection -----

    fn collect(&mut self) {
        let p = self.p;
        for (m, module) in p.modules.iter().enumerate() {
            for d in &module.ast.decls {
                match d {
                    Decl::Use(u) => {
                        let path = u.path();
                        match p.modules.iter().position(|x| x.rel == path) {
                            Some(target) => {
                                let local = u.local_name().name.clone();
                                if self.aliases[m].insert(local.clone(), target).is_some() {
                                    self.err(
                                        "E0204",
                                        u.span,
                                        format!("`{local}` is already used for another module"),
                                    );
                                }
                            }
                            None => {
                                self.err(
                                    "E0201",
                                    u.span,
                                    format!("no module {path} in this project"),
                                )
                                .notes
                                .push(format!("looked for {}{path}.prom", p.root.display()));
                            }
                        }
                    }
                    Decl::Record(r) => {
                        let idx = self.records.len();
                        self.records.push(RecordInfo { module: m, decl: r });
                        self.add_type(m, &r.name, TypeSym::Record(idx));
                    }
                    Decl::Choice(c) => {
                        let idx = self.choices.len();
                        let mut seen = HashSet::new();
                        for o in &c.options {
                            if !seen.insert(o.name.name.clone()) {
                                self.err(
                                    "E0212",
                                    o.name.span,
                                    format!(
                                        "option `{}` is listed twice",
                                        label_text(&o.name.name)
                                    ),
                                );
                            }
                        }
                        if c.options.is_empty() {
                            self.err(
                                "E0213",
                                c.name.span,
                                format!("`{}` has no options", c.name.name),
                            );
                        }
                        self.check_slugs(c.options.iter().map(|o| &o.name));
                        self.choices.push(ChoiceInfo {
                            name: c.name.name.clone(),
                            options: c.options.iter().map(|o| o.name.name.clone()).collect(),
                            decl: Some((m, c)),
                        });
                        self.add_type(m, &c.name, TypeSym::Choice(idx));
                    }
                    // A name declared twice in a file is reported, and the
                    // first declaration is the one used, in this file as in
                    // the others (and at runtime).
                    Decl::Knowledge(k) => {
                        if self.local_knowledge[m].contains_key(&k.name.name) {
                            self.err(
                                "E0210",
                                k.name.span,
                                format!(
                                    "knowledge `{}` is declared twice in this file",
                                    k.name.name
                                ),
                            );
                        } else {
                            self.local_knowledge[m].insert(k.name.name.clone(), k);
                        }
                    }
                    Decl::Flow(f) => {
                        if self.flows[m].contains_key(&f.name.name) {
                            self.err(
                                "E0210",
                                f.name.span,
                                format!("flow `{}` is declared twice in this file", f.name.name),
                            );
                        } else {
                            self.flows[m].insert(f.name.name.clone(), f);
                        }
                    }
                    Decl::Test(_) => {}
                }
            }
        }
    }

    fn add_type(&mut self, m: usize, name: &Ident, sym: TypeSym) {
        if builtin_type(&name.name).is_some() {
            self.err(
                "E0210",
                name.span,
                format!("`{}` is a built-in type", name.name),
            );
            return;
        }
        if self.local_types[m].contains_key(&name.name) {
            self.err(
                "E0210",
                name.span,
                format!("`{}` is declared twice in this file", name.name),
            );
            return;
        }
        self.local_types[m].insert(name.name.clone(), sym);
        self.global_types
            .entry(name.name.clone())
            .or_default()
            .push((m, sym));
    }

    /// Names that become the same ASCII key in JSON (spec §3.3).
    fn check_slugs<'b>(&mut self, names: impl Iterator<Item = &'b Ident>) {
        let mut seen: HashMap<String, String> = HashMap::new();
        for n in names {
            let s = slug(&n.name);
            match seen.get(&s) {
                Some(prev) if *prev != n.name => {
                    let prev = prev.clone();
                    self.err("E0207", n.span, format!("`{}` and `{prev}` both become `{s}` without accents", n.name))
                        .notes
                        .push("names are written without accents in JSON and APIs; pick names that stay different".into());
                }
                Some(_) => {}
                None => {
                    seen.insert(s, n.name.clone());
                }
            }
        }
    }

    // ----- resolution -----

    fn resolve_module(&self, m: usize, name: &str) -> Resolved<usize> {
        if let Some(&t) = self.aliases[m].get(name) {
            return Resolved::Found(t);
        }
        let key = name_key(name);
        let hits: Vec<usize> = self
            .p
            .modules
            .iter()
            .enumerate()
            .filter(|(_, x)| x.short == key)
            .map(|(i, _)| i)
            .collect();
        match hits.as_slice() {
            [one] => Resolved::Found(*one),
            [] => Resolved::Missing,
            many => Resolved::Ambiguous(
                many.iter()
                    .map(|&i| self.p.modules[i].rel.clone())
                    .collect(),
            ),
        }
    }

    fn resolve_type_name(&self, m: usize, q: &QualName) -> Resolved<TypeSym> {
        match q.parts.as_slice() {
            [n] => {
                if let Some(s) = self.local_types[m].get(&n.name) {
                    return Resolved::Found(*s);
                }
                match self.global_types.get(&n.name).map(Vec::as_slice) {
                    Some([(_, s)]) => Resolved::Found(*s),
                    Some(many) if !many.is_empty() => Resolved::Ambiguous(
                        many.iter()
                            .map(|(mm, _)| self.p.modules[*mm].rel.clone())
                            .collect(),
                    ),
                    _ => Resolved::Missing,
                }
            }
            [module, n] => match self.resolve_module(m, &module.name) {
                Resolved::Found(t) => self.local_types[t]
                    .get(&n.name)
                    .map_or(Resolved::Missing, |s| Resolved::Found(*s)),
                Resolved::Ambiguous(v) => Resolved::Ambiguous(v),
                Resolved::Missing => Resolved::Missing,
            },
            _ => Resolved::Missing,
        }
    }

    fn sym_ty(s: TypeSym) -> Ty {
        match s {
            TypeSym::Record(i) => Ty::Record(i),
            TypeSym::Choice(i) => Ty::Choice(i),
        }
    }

    /// Resolve a written type. Reports problems unless `quiet`.
    fn resolve_type(&mut self, m: usize, t: &TypeRef, quiet: bool) -> Ty {
        match t {
            TypeRef::YesNo(_) => Ty::Bool,
            TypeRef::List(i, _) => Ty::List(Box::new(self.resolve_type(m, i, quiet))),
            TypeRef::Table(i, _) => Ty::Table(Box::new(self.resolve_type(m, i, quiet))),
            TypeRef::OneOf(opts, _) => {
                if !quiet {
                    let mut seen = HashSet::new();
                    for o in opts {
                        if !seen.insert(o.name.clone()) {
                            self.err(
                                "E0212",
                                o.span,
                                format!("option `{}` is listed twice", label_text(&o.name)),
                            );
                        }
                    }
                    self.check_slugs(opts.iter());
                }
                let names: Vec<String> = opts.iter().map(|o| o.name.clone()).collect();
                let shown: Vec<String> = names.iter().map(|n| label_text(n)).collect();
                self.choices.push(ChoiceInfo {
                    name: format!("one of {}", shown.join(", ")),
                    options: names,
                    decl: None,
                });
                Ty::Choice(self.choices.len() - 1)
            }
            TypeRef::Named(q) => {
                if q.parts.len() == 1
                    && let Some(b) = builtin_type(&q.parts[0].name)
                {
                    return b;
                }
                match self.resolve_type_name(m, q) {
                    Resolved::Found(s) => Self::sym_ty(s),
                    Resolved::Ambiguous(where_) if !quiet => {
                        self.ambiguous_type(m, q, &where_);
                        Ty::Unknown
                    }
                    Resolved::Missing if !quiet => {
                        self.err("E0211", q.span, format!("unknown type `{}`", q.text()))
                            .notes
                            .push("built-in types are text, number, integer and yes/no".into());
                        Ty::Unknown
                    }
                    _ => Ty::Unknown,
                }
            }
        }
    }

    /// E0206 for a written type that names more than one declaration:
    /// `ticket`, declared in several files, or `billing.ticket`, with several
    /// modules called `billing`.
    fn ambiguous_type(&mut self, m: usize, q: &QualName, where_: &[String]) {
        if let [module, _] = q.parts.as_slice() {
            self.ambiguous_module(module, where_);
            return;
        }
        let short = short_of(&where_[0]);
        let found = where_.join(", ");
        // `billing.ticket` is a way to say which one only when `billing`
        // names that module.
        let note = match self.resolve_module(m, short) {
            Resolved::Found(t) if self.p.modules[t].rel == where_[0] => {
                format!(
                    "write which one, e.g. `{short}.{}` (found in {found})",
                    q.text()
                )
            }
            _ => format!(
                "write which one: add `use {} as <name>` at the top of the file, then write `<name>.{}` (found in {found})",
                where_[0],
                q.text()
            ),
        };
        self.err(
            "E0206",
            q.span,
            format!("`{}` is declared in more than one file", q.text()),
        )
        .notes
        .push(note);
    }

    /// E0206 for `billing.x` when more than one module is called `billing`.
    fn ambiguous_module(&mut self, module: &Ident, where_: &[String]) {
        self.err(
            "E0206",
            module.span,
            format!("more than one module is called `{}`", module.name),
        )
        .notes
        .push(format!(
            "found {}; add `use {} as <name>` at the top of the file",
            where_.join(", "),
            where_[0]
        ));
    }

    /// Where a table is inside `t`, in words for a message, or `None`.
    /// `seen` stops at types that hold themselves.
    fn table_inside(&mut self, t: &Ty, seen: &mut HashSet<Holder>) -> Option<String> {
        match t {
            Ty::Table(_) => Some(format!("`{}` is one", self.show(t))),
            Ty::List(i) | Ty::Opt(i) => self.table_inside(i, seen),
            Ty::Record(_) | Ty::Choice(_) => {
                let h = self.holder(t)?;
                if !seen.insert(h) {
                    return None;
                }
                for f in self.holder_fields(h) {
                    if let Some(inside) = self.table_inside(&f.ty, seen) {
                        return Some(match f.ty {
                            Ty::Table(_) => format!("field `{}` of `{}` is one", f.name, f.owner),
                            _ => format!("{inside}, in field `{}` of `{}`", f.name, f.owner),
                        });
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// The type as a [`Holder`]: a record, or a choice with fields.
    fn holder(&self, t: &Ty) -> Option<Holder> {
        match t {
            Ty::Record(r) => Some(Holder::Record(*r)),
            Ty::Choice(c) if self.is_variant(*c) => Some(Holder::Choice(*c)),
            _ => None,
        }
    }

    /// The fields of a record, or of every option of a choice with fields.
    fn holder_fields(&mut self, h: Holder) -> Vec<HeldField> {
        match h {
            Holder::Record(idx) => {
                let owner = self.records[idx].decl.name.name.clone();
                self.record_fields(idx)
                    .into_iter()
                    .map(|(name, ty, _)| HeldField {
                        owner: owner.clone(),
                        label: name.clone(),
                        name,
                        ty,
                    })
                    .collect()
            }
            Holder::Choice(c) => {
                let mut out = vec![];
                for o in self.choices[c].options.clone() {
                    let owner = format!("{}.{}", self.choices[c].name, label_text(&o));
                    for (name, ty, _) in self.option_fields(c, &o).unwrap_or_default() {
                        out.push(HeldField {
                            owner: owner.clone(),
                            label: format!("{o}.{name}"),
                            name,
                            ty,
                        });
                    }
                }
                out
            }
        }
    }

    fn holder_name(&self, h: Holder) -> String {
        match h {
            Holder::Record(r) => self.records[r].decl.name.name.clone(),
            Holder::Choice(c) => self.choices[c].name.clone(),
        }
    }

    /// The records and choices with fields right inside `t`, through
    /// lists, tables and optional values.
    fn holders_of(&self, t: &Ty, out: &mut Vec<Holder>) {
        match t {
            Ty::List(i) | Ty::Table(i) | Ty::Opt(i) => self.holders_of(i, out),
            t => out.extend(self.holder(t)),
        }
    }

    /// A record (or a choice with fields) inside `t` that holds itself, in
    /// words for a message, or `None`: `` `stmt.body` holds `stmt` again ``.
    fn record_inside_itself(&mut self, t: &Ty) -> Option<String> {
        let mut todo = vec![];
        self.holders_of(t, &mut todo);
        let mut seen = HashSet::new();
        let mut i = 0;
        while i < todo.len() {
            let r = todo[i];
            i += 1;
            if !seen.insert(r) {
                continue;
            }
            if let Some(path) = self.path_back(r, r, &mut HashSet::new()) {
                let name = self.holder_name(r);
                return Some(format!("`{name}.{path}` holds `{name}` again"));
            }
            for f in self.holder_fields(r) {
                self.holders_of(&f.ty, &mut todo);
            }
        }
        None
    }

    /// The fields that lead from `from` to `to`, joined with dots, or
    /// `None`.
    fn path_back(
        &mut self,
        from: Holder,
        to: Holder,
        seen: &mut HashSet<Holder>,
    ) -> Option<String> {
        if !seen.insert(from) {
            return None;
        }
        for f in self.holder_fields(from) {
            let mut inside = vec![];
            self.holders_of(&f.ty, &mut inside);
            for r in inside {
                if r == to {
                    return Some(f.label);
                }
                if let Some(rest) = self.path_back(r, to, seen) {
                    return Some(format!("{}.{rest}", f.label));
                }
            }
        }
        None
    }

    fn record_fields(&mut self, idx: usize) -> Vec<(String, Ty, bool)> {
        let RecordInfo { module, decl } = self.records[idx];
        self.fields_of(module, &decl.fields)
    }

    fn fields_of(&mut self, module: usize, fields: &[Field]) -> Vec<(String, Ty, bool)> {
        fields
            .iter()
            .map(|f| {
                let t = self.resolve_type(module, &f.ty, true);
                let t = if f.optional { Ty::Opt(Box::new(t)) } else { t };
                (f.name.name.clone(), t, f.optional)
            })
            .collect()
    }

    /// Whether the choice has an option with fields, so that its values
    /// are records with a `kind` (a variant record).
    fn is_variant(&self, c: usize) -> bool {
        self.choices[c].decl.is_some_and(|(_, d)| d.has_fields())
    }

    /// The fields of option `opt` of choice `c`: empty for an option
    /// without fields, `None` when there is no such option.
    fn option_fields(&mut self, c: usize, opt: &str) -> Option<Vec<(String, Ty, bool)>> {
        let (m, decl) = self.choices[c].decl?;
        let o = decl.options.iter().find(|o| o.name.name == opt)?;
        Some(match &o.fields {
            Some(fields) => self.fields_of(m, fields),
            None => vec![],
        })
    }

    /// The type of a field that every option of the choice `c` has, with
    /// the same type: it can be read whatever the option (`n.line`).
    fn shared_field(&mut self, c: usize, field: &str) -> Option<Ty> {
        let mut found: Option<Ty> = None;
        for o in self.choices[c].options.clone() {
            let fields = self.option_fields(c, &o)?;
            let (_, t, _) = fields.into_iter().find(|(n, _, _)| n == field)?;
            match &found {
                Some(f) if !self.same_ty(f, &t) => return None,
                Some(_) => {}
                None => found = Some(t),
            }
        }
        found
    }

    /// `node.ask`, written as a type: the choice with fields `node` and
    /// the option named last. `None` when the part before the last does
    /// not name a choice with fields.
    fn variant_name(&self, m: usize, q: &QualName) -> Option<(usize, String)> {
        let (last, prefix) = q.parts.split_last()?;
        if prefix.is_empty() {
            return None;
        }
        let pq = QualName {
            parts: prefix.to_vec(),
            span: prefix[0].span.to(prefix[prefix.len() - 1].span),
        };
        match self.resolve_type_name(m, &pq) {
            Resolved::Found(TypeSym::Choice(c)) if self.is_variant(c) => {
                Some((c, last.name.clone()))
            }
            _ => None,
        }
    }

    fn resolve_knowledge(&mut self, m: usize, q: &QualName) {
        let p = self.p;
        match q.parts.as_slice() {
            [n] => {
                if self.local_knowledge[m].contains_key(&n.name) {
                    return;
                }
                let key = name_key(&n.name);
                let hits: Vec<&str> = p
                    .knowledge
                    .iter()
                    .filter(|k| k.key == key)
                    .map(|k| k.rel.as_str())
                    .collect();
                match hits.as_slice() {
                    [_] => {}
                    [] => {
                        self.err("E0232", q.span, format!("no document named `{}`", n.name))
                            .notes
                            .push(format!("add a file `{}.md` to the project, or declare `knowledge {} from \"path/to/file.md\"`", n.name.replace('_', "-"), n.name));
                    }
                    many => {
                        let list = many.join(", ");
                        self.err(
                            "E0206",
                            q.span,
                            format!("more than one document is named `{}`", n.name),
                        )
                        .notes
                        .push(format!(
                            "found {list}; declare which one with `knowledge {} from \"...\"`",
                            n.name
                        ));
                    }
                }
            }
            [module, n] => match self.resolve_module(m, &module.name) {
                Resolved::Found(t) if self.local_knowledge[t].contains_key(&n.name) => {}
                _ => {
                    self.err("E0232", q.span, format!("unknown document `{}`", q.text()));
                }
            },
            _ => {
                self.err("E0232", q.span, format!("unknown document `{}`", q.text()));
            }
        }
    }

    // ----- declarations -----

    fn check_declarations(&mut self, m: usize) {
        let p = self.p;
        for d in &p.modules[m].ast.decls {
            match d {
                Decl::Record(r) => {
                    let mut seen = HashSet::new();
                    for f in &r.fields {
                        if !seen.insert(f.name.name.clone()) {
                            self.err(
                                "E0212",
                                f.name.span,
                                format!("field `{}` is declared twice", f.name.name),
                            );
                        }
                        self.resolve_type(m, &f.ty, false);
                    }
                    self.check_slugs(r.fields.iter().map(|f| &f.name));
                }
                Decl::Choice(c) => {
                    for o in &c.options {
                        let Some(fields) = &o.fields else { continue };
                        let mut seen = HashSet::new();
                        for f in fields {
                            if !seen.insert(f.name.name.clone()) {
                                self.err(
                                    "E0212",
                                    f.name.span,
                                    format!("field `{}` is declared twice", f.name.name),
                                );
                            }
                            if f.name.name == "kind" {
                                self.err(
                                    "E0214",
                                    f.name.span,
                                    format!(
                                        "an option cannot have a field called `kind`: in JSON, `kind` says which option of `{}` a value is",
                                        c.name.name
                                    ),
                                )
                                .notes
                                .push(format!(
                                    "a value of `{}` is written `{{\"kind\": \"{}\", ...}}` in JSON; give the field another name",
                                    c.name.name, o.name.name
                                ));
                            }
                            self.resolve_type(m, &f.ty, false);
                        }
                        self.check_slugs(fields.iter().map(|f| &f.name));
                    }
                }
                Decl::Knowledge(k) if !p.has_file(&k.path) => {
                    self.err(
                        "E0231",
                        k.path_span,
                        format!("document not found: {}", k.path),
                    )
                    .notes
                    .push("paths are relative to the project root".into());
                }
                _ => {}
            }
        }
    }

    // ----- flows -----

    fn input_type(&mut self, m: usize, input: &Input, quiet: bool) -> Ty {
        match &input.ty {
            Some(t) => self.resolve_type(m, t, quiet),
            None => {
                let q = QualName {
                    parts: vec![input.name.clone()],
                    span: input.name.span,
                };
                match self.resolve_type_name(m, &q) {
                    Resolved::Found(s) => Self::sym_ty(s),
                    _ if quiet => Ty::Unknown,
                    Resolved::Ambiguous(where_) => {
                        self.err(
                            "E0206",
                            input.name.span,
                            format!(
                                "type `{}` is declared in more than one file",
                                input.name.name
                            ),
                        )
                        .notes
                        .push(format!(
                            "write `{} as <module>.{}` (found in {})",
                            input.name.name,
                            input.name.name,
                            where_.join(", ")
                        ));
                        Ty::Unknown
                    }
                    Resolved::Missing => {
                        let n = &input.name.name;
                        self.err("E0211", input.name.span, format!("input `{n}` has no type"))
                            .notes
                            .push(format!("write `{n} as text` (or number, yes/no), or declare `{n} has:` with its fields"));
                        Ty::Unknown
                    }
                }
            }
        }
    }

    fn check_flow(&mut self, m: usize, f: &'a FlowDecl) {
        let mut ctx = FlowCtx::new(m);
        ctx.gives = f.gives.as_ref().map(|g| {
            let t = self.resolve_type(m, g, false);
            if f.gives_optional {
                Ty::Opt(Box::new(t))
            } else {
                t
            }
        });
        let mut inputs = vec![];
        for i in &f.inputs {
            self.warn_answer_name(&i.name);
            let ty = self.input_type(m, i, false);
            if self.record {
                let id = self.type_id(&ty);
                inputs.push((i.name.name.clone(), id));
            }
            if ctx
                .vars
                .insert(
                    i.name.name.clone(),
                    Var {
                        ty,
                        kind: VarKind::Input,
                    },
                )
                .is_some()
            {
                self.err(
                    "E0241",
                    i.name.span,
                    format!("input `{}` is listed twice", i.name.name),
                );
            }
        }
        let ends = self.check_block(&mut ctx, &f.body);
        if self.record {
            let gives = match &ctx.gives {
                Some(t) => self.type_id(&t.clone()),
                None => self.type_id(&Ty::Nothing),
            };
            self.types.finish_flow(f, inputs, Some(gives));
        }
        if ctx.gives.is_some() && !ends && !f.has_syntax_errors {
            self.err(
                "E0270",
                f.name.span,
                format!(
                    "not every path through `{}` ends with `finish`, `stop` or `hand over to`",
                    f.name.name
                ),
            )
            .notes
            .push("every input needs a defined outcome; add a `finish with ...` at the end".into());
        }
        self.check_step_slugs(&ctx.steps);
        let key = (m, f.name.name.clone());
        // A flow declared twice: the first one is the flow of that name.
        self.steps.entry(key.clone()).or_insert(ctx.steps);
        self.calls.entry(key).or_insert(ctx.calls);
    }

    /// Two questions of a flow whose names become the same without accents
    /// (E0207), reported at the second one.
    fn check_step_slugs(&mut self, steps: &[StepInfo]) {
        let mut seen: HashMap<String, &StepInfo> = HashMap::new();
        for s in steps {
            let k = slug(&s.name);
            match seen.get(&k) {
                Some(prev) if prev.name != s.name => {
                    let msg = format!(
                        "questions `{}` and `{}` both become `{k}` without accents",
                        s.name, prev.name
                    );
                    let (line, _) = self
                        .p
                        .sources
                        .get(prev.span.file)
                        .line_col(prev.span.start as usize);
                    let d = self.err("E0207", s.span, msg);
                    d.notes
                        .push(format!("`ask {}` is on line {line}", prev.name));
                    d.notes.push("questions are named without accents in JSON, traces and tests; pick names that stay different".into());
                }
                Some(_) => {}
                None => {
                    seen.insert(k, s);
                }
            }
        }
    }

    /// Returns whether the block always ends (`finish`, `stop`, `hand over to`).
    fn check_block(&mut self, ctx: &mut FlowCtx, stmts: &'a [Stmt]) -> bool {
        let mut ended = false;
        let mut warned = false;
        for s in stmts {
            if ended && !warned {
                self.warn("W0271", s.span(), "this line is never reached")
                    .label = Some("the flow has already finished or stopped above".into());
                warned = true;
            }
            if self.check_stmt(ctx, s) {
                ended = true;
            }
        }
        ended
    }

    /// `ask answer, answer is text` is valid but reads badly (spec errors W0245).
    fn warn_answer_name(&mut self, name: &Ident) {
        if name.name == "answer" {
            self.warn(
                "W0245",
                name.span,
                "`answer` is easy to confuse with `answer is ...`",
            )
            .notes
            .push("pick a name that says what it holds, like `reply`, `price` or `topic`".into());
        }
    }

    fn declare(&mut self, ctx: &mut FlowCtx, name: &Ident, var: Var) {
        if ctx.lookup(&name.name).is_some() {
            if let Some(other) = ctx.made_elsewhere(&name.name) {
                self.made_again(ctx, name, var, other);
                return;
            }
            self.err(
                "E0241",
                name.span,
                format!("`{}` is already used in this flow", name.name),
            )
            .notes
            .push("give it a different name".into());
            return;
        }
        ctx.vars.insert(name.name.clone(), var);
        ctx.made(name);
    }

    /// `name` made again, by an `ask` or a `set`, in a branch that never runs
    /// together with the ones that made it before (`other`). Both must give
    /// it the same type (E0246).
    fn made_again(&mut self, ctx: &mut FlowCtx, name: &Ident, var: Var, other: Span) {
        let Some(old) = ctx.vars.get(&name.name).cloned() else {
            return;
        };
        let ty = match (&old.ty, &var.ty) {
            (Ty::Null, Ty::Null) => Ty::Null,
            (Ty::Null, t) | (t, Ty::Null) => match t {
                Ty::Opt(_) => t.clone(),
                t => Ty::Opt(Box::new(t.clone())),
            },
            (a, b) if self.same_ty(a, b) || assignable(a, b) => a.clone(),
            (a, b) if assignable(b, a) => b.clone(),
            (a, b) => {
                let (here, there) = (self.show(b), self.show(a));
                let line = self.line_of(other);
                self.err(
                    "E0246",
                    name.span,
                    format!(
                        "`{}` is {here} here, but {there} in the other branch (line {line})",
                        name.name
                    ),
                )
                .notes
                .push("a name made in branches that never both run needs the same type in each; give both the same type, or use two names".into());
                a.clone()
            }
        };
        let kind = if old.kind == var.kind {
            old.kind
        } else {
            VarKind::Ask
        };
        ctx.vars.insert(name.name.clone(), Var { ty, kind });
        ctx.made(name);
    }

    /// Whether two types are the same, comparing choices by their answers.
    fn same_ty(&self, a: &Ty, b: &Ty) -> bool {
        match (a, b) {
            (Ty::Unknown, _) | (_, Ty::Unknown) => true,
            (Ty::Choice(x), Ty::Choice(y)) => self.choices[*x].options == self.choices[*y].options,
            (Ty::List(x), Ty::List(y))
            | (Ty::Opt(x), Ty::Opt(y))
            | (Ty::Table(x), Ty::Table(y)) => self.same_ty(x, y),
            _ => a == b,
        }
    }

    /// The line a span starts on.
    fn line_of(&self, span: Span) -> usize {
        self.p
            .sources
            .get(span.file)
            .line_col(span.start as usize)
            .0
    }

    /// The end of an `if` or `when` group `g` whose branches start at
    /// `parent`. `carry_on[i]`: whether branch `i` can go on after the
    /// group. A name asked (`ask`) in more than one of its branches is known
    /// after the group only if every branch that goes on makes it;
    /// otherwise it is unknown there (core.md §5.2). A name made in every
    /// branch that goes on counts, after the group, as made where the group
    /// is.
    fn close_group(&mut self, ctx: &mut FlowCtx, g: u32, parent: &Branch, carry_on: &[bool]) {
        let names: Vec<String> = ctx.made_at.keys().cloned().collect();
        for name in names {
            let defs = ctx.made_at.get_mut(&name).unwrap();
            let in_group = |b: &Branch| b.iter().find(|(h, _)| *h == g).map(|(_, i)| *i);
            let branches: HashSet<u32> = defs.iter().filter_map(|(b, _)| in_group(b)).collect();
            if branches.is_empty() {
                continue;
            }
            let at_top = |i: u32| {
                defs.iter()
                    .any(|(b, _)| b.len() == parent.len() + 1 && b.last() == Some(&(g, i)))
            };
            let everywhere = carry_on
                .iter()
                .enumerate()
                .all(|(i, &goes_on)| !goes_on || at_top(i as u32));
            let first = defs
                .iter()
                .find(|(b, _)| in_group(b).is_some())
                .map(|(_, s)| *s)
                .unwrap();
            if everywhere {
                defs.retain(|(b, _)| in_group(b).is_none());
                defs.push((parent.clone(), first));
            } else if branches.len() > 1
                && ctx.vars.get(&name).is_some_and(|v| v.kind == VarKind::Ask)
            {
                defs.retain(|(b, _)| in_group(b).is_none());
                ctx.vars.remove(&name);
                ctx.partial.insert(name);
            }
            // Made in one branch only, or only by `set`: known after the
            // group, as any variable of the flow is (core.md §5.2).
        }
    }

    /// `together:` (spec §5.9): each line is a branch that runs at the same
    /// time as the others, so no branch may read what another one makes.
    fn check_together(&mut self, ctx: &mut FlowCtx, branches: &'a [Stmt]) {
        let mut made: Vec<Option<&'a Ident>> = vec![];
        for s in branches {
            made.push(match s {
                Stmt::Ask(a) => Some(&a.name),
                Stmt::Set { name, .. } => Some(name),
                other => {
                    self.err(
                        "E0300",
                        other.span(),
                        "each line inside `together` is one branch: an `ask` or a `set`",
                    )
                    .notes
                    .push("do branching and endings after the `together` block, once every result is in".into());
                    None
                }
            });
        }
        let mut twice = vec![false; made.len()];
        for (i, a) in made.iter().enumerate() {
            let Some(a) = a else { continue };
            if made[..i].iter().flatten().any(|b| b.name == a.name) {
                twice[i] = true;
                self.err(
                    "E0302",
                    a.span,
                    format!("`{}` is made by two branches of `together`", a.name),
                )
                .notes
                .push("give each branch's result its own name".into());
            }
        }
        for (i, s) in branches.iter().enumerate() {
            let mut reads = vec![];
            match s {
                Stmt::Ask(a) => a.about.iter().flatten().for_each(|e| e.reads(&mut reads)),
                Stmt::Set { value, .. } => value.reads(&mut reads),
                _ => continue,
            }
            for (name, span) in reads {
                let other = made
                    .iter()
                    .enumerate()
                    .any(|(j, m)| j != i && m.is_some_and(|m| m.name == name));
                if other {
                    self.err(
                        "E0301",
                        span,
                        format!(
                            "`{name}` is made by another branch of `together`, which runs at the same time"
                        ),
                    )
                    .notes
                    .push("use it after the `together` block, when every branch has finished".into());
                }
            }
        }
        for (s, twice) in branches.iter().zip(twice) {
            if !twice && matches!(s, Stmt::Ask(_) | Stmt::Set { .. }) {
                self.check_stmt(ctx, s);
            }
        }
    }

    fn check_stmt(&mut self, ctx: &mut FlowCtx, s: &'a Stmt) -> bool {
        match s {
            Stmt::Together { branches, .. } => {
                self.check_together(ctx, branches);
                false
            }
            Stmt::Ask(a) => {
                self.check_ask(ctx, a);
                false
            }
            Stmt::Set { name, value } => {
                forget(ctx, &name.name);
                if ctx.lookup(&name.name).is_some()
                    && let Some(other) = ctx.made_elsewhere(&name.name)
                {
                    let ty = self.type_of(ctx, value);
                    let var = Var {
                        ty,
                        kind: VarKind::Set,
                    };
                    self.made_again(ctx, name, var, other);
                    return false;
                }
                match ctx.lookup(&name.name).cloned() {
                    Some(v) if v.kind != VarKind::Set => {
                        let what = match v.kind {
                            VarKind::Input => "an input of the flow",
                            VarKind::Ask => "the answer of an `ask`",
                            _ => "the item of a `for each` loop",
                        };
                        self.err(
                            "E0243",
                            name.span,
                            format!("`{}` is {what} and cannot be changed", name.name),
                        )
                        .notes
                        .push("store the new value under another name".into());
                        self.type_of(ctx, value);
                    }
                    // A variable that starts out missing takes the type of
                    // the first value it is given, as an optional value
                    // (spec §5.2).
                    Some(v) if v.ty == Ty::Null => {
                        let ty = match self.type_of(ctx, value) {
                            Ty::Null => Ty::Null,
                            t @ Ty::Opt(_) => t,
                            t => Ty::Opt(Box::new(t)),
                        };
                        ctx.vars.insert(name.name.clone(), Var { ty, kind: v.kind });
                    }
                    Some(v) if !v.ty.has_unknown() => self.check_expr(ctx, value, &v.ty),
                    _ => {
                        if ctx.lookup(&name.name).is_none() {
                            self.warn_answer_name(name);
                        }
                        let t = self.type_of(ctx, value);
                        let new = ctx.lookup(&name.name).is_none();
                        ctx.vars.insert(
                            name.name.clone(),
                            Var {
                                ty: t,
                                kind: VarKind::Set,
                            },
                        );
                        if new {
                            ctx.made(name);
                        }
                    }
                }
                false
            }
            Stmt::Add { value, list, .. } => {
                match ctx.lookup(&list.name).cloned() {
                    None => {
                        self.err(
                            "E0243",
                            list.span,
                            format!("`{}` does not exist yet", list.name),
                        )
                        .notes
                        .push(format!("create it first: `set {} to []`", list.name));
                        self.type_of(ctx, value);
                    }
                    Some(v) if v.kind != VarKind::Set => {
                        self.err(
                            "E0243",
                            list.span,
                            format!("`{}` cannot be changed", list.name),
                        )
                        .notes
                        .push(format!("copy it first: `set my_list to {}`", list.name));
                        // The value is still looked into, for its own
                        // problems; not against the list, which cannot
                        // take it anyway.
                        self.type_of(ctx, value);
                    }
                    Some(Var {
                        ty: Ty::List(inner),
                        ..
                    }) => {
                        if inner.has_unknown() {
                            let t = self.type_of(ctx, value);
                            if t != Ty::Unknown {
                                ctx.vars.insert(
                                    list.name.clone(),
                                    Var {
                                        ty: Ty::List(Box::new(t)),
                                        kind: VarKind::Set,
                                    },
                                );
                            }
                        } else {
                            self.check_expr(ctx, value, &inner);
                        }
                    }
                    Some(Var {
                        ty: Ty::Unknown, ..
                    }) => {
                        self.type_of(ctx, value);
                    }
                    Some(v) => {
                        let shown = self.show(&v.ty);
                        self.err(
                            "E0250",
                            list.span,
                            format!("`add ... to` needs a list, but `{}` is {shown}", list.name),
                        );
                        self.type_of(ctx, value);
                    }
                }
                false
            }
            Stmt::SetEntry {
                table, key, value, ..
            } => {
                if let Some(inner) = self.changed_table(ctx, table, "set ...[...] to") {
                    self.check_expr(ctx, key, &Ty::Text);
                    self.check_expr(ctx, value, &inner);
                } else {
                    self.type_of(ctx, key);
                    self.type_of(ctx, value);
                }
                false
            }
            Stmt::Remove { key, table, .. } => {
                if self.changed_table(ctx, table, "remove ... from").is_some() {
                    self.check_expr(ctx, key, &Ty::Text);
                } else {
                    self.type_of(ctx, key);
                }
                false
            }
            Stmt::If {
                cond,
                then,
                otherwise,
                ..
            } => {
                self.check_cond(ctx, cond);
                let entry = ctx.facts();
                // What the condition says when it is `yes`, for the first
                // branch, and when it is `no`, for the other one.
                let yes = self.variant_facts(ctx, cond);
                let no = self.variant_facts_when_no(ctx, cond);
                ctx.nonnull.extend(nonnull_facts(cond));
                ctx.narrowed.extend(yes);
                let parent = ctx.branch.clone();
                let g = ctx.open_group();
                ctx.branch.push((g, 0));
                let t = self.check_block(ctx, then);
                let after_then = ctx.facts();
                ctx.restore(entry.clone());
                ctx.nonnull.extend(missing_facts(cond));
                ctx.narrowed.extend(no);
                ctx.branch = parent.clone();
                ctx.branch.push((g, 1));
                let e = match otherwise {
                    Some(b) => self.check_block(ctx, b),
                    None => false,
                };
                let after_else = ctx.facts();
                ctx.branch = parent.clone();
                self.close_group(ctx, g, &parent, &[!t, !e]);
                // After the `if`, what holds at the end of each branch that
                // goes on: when one branch always ends the flow
                // (`if x is missing: finish`), what the other one knows
                // holds for the rest of the block (spec §5.3).
                ctx.restore(match (t, e) {
                    (true, false) => after_else,
                    (false, true) => after_then,
                    (false, false) => after_then.meet(&after_else),
                    (true, true) => entry,
                });
                t && e
            }
            Stmt::When(g) => self.check_when(ctx, g),
            Stmt::ForEach {
                var, iter, body, ..
            } => {
                let it = self.type_of(ctx, iter);
                let elem = match it {
                    Ty::List(e) => *e,
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        let shown = self.show(&other);
                        let d = self.err(
                            "E0254",
                            iter.span,
                            format!("`for each` needs a list, found {shown}"),
                        );
                        if matches!(other, Ty::Table(_)) {
                            d.notes.push(format!(
                                "go through its keys: `for each key in keys({})`",
                                arg_text(iter)
                            ));
                        }
                        Ty::Unknown
                    }
                };
                self.warn_answer_name(var);
                let mut scope = HashMap::new();
                scope.insert(
                    var.name.clone(),
                    Var {
                        ty: elem,
                        kind: VarKind::Loop,
                    },
                );
                ctx.loops.push(scope);
                ctx.loop_depth += 1;
                forget_set_in(ctx, body);
                let entry = ctx.facts();
                self.check_block(ctx, body);
                ctx.restore(entry);
                ctx.loop_depth -= 1;
                ctx.loops.pop();
                false
            }
            Stmt::ForRange {
                var,
                from,
                to,
                body,
                ..
            } => {
                self.check_expr(ctx, from, &Ty::Int);
                self.check_expr(ctx, to, &Ty::Int);
                self.warn_answer_name(var);
                let scope = HashMap::from([(
                    var.name.clone(),
                    Var {
                        ty: Ty::Int,
                        kind: VarKind::Loop,
                    },
                )]);
                ctx.loops.push(scope);
                ctx.loop_depth += 1;
                forget_set_in(ctx, body);
                let entry = ctx.facts();
                self.check_block(ctx, body);
                ctx.restore(entry);
                ctx.loop_depth -= 1;
                ctx.loops.pop();
                false
            }
            Stmt::RepeatWhile { cond, body, .. } => {
                // The condition is checked again after each round.
                forget_set_in(ctx, body);
                self.check_cond(ctx, cond);
                let entry = ctx.facts();
                ctx.loop_depth += 1;
                self.check_block(ctx, body);
                ctx.loop_depth -= 1;
                ctx.restore(entry);
                false
            }
            Stmt::Finish { value, span } => {
                match (ctx.gives.clone(), value) {
                    (Some(t), Some(v)) => self.check_expr(ctx, v, &t),
                    // `gives text, optional`: a plain `finish` gives `missing`.
                    (Some(Ty::Opt(_)), None) => {}
                    (Some(t), None) => {
                        let shown = self.show(&t);
                        self.err(
                            "E0271",
                            *span,
                            format!("this flow gives {shown}; write `finish with <value>`"),
                        )
                        .notes
                        .push("to let the flow end without a result, add `, optional` after the type on the flow line, like `gives text, optional`".into());
                    }
                    (None, Some(v)) => {
                        self.type_of(ctx, v);
                        self.err("E0271", v.span, "this flow gives nothing")
                            .notes
                            .push(
                                "remove `with ...`, or add `, gives <type>` to the flow line"
                                    .into(),
                            );
                    }
                    (None, None) => {}
                }
                true
            }
            Stmt::Stop { message, .. } => {
                self.check_expr(ctx, message, &Ty::Text);
                true
            }
            Stmt::HandOver { run, span } => {
                let rt = self.check_run(ctx, run);
                if let Some(g) = ctx.gives.clone()
                    && !assignable(&g, &rt)
                {
                    let (a, b) = (self.show(&g), self.show(&rt));
                    self.err(
                        "E0250",
                        *span,
                        format!("this flow gives {a}, but `{}` gives {b}", run.target.text()),
                    );
                }
                true
            }
            Stmt::Expr(e) => {
                self.type_of(ctx, e);
                if !matches!(e.kind, ExprKind::Run(_)) {
                    self.warn("W0272", e.span, "this line does nothing")
                        .notes
                        .push("to keep a value, write `set name to ...`".into());
                }
                false
            }
        }
    }

    /// The table a `set t[k] to` or `remove k from t` line changes: the type
    /// of its values. `None` after reporting why it cannot be changed, and
    /// when its type is not known.
    fn changed_table(&mut self, ctx: &FlowCtx, table: &Ident, what: &str) -> Option<Ty> {
        let var = ctx.lookup(&table.name).cloned();
        if let Some(v) = &var
            && !matches!(v.ty, Ty::Table(_) | Ty::Unknown)
        {
            let shown = self.show(&v.ty);
            let d = self.err(
                "E0256",
                table.span,
                format!("`{what}` needs a table, but `{}` is {shown}", table.name),
            );
            if matches!(v.ty, Ty::List(_)) {
                d.notes.push("the items of a list cannot be changed by position; build a new list with `add`, or keep the values in a `table of ...`".into());
            }
            return None;
        }
        match var {
            None => {
                self.err(
                    "E0243",
                    table.span,
                    format!("`{}` does not exist yet", table.name),
                )
                .notes
                .push(format!(
                    "create it first: `set {} to table of <type>`",
                    table.name
                ));
                None
            }
            Some(v) if v.kind != VarKind::Set => {
                self.err(
                    "E0243",
                    table.span,
                    format!("`{}` cannot be changed", table.name),
                )
                .notes
                .push(format!("copy it first: `set my_table to {}`", table.name));
                None
            }
            Some(Var {
                ty: Ty::Table(inner),
                ..
            }) => Some(*inner),
            Some(_) => None,
        }
    }

    fn check_ask(&mut self, ctx: &mut FlowCtx, a: &'a AskStmt) {
        let m = ctx.m;
        if let Some(about) = &a.about {
            let mut names = HashSet::new();
            for e in about {
                self.type_of(ctx, e);
                match e.as_path() {
                    Some(path) => {
                        let last = path.last().unwrap().to_string();
                        if !names.insert(last.clone()) {
                            self.err(
                                "E0244",
                                e.span,
                                format!("two values after `about` are both called `{last}`"),
                            );
                        }
                    }
                    None => {
                        self.err(
                            "E0244",
                            e.span,
                            "`about` takes names, like `ticket` or `items of order`",
                        )
                        .notes
                        .push("compute the value first with `set`, then pass its name".into());
                    }
                }
            }
        }
        let ty = self.resolve_type(m, &a.answer, false);
        if let Some(inside) = self.table_inside(&ty, &mut HashSet::new()) {
            let d = self.err(
                "E0257",
                a.answer.span(),
                format!("an answer cannot hold a table: {inside}"),
            );
            d.notes.push("the AI's answers are checked with structured outputs, which need every key of an object written in the type; the keys of a table are not known in advance".into());
            d.notes.push("ask for a list of records instead, for example `list of price` with `price has:` `name: text` and `amount: number`, then fill a table from it with `set t[p.name] to p.amount`".into());
        }
        if let Some(inside) = self.record_inside_itself(&ty) {
            let d = self.err(
                "E0258",
                a.answer.span(),
                format!("an answer cannot hold a record inside itself: {inside}"),
            );
            d.notes.push("the AI's answers are checked with structured outputs, which do not take a type that holds itself".into());
            d.notes.push("give the answer a fixed depth, for example `section has:` with `items: list of point`, where `point` holds no `section`".into());
        }
        if let Some(u) = &a.using
            && !self.p.config.models.contains_key(&u.name)
        {
            let known = self
                .p
                .config
                .models
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            let d = self.err("E0224", u.span, format!("unknown model `{}`", u.name));
            d.notes.push(format!("models: {known}"));
            d.notes.push(format!(
                "add `[models.{}]` to prom.toml to define it",
                u.name
            ));
        }
        for k in &a.with {
            self.resolve_knowledge(m, k);
        }
        if ctx
            .steps
            .iter()
            .any(|s| s.name == a.name.name && !exclusive(&s.branch, &ctx.branch))
        {
            self.err("E0242", a.name.span, format!("there is already an `ask {}` in this flow", a.name.name))
                .notes
                .push("each question in a flow needs its own name so tests and traces can tell them apart".into());
        }
        self.warn_answer_name(&a.name);
        if self.record {
            let id = self.type_id(&ty);
            self.types.set_ask(a, id);
        }
        ctx.steps.push(StepInfo {
            name: a.name.name.clone(),
            ty: ty.clone(),
            in_loop: ctx.loop_depth > 0,
            span: a.name.span,
            branch: ctx.branch.clone(),
        });
        self.declare(
            ctx,
            &a.name,
            Var {
                ty,
                kind: VarKind::Ask,
            },
        );
    }

    fn check_cond(&mut self, ctx: &mut FlowCtx, cond: &'a Expr) {
        let t = self.type_of(ctx, cond);
        if !matches!(t, Ty::Bool | Ty::Unknown) {
            let shown = self.show(&t);
            self.err(
                "E0255",
                cond.span,
                format!("a condition must be yes/no, found {shown}"),
            );
        }
    }

    fn check_when(&mut self, ctx: &mut FlowCtx, g: &'a WhenGroup) -> bool {
        let st = self.type_of(ctx, &g.subject);
        let base = match st {
            Ty::Opt(inner) => {
                self.warn("W0280", g.subject.span, "this value may be missing")
                    .notes
                    .push("add `otherwise:` or check `is not missing` first".into());
                *inner
            }
            t => t,
        };
        let options: Option<Vec<String>> = match &base {
            Ty::Choice(c) => Some(self.choices[*c].options.clone()),
            _ => None,
        };
        let mut covered: HashSet<String> = HashSet::new();
        let mut all_end = true;
        let parent = ctx.branch.clone();
        let group = ctx.open_group();
        let mut carry_on = vec![];
        // What is known after the group: what was known before it and is
        // still known at the end of each arm that goes on.
        let entry = ctx.facts();
        let mut after = entry.clone();
        for (i, arm) in g.arms.iter().enumerate() {
            for value in &arm.values {
                let key = match (&value.kind, &options) {
                    // A name made in this flow is its value, not an answer,
                    // as when the flow runs.
                    (ExprKind::Var(n), Some(opts)) if ctx.lookup(n).is_some() => {
                        let shown = self.show(&base);
                        let d = self.err(
                            "E0261",
                            value.span,
                            format!("`{n}` is a name made in this flow, not one of the answers ({shown})"),
                        );
                        if opts.contains(n) {
                            d.notes.push(format!("a `when` line compares with the answers; write this one in quotes, `\"{n}\"`, or give the name made here another name"));
                        }
                        "?".into()
                    }
                    // A quoted label is that label (`when kind is "needs reply"`).
                    (ExprKind::Var(n) | ExprKind::Str(n), Some(opts)) => {
                        if !opts.contains(n) {
                            let shown = self.show(&base);
                            let written = match &value.kind {
                                ExprKind::Str(_) => crate::trace::quote(n),
                                _ => n.clone(),
                            };
                            self.err(
                                "E0261",
                                value.span,
                                format!("`{written}` is not one of the answers ({shown})"),
                            );
                        }
                        n.clone()
                    }
                    (_, Some(_)) => {
                        let shown = self.show(&base);
                        self.err(
                            "E0261",
                            value.span,
                            format!("write one of the answers: {shown}"),
                        );
                        "?".into()
                    }
                    _ => {
                        let literal = match &value.kind {
                            ExprKind::Str(_) | ExprKind::Int(_) | ExprKind::Float(_) => true,
                            ExprKind::Unary(UnOp::Neg, i) => {
                                matches!(i.kind, ExprKind::Int(_) | ExprKind::Float(_))
                            }
                            _ => false,
                        };
                        if matches!(base, Ty::Text | Ty::Int | Ty::Num) && !literal {
                            let shown = self.show(&base);
                            self.err(
                                "E0264",
                                value.span,
                                format!("`when` on {shown} takes values written out, like `\"(\"` or `0`"),
                            )
                            .notes
                            .push("to compare with a value kept in a name, use `if`".into());
                            // Looked into for its own problems, not compared.
                            self.type_of(ctx, value);
                        } else {
                            let want = if base == Ty::Int {
                                Ty::Num
                            } else {
                                base.clone()
                            };
                            self.check_expr(ctx, value, &want);
                        }
                        literal_key(value)
                    }
                };
                if !covered.insert(key.clone()) {
                    let shown = if options.is_some() {
                        label_text(&key)
                    } else {
                        key.clone()
                    };
                    self.warn(
                        "W0262",
                        value.span,
                        format!("`{shown}` is handled twice; only the first one runs"),
                    );
                }
            }
            ctx.branch.push((group, i as u32));
            ctx.restore(entry.clone());
            if let (Ty::Choice(c), Some(path), [value]) =
                (&base, g.subject.as_path(), arm.values.as_slice())
                && self.is_variant(*c)
                && let ExprKind::Var(opt) | ExprKind::Str(opt) = &value.kind
                && self.choices[*c].options.contains(opt)
                && !(matches!(value.kind, ExprKind::Var(_)) && ctx.lookup(opt).is_some())
            {
                ctx.narrowed.push((path.join("."), *c, opt.clone()));
            }
            let ends = self.check_block(ctx, &arm.body);
            ctx.branch = parent.clone();
            carry_on.push(!ends);
            if !ends {
                all_end = false;
                after = after.meet(&ctx.facts());
            }
        }
        ctx.restore(entry.clone());
        ctx.branch.push((group, g.arms.len() as u32));
        let otherwise_ends = g.otherwise.as_ref().map(|b| self.check_block(ctx, b));
        if otherwise_ends == Some(false) {
            after = after.meet(&ctx.facts());
        }
        ctx.restore(after);
        ctx.branch = parent.clone();
        if let Some(ends) = otherwise_ends {
            carry_on.push(!ends);
        }
        self.close_group(ctx, group, &parent, &carry_on);
        if g.otherwise.is_none() {
            match (&base, &options) {
                (_, Some(opts)) => {
                    let missing: Vec<&String> =
                        opts.iter().filter(|o| !covered.contains(*o)).collect();
                    if !missing.is_empty() {
                        let list = missing
                            .iter()
                            .map(|o| format!("`{}`", label_text(o)))
                            .collect::<Vec<_>>()
                            .join(", ");
                        self.err("E0260", g.span, format!("no `when` for {list}"))
                            .notes
                            .push("every answer needs a path: add the missing `when` lines or an `otherwise:`".into());
                    }
                }
                (Ty::Bool, _) => {
                    if !(covered.contains("yes") && covered.contains("no")) {
                        self.err(
                            "E0260",
                            g.span,
                            "handle both `yes` and `no`, or add `otherwise:`",
                        );
                    }
                }
                (Ty::Unknown, _) => {}
                (t @ (Ty::Text | Ty::Int | Ty::Num), _) => {
                    let shown = self.show(t);
                    self.err(
                        "E0263",
                        g.span,
                        format!("`when` on {shown} needs an `otherwise:`"),
                    )
                    .notes
                    .push(format!(
                        "{shown} has no closed list of values, so say what happens to the others"
                    ));
                    // Other values carry on after the group, so lines after it
                    // are not reported as unreachable.
                    all_end = false;
                }
                (t, _) => {
                    let shown = self.show(t);
                    self.err(
                        "E0260",
                        g.span,
                        format!("`when` on {shown} needs an `otherwise:`"),
                    );
                }
            }
        }
        // A non-exhaustive group was reported above (E0260); treating it as
        // ending avoids a second, derived E0270 for the same cause.
        all_end && otherwise_ends.unwrap_or(true)
    }

    fn check_run(&mut self, ctx: &mut FlowCtx, run: &'a Run) -> Ty {
        let q = &run.target;
        let found: Option<(usize, &'a FlowDecl)> = match q.parts.as_slice() {
            [f] => self.flows[ctx.m].get(&f.name).map(|d| (ctx.m, *d)),
            [module, f] => match self.resolve_module(ctx.m, &module.name) {
                Resolved::Found(t) => self.flows[t].get(&f.name).map(|d| (t, *d)),
                Resolved::Ambiguous(where_) => {
                    self.ambiguous_module(module, &where_);
                    // The values given are still looked into, for their
                    // own problems.
                    for (_, v) in &run.args {
                        self.type_of(ctx, v);
                    }
                    return Ty::Unknown;
                }
                Resolved::Missing => None,
            },
            _ => None,
        };
        let Some((fm, fd)) = found else {
            self.err("E0253", q.span, format!("no flow `{}`", q.text()));
            for (_, v) in &run.args {
                self.type_of(ctx, v);
            }
            return Ty::Unknown;
        };
        for (n, v) in &run.args {
            match fd.inputs.iter().find(|i| i.name.name == n.name) {
                Some(i) => {
                    let t = self.input_type(fm, i, true);
                    self.check_given(ctx, v, &t);
                }
                None => {
                    let names = fd
                        .inputs
                        .iter()
                        .map(|i| i.name.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.err(
                        "E0253",
                        n.span,
                        format!("`{}` has no input `{}`", q.text(), n.name),
                    )
                    .notes
                    .push(format!("inputs: {names}"));
                    self.type_of(ctx, v);
                }
            }
        }
        // Inputs not given explicitly are passed by name.
        for i in &fd.inputs {
            if run.args.iter().any(|(n, _)| n.name == i.name.name) {
                continue;
            }
            let want = self.input_type(fm, i, true);
            match ctx.lookup(&i.name.name).cloned() {
                Some(v) => {
                    if !assignable(&want, &v.ty) {
                        let (a, b) = (self.show(&want), self.show(&v.ty));
                        self.err(
                            "E0250",
                            q.span,
                            format!(
                                "`{}` needs `{}` as {a}, but here it is {b}",
                                q.text(),
                                i.name.name
                            ),
                        );
                    }
                }
                None => {
                    self.err("E0253", q.span, format!("`{}` needs an input `{}`", q.text(), i.name.name))
                        .notes
                        .push(format!("pass it with `with {}: <value>`; inputs with the same name as a value here are passed automatically", i.name.name));
                }
            }
        }
        ctx.calls.push((fm, fd.name.name.clone()));
        match &fd.gives {
            Some(g) if fd.gives_optional => Ty::Opt(Box::new(self.resolve_type(fm, g, true))),
            Some(g) => self.resolve_type(fm, g, true),
            None => Ty::Nothing,
        }
    }

    // ----- expressions -----

    /// Check `e` against an expected type. Untyped records and lists take
    /// their type from here; a bare name can stand for an answer of a choice.
    fn check_expr(&mut self, ctx: &mut FlowCtx, e: &'a Expr, expected: &Ty) {
        let target = match expected {
            Ty::Opt(inner) if !matches!(e.kind, ExprKind::Missing) => inner.as_ref().clone(),
            t => t.clone(),
        };
        match (&e.kind, &target) {
            (ExprKind::Record { ty: None, fields }, Ty::Record(idx)) => {
                self.check_record_fields(ctx, e, fields, *idx, false);
                self.note(e, &target);
            }
            // `{ kind: ask, name: "x" }`: the option given as a field, as
            // in JSON.
            (ExprKind::Record { ty: None, fields }, Ty::Choice(c)) if self.is_variant(*c) => {
                self.note(e, &target);
                let name = self.choices[*c].name.clone();
                let kind = fields.iter().find(|(k, _)| k.name == "kind");
                let opt = match kind.map(|(_, v)| &v.kind) {
                    Some(ExprKind::Var(o) | ExprKind::Str(o)) => Some(o.clone()),
                    _ => None,
                };
                let decl_fields = opt.as_ref().and_then(|o| self.option_fields(*c, o));
                match (opt, decl_fields) {
                    (Some(o), Some(decl_fields)) => {
                        let rest: Vec<&'a (Ident, Expr)> =
                            fields.iter().filter(|(k, _)| k.name != "kind").collect();
                        let owner = format!("{name}.{}", label_text(&o));
                        self.check_field_list(ctx, e, &rest, &decl_fields, &owner, false);
                    }
                    (Some(o), None) => {
                        let span = kind.unwrap().1.span;
                        self.no_option(*c, &o, span);
                        for (k, v) in fields {
                            if k.name != "kind" {
                                self.type_of(ctx, v);
                            }
                        }
                    }
                    (None, _) => {
                        self.err(
                            "E0250",
                            e.span,
                            format!("a value of `{name}` says which option it is: write `{name}.<option> {{ ... }}`"),
                        );
                        for (_, v) in fields {
                            self.type_of(ctx, v);
                        }
                    }
                }
            }
            (ExprKind::List(items), Ty::List(inner)) => {
                for it in items {
                    self.check_expr(ctx, it, inner);
                }
                self.note(e, &target);
            }
            // Quoted text with the spelling of an answer is that answer.
            (ExprKind::Str(text), Ty::Choice(c)) if self.choices[*c].options.contains(text) => {
                self.bare_option(ctx, e, *c, text);
                self.note(e, &target);
            }
            // Any other quoted text is not an answer.
            (ExprKind::Str(text), Ty::Choice(_)) => {
                self.note(e, &target);
                let shown = self.show(&target);
                let written = crate::trace::quote(text);
                self.err(
                    "E0261",
                    e.span,
                    format!("`{written}` is not one of the answers ({shown})"),
                );
            }
            (ExprKind::Var(name), Ty::Choice(c)) if ctx.lookup(name).is_none() => {
                self.note(e, &target);
                if self.choices[*c].options.contains(name) {
                    self.bare_option(ctx, e, *c, name);
                } else {
                    let shown = self.show(&target);
                    self.err(
                        "E0261",
                        e.span,
                        format!("`{name}` is not one of the answers ({shown})"),
                    );
                }
            }
            _ => {
                let actual = self.type_of(ctx, e);
                if !assignable(expected, &actual) {
                    let (a, b) = (self.show(expected), self.show(&actual));
                    let text_for_answer = matches!(actual, Ty::Text)
                        && matches!(target, Ty::Choice(c) if !self.is_variant(c));
                    let d = self.err("E0250", e.span, format!("expected {a}, found {b}"));
                    if let Ty::Opt(inner) = &actual
                        && assignable(expected, inner)
                    {
                        d.notes.push(
                            "the value may be missing; check it with `is not missing` first".into(),
                        );
                    }
                    if text_for_answer {
                        d.notes.push(
                            "only quoted text spelled like an answer is that answer; pick the answer for a text with `when`".into(),
                        );
                    }
                }
            }
        }
    }

    /// An answer written bare (`done`) where a value of a choice with
    /// fields is made: it is written with its type (`node.done`), since
    /// such a value is a record. Comparing with one (`n is done`) is fine.
    fn bare_option(&mut self, ctx: &FlowCtx, e: &Expr, c: usize, label: &str) {
        if ctx.comparing || !self.is_variant(c) {
            return;
        }
        let name = self.choices[c].name.clone();
        let has_fields = self.option_fields(c, label).is_some_and(|f| !f.is_empty());
        let how = if has_fields {
            format!("`{name}.{label} {{ ... }}` with its fields")
        } else {
            format!("`{name}.{label}`")
        };
        self.err(
            "E0250",
            e.span,
            format!("a value of `{name}` is written with its type: {how}"),
        )
        .notes
        .push(format!(
            "the options of `{name}` carry fields, so its values are records; a bare answer is only for comparing, as in `when x is {label}:`"
        ));
    }

    /// Check a value given to a flow: an argument of `run` or an input of a
    /// test. It takes the shape of the input's type when the flow starts
    /// (core.md §5.6), so there a record written out, `{ apple: 3 }` or a
    /// block of `key: value` lines, can stand for a table.
    fn check_given(&mut self, ctx: &mut FlowCtx, e: &'a Expr, expected: &Ty) {
        let target = match expected {
            Ty::Opt(inner) if !matches!(e.kind, ExprKind::Missing) => inner.as_ref().clone(),
            t => t.clone(),
        };
        match (&e.kind, &target) {
            (ExprKind::Record { ty: None, fields }, Ty::Table(inner)) => {
                for (_, v) in fields {
                    self.check_given(ctx, v, inner);
                }
                self.note(e, &target);
            }
            (ExprKind::Record { ty: None, fields }, Ty::Record(idx)) => {
                self.check_record_fields(ctx, e, fields, *idx, true);
                self.note(e, &target);
            }
            (ExprKind::List(items), Ty::List(inner)) => {
                for it in items {
                    self.check_given(ctx, it, inner);
                }
                self.note(e, &target);
            }
            _ => self.check_expr(ctx, e, expected),
        }
    }

    /// The fields of a record written out, against its type. `given`: the
    /// record is given to a flow (see `check_given`).
    fn check_record_fields(
        &mut self,
        ctx: &mut FlowCtx,
        e: &Expr,
        fields: &'a [(Ident, Expr)],
        idx: usize,
        given: bool,
    ) {
        let decl_fields = self.record_fields(idx);
        let rname = self.records[idx].decl.name.name.clone();
        self.check_fields(ctx, e, fields, &decl_fields, &rname, given);
    }

    /// The fields of a record written out against the fields of its type
    /// (a record's, or an option's: `node.ask`).
    fn check_fields(
        &mut self,
        ctx: &mut FlowCtx,
        e: &Expr,
        fields: &'a [(Ident, Expr)],
        decl_fields: &[(String, Ty, bool)],
        rname: &str,
        given: bool,
    ) {
        let fields: Vec<&'a (Ident, Expr)> = fields.iter().collect();
        self.check_field_list(ctx, e, &fields, decl_fields, rname, given);
    }

    fn check_field_list(
        &mut self,
        ctx: &mut FlowCtx,
        e: &Expr,
        fields: &[&'a (Ident, Expr)],
        decl_fields: &[(String, Ty, bool)],
        rname: &str,
        given: bool,
    ) {
        let mut seen = HashSet::new();
        for (k, v) in fields.iter().map(|f| (&f.0, &f.1)) {
            match decl_fields.iter().find(|(n, _, _)| *n == k.name) {
                Some((_, fty, _)) => {
                    let fty = fty.clone();
                    if given {
                        self.check_given(ctx, v, &fty);
                    } else {
                        self.check_expr(ctx, v, &fty);
                    }
                }
                None => {
                    let names = decl_fields
                        .iter()
                        .map(|(n, _, _)| n.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.err(
                        "E0252",
                        k.span,
                        format!("{rname} has no field `{}`", k.name),
                    )
                    .notes
                    .push(format!("fields: {names}"));
                    self.type_of(ctx, v);
                }
            }
            if !seen.insert(k.name.clone()) {
                self.err("E0252", k.span, format!("field `{}` is set twice", k.name));
            }
        }
        let missing: Vec<&str> = decl_fields
            .iter()
            .filter(|(n, _, opt)| !opt && !seen.contains(n))
            .map(|(n, _, _)| n.as_str())
            .collect();
        if !missing.is_empty() {
            let list = missing
                .iter()
                .map(|n| format!("`{n}`"))
                .collect::<Vec<_>>()
                .join(", ");
            self.err("E0252", e.span, format!("{rname} is missing {list}"));
        }
    }

    /// The type of `e`, kept for lowering ([`Types`]).
    fn type_of(&mut self, ctx: &mut FlowCtx, e: &'a Expr) -> Ty {
        let t = self.type_of_here(ctx, e);
        if !self.record {
            return t;
        }
        let id = match (&e.kind, &t) {
            (ExprKind::Record { ty: None, fields }, Ty::Unknown) => self.structural(fields),
            _ => self.type_id(&t),
        };
        self.types.set_expr(e, id);
        t
    }

    /// Keeps `t` as the type of `e`: the type it is checked against, for a
    /// value written out (a record, a list, an answer).
    fn note(&mut self, e: &Expr, t: &Ty) {
        if !self.record {
            return;
        }
        let id = self.type_id(t);
        self.types.set_expr(e, id);
    }

    /// The structural type of a record written without a type and without
    /// a type from context (spec/typed.md §2.3): its fields, each at the
    /// type of its value.
    fn structural(&mut self, fields: &[(Ident, Expr)]) -> TypeId {
        let mut out: Vec<(String, TypeId)> = Vec::with_capacity(fields.len());
        for (k, v) in fields {
            let t = match self.types.expr(v) {
                Some(t) => t,
                None => self.types.dyn_type(),
            };
            out.push((k.name.clone(), t));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        self.types.intern(Type::Structural(out.into()))
    }

    /// The [`TypeId`] of a checker's type.
    fn type_id(&mut self, t: &Ty) -> TypeId {
        // The most common types, without hashing them.
        let leaf = match t {
            Ty::Text => Some(0),
            Ty::Num => Some(1),
            Ty::Int => Some(2),
            Ty::Bool => Some(3),
            Ty::Null => Some(4),
            Ty::Nothing => Some(5),
            Ty::Unknown => Some(6),
            _ => None,
        };
        if let Some(i) = leaf
            && let Some(id) = self.leaf_ids[i]
        {
            return id;
        }
        if let Ty::Choice(c) = t
            && let Some(&id) = self.choice_ids.get(c)
        {
            return id;
        }
        let id = self.type_id_new(t);
        if let Some(i) = leaf {
            self.leaf_ids[i] = Some(id);
        }
        if let Ty::Choice(c) = t {
            self.choice_ids.insert(*c, id);
            // Kept after the choice: an option may hold the choice again.
            if self.is_variant(*c) && !self.types.has_variant(id) {
                self.variant_options(*c, id);
            }
        }
        id
    }

    /// Keeps the fields of each option of the choice with fields `c`
    /// (`TypeId` `id`), for layouts (spec/typed.md §3.7).
    fn variant_options(&mut self, c: usize, id: TypeId) {
        // Marked first, so that an option holding the choice stops here.
        self.types.set_variant(id, vec![]);
        let mut options = vec![];
        for o in self.choices[c].options.clone() {
            let fields = self.option_fields(c, &o).unwrap_or_default();
            let fields = fields
                .iter()
                .map(|(n, t, opt)| (n.clone(), self.type_id(t), *opt))
                .collect::<Vec<_>>();
            options.push((o, fields.into()));
        }
        self.types.set_variant(id, options);
    }

    fn type_id_new(&mut self, t: &Ty) -> TypeId {
        let t = match t {
            Ty::Text => Type::Text,
            Ty::Num => Type::Number,
            Ty::Int => Type::Integer,
            Ty::Bool => Type::YesNo,
            Ty::Null => Type::Missing,
            Ty::Nothing => Type::Nothing,
            Ty::Unknown => Type::Dyn,
            Ty::List(i) => Type::List(self.type_id(i)),
            Ty::Table(i) => Type::Table(self.type_id(i)),
            Ty::Opt(i) => Type::Optional(self.type_id(i)),
            Ty::Record(idx) => return self.record_id(*idx),
            Ty::Choice(c) => {
                let ch = &self.choices[*c];
                let decl = ch.decl.map(|(m, d)| {
                    let at = self.p.modules[m]
                        .ast
                        .decls
                        .iter()
                        .position(|x| matches!(x, Decl::Choice(c) if std::ptr::eq(c, d)))
                        .unwrap_or(usize::MAX);
                    (m, at)
                });
                Type::Choice {
                    decl,
                    options: ch.options.clone().into(),
                }
            }
        };
        self.types.intern(t)
    }

    /// The [`TypeId`] of record type `idx`, with its fields.
    fn record_id(&mut self, idx: usize) -> TypeId {
        if let Some(&id) = self.record_ids.get(&idx) {
            return id;
        }
        let RecordInfo { module, decl } = self.records[idx];
        let at = self.p.modules[module]
            .ast
            .decls
            .iter()
            .position(|x| matches!(x, Decl::Record(r) if std::ptr::eq(r, decl)))
            .unwrap_or(usize::MAX);
        let id = self.types.intern(Type::Record { module, decl: at });
        // Kept before its fields: a field may hold the record again.
        self.record_ids.insert(idx, id);
        let fields = self.record_fields(idx);
        let fields = fields
            .iter()
            .map(|(n, t, opt)| (n.clone(), self.type_id(t), *opt))
            .collect();
        self.types.set_fields(id, fields);
        id
    }

    fn type_of_here(&mut self, ctx: &mut FlowCtx, e: &'a Expr) -> Ty {
        match &e.kind {
            ExprKind::Int(_) => Ty::Int,
            ExprKind::Float(_) => Ty::Num,
            ExprKind::Str(_) => Ty::Text,
            ExprKind::Bool(_) => Ty::Bool,
            ExprKind::Missing => Ty::Null,
            ExprKind::Var(name) => match ctx.lookup(name) {
                Some(v) => {
                    let t = v.ty.clone();
                    narrow(ctx, e, t)
                }
                None => {
                    let partial = ctx.partial.contains(name);
                    let d = self.err("E0240", e.span, format!("unknown name `{name}`"));
                    if partial {
                        d.notes.push(format!(
                            "`{name}` is made in some of the branches above, but not in every one that goes on to here; make it in each of them, or before the branches"
                        ));
                    }
                    if builtin_fn(name) {
                        d.notes.push(format!(
                            "`{name}` is a built-in; call it like `{name}(...)`"
                        ));
                    }
                    let owner = self
                        .choices
                        .iter()
                        .enumerate()
                        .find(|(c, ch)| ch.options.contains(name) && self.is_variant(*c))
                        .map(|(_, ch)| ch.name.clone());
                    if let Some(owner) = owner {
                        self.diags.last_mut().unwrap().notes.push(format!(
                            "`{name}` is an option of `{owner}`; a value of it is written `{owner}.{name}`"
                        ));
                    }
                    Ty::Unknown
                }
            },
            ExprKind::Field(base, field) => {
                if let Some(t) = self.option_value(ctx, e, base, field) {
                    return t;
                }
                let bt = match self.type_of(ctx, base) {
                    Ty::Opt(inner) => {
                        let path = expr_text(base);
                        self.warn("W0280", base.span, "this value may be missing")
                            .notes
                            .push(format!(
                                "check `{path} is not missing` before reading `.{}`",
                                field.name
                            ));
                        *inner
                    }
                    t => t,
                };
                let ft = match &bt {
                    Ty::Record(idx) => {
                        let fields = self.record_fields(*idx);
                        match fields.iter().find(|(n, _, _)| *n == field.name) {
                            Some((_, t, _)) => t.clone(),
                            None => {
                                let rname = self.records[*idx].decl.name.name.clone();
                                let names = fields
                                    .iter()
                                    .map(|(n, _, _)| n.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                self.err(
                                    "E0251",
                                    field.span,
                                    format!("{rname} has no field `{}`", field.name),
                                )
                                .notes
                                .push(format!("fields: {names}"));
                                Ty::Unknown
                            }
                        }
                    }
                    Ty::Choice(c) if self.is_variant(*c) => {
                        self.variant_field(ctx, base, *c, field)
                    }
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        let shown = self.show(other);
                        self.err("E0251", field.span, format!("{shown} has no fields"));
                        Ty::Unknown
                    }
                };
                narrow(ctx, e, ft)
            }
            // Items of a list are numbered from 1, the same as
            // `item(list, i)`. A table gives the value of a key, or
            // `missing`.
            ExprKind::Index(base, idx) => match self.type_of(ctx, base) {
                Ty::Table(t) => {
                    self.check_expr(ctx, idx, &Ty::Text);
                    match *t {
                        t @ Ty::Opt(_) => t,
                        t => Ty::Opt(Box::new(t)),
                    }
                }
                Ty::List(t) => {
                    self.check_expr(ctx, idx, &Ty::Int);
                    *t
                }
                Ty::Unknown => {
                    self.type_of(ctx, idx);
                    Ty::Unknown
                }
                other => {
                    self.check_expr(ctx, idx, &Ty::Int);
                    let shown = self.show(&other);
                    self.err(
                        "E0250",
                        base.span,
                        format!("only lists have numbered items and only tables have keys, found {shown}"),
                    );
                    Ty::Unknown
                }
            },
            ExprKind::NewTable(t) => Ty::Table(Box::new(self.resolve_type(ctx.m, t, false))),
            ExprKind::Has(table, key) => {
                match self.type_of(ctx, table) {
                    Ty::Table(_) => self.check_expr(ctx, key, &Ty::Text),
                    Ty::Unknown => {
                        self.type_of(ctx, key);
                    }
                    other => {
                        let shown = self.show(&other);
                        let d = self.err(
                            "E0256",
                            table.span,
                            format!("`has` needs a table, found {shown}"),
                        );
                        if matches!(other, Ty::List(_)) {
                            d.notes.push(format!(
                                "to look for a value in a list, write `<value> is one of {}`",
                                arg_text(table)
                            ));
                        }
                        self.type_of(ctx, key);
                    }
                }
                Ty::Bool
            }
            ExprKind::Call(callee, args) => self.type_of_call(ctx, e, callee, args),
            ExprKind::Run(run) => self.check_run(ctx, run),
            ExprKind::Unary(op, inner) => {
                let t = self.type_of(ctx, inner);
                match op {
                    UnOp::Not => {
                        if !matches!(t, Ty::Bool | Ty::Unknown) {
                            let shown = self.show(&t);
                            self.err(
                                "E0250",
                                inner.span,
                                format!("`not` needs yes/no, found {shown}"),
                            );
                        }
                        Ty::Bool
                    }
                    UnOp::Neg => {
                        if !t.is_numeric() {
                            let shown = self.show(&t);
                            self.err(
                                "E0250",
                                inner.span,
                                format!("`-` needs a number, found {shown}"),
                            );
                        }
                        if t == Ty::Int { Ty::Int } else { Ty::Num }
                    }
                }
            }
            ExprKind::Binary(op, l, r) => self.type_of_binary(ctx, *op, l, r),
            ExprKind::OneOf { value, items, .. } => {
                self.check_one_of(ctx, value, items);
                Ty::Bool
            }
            ExprKind::List(items) => {
                let mut elem = Ty::Unknown;
                for it in items {
                    let t = self.type_of(ctx, it);
                    if elem == Ty::Unknown {
                        elem = t;
                    } else if !assignable(&elem, &t) {
                        if assignable(&t, &elem) {
                            elem = t;
                        } else {
                            let (a, b) = (self.show(&elem), self.show(&t));
                            self.err(
                                "E0250",
                                it.span,
                                format!(
                                    "items of a list must have one type: expected {a}, found {b}"
                                ),
                            );
                        }
                    }
                }
                Ty::List(Box::new(elem))
            }
            ExprKind::Update(base, fields) => self.type_of_update(ctx, base, fields),
            ExprKind::Record {
                ty: Some(q),
                fields,
            } if self.variant_name(ctx.m, q).is_some() => {
                let (c, opt) = self.variant_name(ctx.m, q).unwrap();
                match self.option_fields(c, &opt) {
                    Some(decl_fields) => {
                        let name = format!("{}.{}", self.choices[c].name, label_text(&opt));
                        self.check_fields(ctx, e, fields, &decl_fields, &name, false);
                    }
                    None => {
                        self.no_option(c, &opt, q.parts.last().unwrap().span);
                        for (_, v) in fields {
                            self.type_of(ctx, v);
                        }
                    }
                }
                Ty::Choice(c)
            }
            ExprKind::Record {
                ty: Some(q),
                fields,
            } => match self.resolve_type_name(ctx.m, q) {
                Resolved::Found(TypeSym::Record(idx)) => {
                    self.check_record_fields(ctx, e, fields, idx, false);
                    Ty::Record(idx)
                }
                Resolved::Found(TypeSym::Choice(_)) => {
                    self.err(
                        "E0250",
                        q.span,
                        format!(
                            "`{}` is a set of answers, not a record with fields",
                            q.text()
                        ),
                    );
                    for (_, v) in fields {
                        self.type_of(ctx, v);
                    }
                    Ty::Unknown
                }
                found => {
                    if let Resolved::Ambiguous(where_) = found {
                        self.ambiguous_type(ctx.m, q, &where_);
                    } else {
                        self.err("E0211", q.span, format!("unknown type `{}`", q.text()))
                            .notes
                            .push(format!(
                                "declare it with `{} has:` and its fields",
                                q.text()
                            ));
                    }
                    for (_, v) in fields {
                        self.type_of(ctx, v);
                    }
                    Ty::Unknown
                }
            },
            ExprKind::Record { ty: None, fields } => {
                for (_, v) in fields {
                    self.type_of(ctx, v);
                }
                Ty::Unknown
            }
        }
    }

    /// `node.done`, or `node.ask` with every field optional: a value of an
    /// option of a choice with fields, written without `{ ... }`. `None`
    /// when `e` is not one (a field read, most of the time).
    fn option_value(
        &mut self,
        ctx: &mut FlowCtx,
        e: &Expr,
        base: &Expr,
        field: &Ident,
    ) -> Option<Ty> {
        let q = base.as_qual()?;
        if ctx.lookup(&q.parts[0].name).is_some() {
            return None;
        }
        let Resolved::Found(TypeSym::Choice(c)) = self.resolve_type_name(ctx.m, &q) else {
            return None;
        };
        if !self.is_variant(c) {
            return None;
        }
        match self.option_fields(c, &field.name) {
            None => self.no_option(c, &field.name, field.span),
            Some(fields) => {
                let missing: Vec<String> = fields
                    .iter()
                    .filter(|(_, _, opt)| !opt)
                    .map(|(n, _, _)| format!("`{n}`"))
                    .collect();
                if !missing.is_empty() {
                    let name = format!("{}.{}", self.choices[c].name, label_text(&field.name));
                    self.err(
                        "E0252",
                        e.span,
                        format!("{name} is missing {}", missing.join(", ")),
                    )
                    .notes
                    .push(format!(
                        "write its fields: `{name} {{ {}: ... }}`",
                        fields[0].0
                    ));
                }
            }
        }
        Some(Ty::Choice(c))
    }

    /// E0261: `opt` is not an option of the choice `c`.
    fn no_option(&mut self, c: usize, opt: &str, span: Span) {
        let name = self.choices[c].name.clone();
        let list = self.choices[c]
            .options
            .iter()
            .map(|o| label_text(o))
            .collect::<Vec<_>>()
            .join(", ");
        self.err(
            "E0261",
            span,
            format!(
                "`{}` is not one of the options of `{name}`",
                label_text(opt)
            ),
        )
        .notes
        .push(format!("options: {list}"));
    }

    /// The option `base` is known to hold here, from `when base is <option>:`.
    fn narrowed_option(&self, ctx: &FlowCtx, base: &Expr, c: usize) -> Option<String> {
        let path = base.as_path()?.join(".");
        ctx.narrowed
            .iter()
            .rev()
            .find(|(p, cc, _)| *p == path && *cc == c)
            .map(|(_, _, o)| o.clone())
    }

    /// `base.field` where `base` is a value of the choice with fields `c`.
    /// Its fields are known only where the option is (E0259).
    fn variant_field(&mut self, ctx: &FlowCtx, base: &Expr, c: usize, field: &Ident) -> Ty {
        let name = self.choices[c].name.clone();
        let narrowed = self.narrowed_option(ctx, base, c);
        if narrowed.is_none()
            && let Some(t) = self.shared_field(c, &field.name)
        {
            return t;
        }
        let Some(opt) = narrowed else {
            let path = expr_text(base);
            let d = self.err(
                "E0259",
                field.span,
                format!("`{path}` may be any option of `{name}`, so its fields are not known here"),
            );
            d.notes.push(format!(
                "read `.{}` inside `when {path} is <option>:` or after `if {path} is <option>`, where `{path}` is known to be that option",
                field.name
            ));
            d.notes.push(format!(
                "only a field that every option of `{name}` has, with the same type, can be read anywhere"
            ));
            if base.as_path().is_none() {
                d.notes.push(
                    "give the value a name first (`set x to ...`), then write `when x is <option>:`"
                        .into(),
                );
            }
            return Ty::Unknown;
        };
        let fields = self.option_fields(c, &opt).unwrap_or_default();
        match fields.iter().find(|(n, _, _)| *n == field.name) {
            Some((_, t, _)) => t.clone(),
            None => {
                let owner = format!("{name}.{}", label_text(&opt));
                let names = fields
                    .iter()
                    .map(|(n, _, _)| n.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let d = self.err(
                    "E0251",
                    field.span,
                    format!("{owner} has no field `{}`", field.name),
                );
                d.notes.push(if names.is_empty() {
                    format!("{owner} has no fields")
                } else {
                    format!("fields: {names}")
                });
                Ty::Unknown
            }
        }
    }

    /// `w with a: x, b: y` (advanced): a copy of a record with fields
    /// replaced. Only fields of its type can be given (E0247).
    fn type_of_update(
        &mut self,
        ctx: &mut FlowCtx,
        base: &'a Expr,
        fields: &'a [(Ident, Expr)],
    ) -> Ty {
        let bt = match self.type_of(ctx, base) {
            Ty::Opt(inner) => {
                let path = expr_text(base);
                self.warn("W0280", base.span, "this value may be missing")
                    .notes
                    .push(format!(
                        "check `{path} is not missing` before copying it with `with`"
                    ));
                *inner
            }
            t => t,
        };
        let (decl_fields, owner) = match &bt {
            Ty::Record(idx) => (
                self.record_fields(*idx),
                self.records[*idx].decl.name.name.clone(),
            ),
            Ty::Choice(c) if self.is_variant(*c) => {
                let name = self.choices[*c].name.clone();
                match self.narrowed_option(ctx, base, *c) {
                    Some(opt) => (
                        self.option_fields(*c, &opt).unwrap_or_default(),
                        format!("{name}.{}", label_text(&opt)),
                    ),
                    None => {
                        let path = expr_text(base);
                        self.err(
                            "E0259",
                            base.span,
                            format!("`{path}` may be any option of `{name}`, so its fields are not known here"),
                        )
                        .notes
                        .push(format!(
                            "copy it with `with` inside `when {path} is <option>:`, where `{path}` is known to be that option"
                        ));
                        for (_, v) in fields {
                            self.type_of(ctx, v);
                        }
                        return bt;
                    }
                }
            }
            Ty::Unknown => {
                for (_, v) in fields {
                    self.type_of(ctx, v);
                }
                return Ty::Unknown;
            }
            other => {
                let shown = self.show(other);
                self.err(
                    "E0247",
                    base.span,
                    format!("`with` makes a copy of a record with other values in some fields, but this is {shown}"),
                );
                for (_, v) in fields {
                    self.type_of(ctx, v);
                }
                return Ty::Unknown;
            }
        };
        let mut seen = HashSet::new();
        for (k, v) in fields {
            match decl_fields.iter().find(|(n, _, _)| *n == k.name) {
                Some((_, fty, _)) => {
                    let fty = fty.clone();
                    self.check_expr(ctx, v, &fty);
                }
                None => {
                    let names = decl_fields
                        .iter()
                        .map(|(n, _, _)| n.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let d = self.err(
                        "E0247",
                        k.span,
                        format!("{owner} has no field `{}`, so `with` cannot set it", k.name),
                    );
                    d.notes.push(format!("fields: {names}"));
                    d.notes.push("`with` only changes fields the type has; to make a record with other fields, write a new one".into());
                    self.type_of(ctx, v);
                }
            }
            if !seen.insert(k.name.clone()) {
                self.err("E0252", k.span, format!("field `{}` is set twice", k.name));
            }
        }
        bt
    }

    /// What a condition says about choices with fields when it is `yes`:
    /// `n is ask`, alone or joined with `and`. Each is a path, the choice
    /// and the option.
    fn variant_facts(&mut self, ctx: &FlowCtx, e: &Expr) -> Vec<(String, usize, String)> {
        match &e.kind {
            ExprKind::Binary(BinOp::And, l, r) => {
                let mut v = self.variant_facts(ctx, l);
                v.extend(self.variant_facts(ctx, r));
                v
            }
            ExprKind::Binary(BinOp::Eq, l, r) => self.variant_fact(ctx, l, r),
            ExprKind::Unary(UnOp::Not, inner) => self.variant_facts_when_no(ctx, inner),
            _ => vec![],
        }
    }

    /// What a condition says about choices with fields when it is `no`:
    /// `n is not ask`, alone or joined with `or`.
    fn variant_facts_when_no(&mut self, ctx: &FlowCtx, e: &Expr) -> Vec<(String, usize, String)> {
        match &e.kind {
            ExprKind::Binary(BinOp::Or, l, r) => {
                let mut v = self.variant_facts_when_no(ctx, l);
                v.extend(self.variant_facts_when_no(ctx, r));
                v
            }
            ExprKind::Binary(BinOp::Ne, l, r) => self.variant_fact(ctx, l, r),
            ExprKind::Unary(UnOp::Not, inner) => self.variant_facts(ctx, inner),
            _ => vec![],
        }
    }

    /// `l` holds the option `r` names, when `l` is a value of a choice with
    /// fields and `r` one of its options.
    fn variant_fact(&mut self, ctx: &FlowCtx, l: &Expr, r: &Expr) -> Vec<(String, usize, String)> {
        let (Some(path), ExprKind::Var(opt) | ExprKind::Str(opt)) = (l.as_path(), &r.kind) else {
            return vec![];
        };
        if matches!(r.kind, ExprKind::Var(_)) && ctx.lookup(opt).is_some() {
            return vec![];
        }
        let t = match self.path_ty(ctx, l) {
            Some(Ty::Opt(i)) => *i,
            Some(t) => t,
            None => return vec![],
        };
        match t {
            Ty::Choice(c) if self.is_variant(c) && self.choices[c].options.contains(opt) => {
                vec![(path.join("."), c, opt.clone())]
            }
            _ => vec![],
        }
    }

    /// The type of a name or a field of one, without reporting anything.
    fn path_ty(&mut self, ctx: &FlowCtx, e: &Expr) -> Option<Ty> {
        match &e.kind {
            ExprKind::Var(n) => ctx.lookup(n).map(|v| v.ty.clone()),
            ExprKind::Field(base, f) => {
                let bt = match self.path_ty(ctx, base)? {
                    Ty::Opt(i) => *i,
                    t => t,
                };
                let fields = match bt {
                    Ty::Record(idx) => self.record_fields(idx),
                    Ty::Choice(c) if self.is_variant(c) => match self.narrowed_option(ctx, base, c)
                    {
                        Some(opt) => self.option_fields(c, &opt)?,
                        None => return self.shared_field(c, &f.name),
                    },
                    _ => return None,
                };
                fields
                    .into_iter()
                    .find(|(n, _, _)| *n == f.name)
                    .map(|(_, t, _)| t)
            }
            _ => None,
        }
    }

    fn type_of_binary(&mut self, ctx: &mut FlowCtx, op: BinOp, l: &'a Expr, r: &'a Expr) -> Ty {
        match op {
            BinOp::And | BinOp::Or => {
                self.check_cond(ctx, l);
                let before = ctx.facts();
                // The right side of `and` is looked at only when the left
                // one is `yes`, and of `or` only when it is `no`.
                if op == BinOp::And {
                    let facts = self.variant_facts(ctx, l);
                    ctx.nonnull.extend(nonnull_facts(l));
                    ctx.narrowed.extend(facts);
                } else {
                    let facts = self.variant_facts_when_no(ctx, l);
                    ctx.nonnull.extend(missing_facts(l));
                    ctx.narrowed.extend(facts);
                }
                self.check_cond(ctx, r);
                ctx.restore(before);
                Ty::Bool
            }
            BinOp::Eq | BinOp::Ne => {
                let lt = self.type_of(ctx, l);
                if matches!(lt, Ty::Unknown | Ty::Null) {
                    self.type_of(ctx, r);
                } else if !matches!(r.kind, ExprKind::Missing) {
                    let lt = match lt {
                        Ty::Opt(i) => *i,
                        Ty::Int => Ty::Num,
                        t => t,
                    };
                    let was = std::mem::replace(&mut ctx.comparing, true);
                    self.check_expr(ctx, r, &lt);
                    ctx.comparing = was;
                }
                Ty::Bool
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let lt = self.type_of(ctx, l);
                let rt = self.type_of(ctx, r);
                self.numeric_operand(l, &lt, op);
                self.numeric_operand(r, &rt, op);
                Ty::Bool
            }
            BinOp::Add => {
                let lt = self.type_of(ctx, l);
                let rt = self.type_of(ctx, r);
                match (&lt, &rt) {
                    (Ty::Text, Ty::Text) => Ty::Text,
                    (Ty::List(a), Ty::List(b)) => {
                        if !assignable(a, b) && !assignable(b, a) {
                            let (x, y) = (self.show(&lt), self.show(&rt));
                            self.err("E0250", r.span, format!("cannot join {x} and {y}"));
                        }
                        if a.has_unknown() {
                            rt.clone()
                        } else {
                            lt.clone()
                        }
                    }
                    (Ty::Unknown, _) | (_, Ty::Unknown) => Ty::Unknown,
                    (Ty::Text, other) | (other, Ty::Text) => {
                        // Text joins only with text; numbers are turned into
                        // text explicitly, so `"1" + 1` never guesses.
                        let (x, y) = (self.show(&lt), self.show(&rt));
                        let bad = if lt == Ty::Text { r } else { l };
                        let missing = matches!(other, Ty::Opt(i) if **i == Ty::Text);
                        let d = self.err(
                            "E0250",
                            bad.span,
                            format!("`+` joins text with text or adds numbers, found {x} and {y}"),
                        );
                        if missing {
                            d.notes.push(
                                "the value may be missing; check it with `is not missing` first"
                                    .into(),
                            );
                        } else {
                            d.notes.push(format!(
                                "turn it into text first: `{} as text`",
                                arg_text(bad)
                            ));
                        }
                        Ty::Text
                    }
                    _ => {
                        self.numeric_operand(l, &lt, op);
                        self.numeric_operand(r, &rt, op);
                        arith_result(&lt, &rt)
                    }
                }
            }
            BinOp::Sub | BinOp::Mul | BinOp::Div => {
                let lt = self.type_of(ctx, l);
                let rt = self.type_of(ctx, r);
                self.numeric_operand(l, &lt, op);
                self.numeric_operand(r, &rt, op);
                if op == BinOp::Div {
                    Ty::Num
                } else {
                    arith_result(&lt, &rt)
                }
            }
        }
    }

    /// `x is one of a, b, c` compares `x` with each value, like `is`.
    /// `x is one of names`, with a single list, looks for `x` in the list.
    fn check_one_of(&mut self, ctx: &mut FlowCtx, value: &'a Expr, items: &'a [Expr]) {
        let shown = match self.type_of(ctx, value) {
            Ty::Opt(i) => *i,
            t => t,
        };
        let base = if shown == Ty::Int {
            Ty::Num
        } else {
            shown.clone()
        };
        // A bare name that is not a value here is an answer of a choice.
        let answer_name = |ctx: &FlowCtx, e: &Expr| matches!(&e.kind, ExprKind::Var(n) if ctx.lookup(n).is_none());
        if let [only] = items
            && !answer_name(ctx, only)
            && !matches!(base, Ty::List(_))
        {
            let t = self.type_of(ctx, only);
            if let Ty::List(inner) = &t {
                if !matches!(base, Ty::Unknown | Ty::Null)
                    && !assignable(&base, inner)
                    && !assignable(inner, &base)
                {
                    let (a, b) = (self.show(&shown), self.show(&t));
                    self.err("E0250", only.span, format!("cannot look for {a} in a {b}"));
                }
                return;
            }
            if !matches!(base, Ty::Unknown | Ty::Null) && !assignable(&base, &t) {
                let (a, b) = (self.show(&base), self.show(&t));
                self.err("E0250", only.span, format!("expected {a}, found {b}"));
            }
            return;
        }
        let was = std::mem::replace(&mut ctx.comparing, true);
        for it in items {
            if matches!(base, Ty::Unknown | Ty::Null) {
                if !answer_name(ctx, it) {
                    self.type_of(ctx, it);
                }
            } else {
                self.check_expr(ctx, it, &base);
            }
        }
        ctx.comparing = was;
    }

    fn numeric_operand(&mut self, e: &Expr, t: &Ty, op: BinOp) {
        match t {
            Ty::Opt(inner) if inner.is_numeric() => {
                let path = expr_text(e);
                self.warn("W0280", e.span, "this value may be missing")
                    .notes
                    .push(format!(
                        "`{}` fails when it is missing; check `{path} is not missing` first",
                        op_text(op)
                    ));
            }
            t if t.is_numeric() => {}
            t => {
                let shown = self.show(t);
                self.err(
                    "E0250",
                    e.span,
                    format!("`{}` needs numbers, found {shown}", op_text(op)),
                );
            }
        }
    }

    fn type_of_call(
        &mut self,
        ctx: &mut FlowCtx,
        e: &'a Expr,
        callee: &'a Expr,
        args: &'a [Expr],
    ) -> Ty {
        let name = match &callee.kind {
            ExprKind::Var(n) if builtin_fn(n) => n.as_str(),
            _ => {
                let shown = expr_text(callee);
                self.err("E0253", callee.span, format!("unknown function `{shown}`"))
                    .notes
                    .push(
                        "to run a flow, write `set result to run module.flow` on a line of its own; built-ins are written as phrases, like `count of x` (spec/core.md §5.8)"
                            .to_string(),
                    );
                for a in args {
                    self.type_of(ctx, a);
                }
                return Ty::Unknown;
            }
        };
        let want = builtin_arity(name);
        let fits = match name {
            "sort" => matches!(args.len(), 1 | 2),
            _ => args.len() == want,
        };
        if !fits {
            let want = match name {
                "sort" => "1 or 2".to_string(),
                _ => want.to_string(),
            };
            self.err(
                "E0253",
                e.span,
                format!("`{name}` takes {want} value(s), got {}", args.len()),
            );
            // After the list, `sum` and `sort` take field names.
            let values = match name {
                "sum" | "sort" => &args[..1.min(args.len())],
                _ => args,
            };
            for a in values {
                self.type_of(ctx, a);
            }
            return Ty::Unknown;
        }
        if let Some(t) = self.type_of_text_call(ctx, name, args) {
            return t;
        }
        if name == "count" {
            let t = self.type_of(ctx, &args[0]);
            if !matches!(t, Ty::List(_) | Ty::Text | Ty::Table(_) | Ty::Unknown) {
                let shown = self.show(&t);
                let note = self.field_note(name, &args[0], &t);
                self.err(
                    "E0250",
                    args[0].span,
                    format!("`count of` needs a list, text or a table, found {shown}"),
                )
                .notes
                .extend(note);
            }
            return Ty::Int;
        }
        if name == "keys" {
            let t = self.type_of(ctx, &args[0]);
            if !matches!(t, Ty::Table(_) | Ty::Unknown) {
                let shown = self.show(&t);
                let note = self.field_note(name, &args[0], &t);
                self.err(
                    "E0250",
                    args[0].span,
                    format!("`keys of` needs a table, found {shown}"),
                )
                .notes
                .extend(note);
            }
            return Ty::List(Box::new(Ty::Text));
        }
        // sum(list, field): the second value names a field of the list's items.
        let t = self.type_of(ctx, &args[0]);
        let field = match &args[1].kind {
            ExprKind::Var(f) | ExprKind::Str(f) => f.clone(),
            _ => {
                self.err(
                    "E0250",
                    args[1].span,
                    "`sum of` takes a field name, like `sum of amount in lines`",
                );
                return Ty::Num;
            }
        };
        match &t {
            Ty::List(inner) => {
                if let Ty::Record(idx) = inner.as_ref() {
                    let fields = self.record_fields(*idx);
                    match fields.iter().find(|(n, _, _)| *n == field) {
                        Some((_, ft, _)) if ft.is_numeric() => {}
                        Some((_, ft, _)) => {
                            let shown = self.show(ft);
                            self.err(
                                "E0250",
                                args[1].span,
                                format!("field `{field}` is {shown}, not a number"),
                            );
                        }
                        None => {
                            let rname = self.records[*idx].decl.name.name.clone();
                            self.err(
                                "E0251",
                                args[1].span,
                                format!("{rname} has no field `{field}`"),
                            );
                        }
                    }
                }
            }
            Ty::Unknown => {}
            other => {
                let shown = self.show(other);
                self.err(
                    "E0250",
                    args[0].span,
                    format!("`sum of` needs a list, found {shown}"),
                );
            }
        }
        Ty::Num
    }

    /// The text, list and file built-ins (advanced, spec §5.10). Returns
    /// `None` for `count` and `sum`, which have their own rules.
    fn type_of_text_call(&mut self, ctx: &mut FlowCtx, name: &str, args: &'a [Expr]) -> Option<Ty> {
        let text = Ty::Text;
        let list_of_text = Ty::List(Box::new(Ty::Text));
        Some(match name {
            "length" => {
                self.builtin_arg(ctx, name, &args[0], &text);
                Ty::Int
            }
            "characters" | "lines" => {
                self.builtin_arg(ctx, name, &args[0], &text);
                list_of_text
            }
            "trim" | "lower" | "upper" | "normalize" | "decompose" | "read_file" => {
                self.builtin_arg(ctx, name, &args[0], &text);
                Ty::Text
            }
            "is_letter" | "is_numeric" | "is_mark" => {
                self.builtin_arg(ctx, name, &args[0], &text);
                Ty::Bool
            }
            "character_of" => {
                self.builtin_arg(ctx, name, &args[0], &Ty::Int);
                Ty::Text
            }
            "part" => {
                let t = self.type_of(ctx, &args[0]);
                self.builtin_arg(ctx, name, &args[1], &Ty::Int);
                self.builtin_arg(ctx, name, &args[2], &Ty::Int);
                match t {
                    Ty::Text | Ty::List(_) | Ty::Unknown => t,
                    other => {
                        let shown = self.show(&other);
                        self.err(
                            "E0250",
                            args[0].span,
                            format!("`characters a to b of` needs text or a list, found {shown}"),
                        );
                        Ty::Unknown
                    }
                }
            }
            "first" | "last" => match self.type_of(ctx, &args[0]) {
                Ty::List(inner) => *inner,
                Ty::Unknown => Ty::Unknown,
                other => {
                    let shown = self.show(&other);
                    let note = self.field_note(name, &args[0], &other);
                    self.err(
                        "E0250",
                        args[0].span,
                        format!("`{}` needs a list, found {shown}", builtin_shown(name)),
                    )
                    .notes
                    .extend(note);
                    Ty::Unknown
                }
            },
            "starts_with" | "ends_with" | "contains" => {
                self.builtin_arg(ctx, name, &args[0], &text);
                self.builtin_arg(ctx, name, &args[1], &text);
                Ty::Bool
            }
            "split" => {
                self.builtin_arg(ctx, name, &args[0], &text);
                self.builtin_arg(ctx, name, &args[1], &text);
                list_of_text
            }
            "join" => {
                self.builtin_arg(ctx, name, &args[0], &list_of_text);
                self.builtin_arg(ctx, name, &args[1], &text);
                Ty::Text
            }
            "text_of" => {
                let t = self.type_of(ctx, &args[0]);
                match &t {
                    Ty::Text | Ty::Num | Ty::Int | Ty::Bool | Ty::Choice(_) | Ty::Unknown => {}
                    other => {
                        let shown = self.show(other);
                        let d = self.err(
                            "E0250",
                            args[0].span,
                            format!(
                                "`as text` needs text, a number, yes/no or an answer, found {shown}"
                            ),
                        );
                        if matches!(other, Ty::Opt(_) | Ty::Null) {
                            d.notes.push(
                                "the value may be missing; check it with `is not missing` first"
                                    .into(),
                            );
                        }
                    }
                }
                Ty::Text
            }
            "number_of" => {
                self.builtin_arg(ctx, name, &args[0], &text);
                Ty::Opt(Box::new(Ty::Num))
            }
            "integer_of" => {
                self.builtin_arg(ctx, name, &args[0], &text);
                Ty::Opt(Box::new(Ty::Int))
            }
            "div" | "rem" => {
                self.builtin_arg(ctx, name, &args[0], &Ty::Int);
                self.builtin_arg(ctx, name, &args[1], &Ty::Int);
                Ty::Int
            }
            "value_or" => match self.type_of(ctx, &args[0]) {
                Ty::Opt(inner) if !inner.has_unknown() => {
                    self.check_expr(ctx, &args[1], &inner);
                    *inner
                }
                Ty::Opt(_) | Ty::Null | Ty::Unknown => match self.type_of(ctx, &args[1]) {
                    Ty::Opt(inner) => *inner,
                    t => t,
                },
                t => {
                    self.check_expr(ctx, &args[1], &t);
                    t
                }
            },
            "sort" => self.type_of_sort(ctx, args),
            "item" => {
                let t = self.type_of(ctx, &args[0]);
                self.builtin_arg(ctx, name, &args[1], &Ty::Int);
                match t {
                    Ty::List(inner) => *inner,
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        let shown = self.show(&other);
                        self.err(
                            "E0250",
                            args[0].span,
                            format!("`item` needs a list, found {shown}"),
                        );
                        Ty::Unknown
                    }
                }
            }
            _ => return None,
        })
    }

    /// `sort(list)` for a list of text, numbers or integers, and
    /// `sort(list, field)` for a list of records, by a field of one of
    /// those types (advanced).
    fn type_of_sort(&mut self, ctx: &mut FlowCtx, args: &'a [Expr]) -> Ty {
        let t = self.type_of(ctx, &args[0]);
        let sortable = |t: &Ty| matches!(t, Ty::Text | Ty::Num | Ty::Int | Ty::Unknown);
        let inner = match &t {
            Ty::List(inner) => inner.as_ref().clone(),
            Ty::Unknown => return Ty::Unknown,
            other => {
                let shown = self.show(other);
                self.err(
                    "E0250",
                    args[0].span,
                    format!("`sorted` needs a list, found {shown}"),
                );
                return Ty::Unknown;
            }
        };
        let Some(field_arg) = args.get(1) else {
            if !sortable(&inner) {
                let shown = self.show(&inner);
                let d = self.err(
                    "E0250",
                    args[0].span,
                    format!(
                        "`sorted` puts text, numbers or integers in order, found a list of {shown}"
                    ),
                );
                if matches!(inner, Ty::Record(_)) {
                    d.notes.push(format!(
                        "sort records by one of their fields: `{} sorted by <field>`",
                        arg_text(&args[0])
                    ));
                }
            }
            return t;
        };
        let field = match &field_arg.kind {
            ExprKind::Var(f) | ExprKind::Str(f) => f.clone(),
            _ => {
                self.err(
                    "E0250",
                    field_arg.span,
                    "`sorted by` takes a field name, like `orders sorted by total`",
                );
                return t;
            }
        };
        match &inner {
            Ty::Record(idx) => {
                let fields = self.record_fields(*idx);
                match fields.iter().find(|(n, _, _)| *n == field) {
                    Some((_, ft, _)) if sortable(ft) => {}
                    Some((_, ft, _)) => {
                        let shown = self.show(ft);
                        self.err(
                            "E0250",
                            field_arg.span,
                            format!("`sorted by` orders by a field of text, numbers or integers, but `{field}` is {shown}"),
                        );
                    }
                    None => {
                        let rname = self.records[*idx].decl.name.name.clone();
                        self.err(
                            "E0251",
                            field_arg.span,
                            format!("{rname} has no field `{field}`"),
                        );
                    }
                }
            }
            Ty::Unknown => {}
            other => {
                let shown = self.show(other);
                self.err(
                    "E0250",
                    args[0].span,
                    format!("`sorted by` needs a list of records, found a list of {shown}"),
                );
            }
        }
        t
    }

    /// Check one value given to a built-in against the type it needs.
    fn builtin_arg(&mut self, ctx: &mut FlowCtx, name: &str, arg: &'a Expr, want: &Ty) {
        let got = self.type_of(ctx, arg);
        if assignable(want, &got) {
            return;
        }
        let (a, b) = (self.show(want), self.show(&got));
        let note = self.field_note(name, arg, &got);
        let d = self.err(
            "E0250",
            arg.span,
            format!("`{}` needs {a} here, found {b}", builtin_shown(name)),
        );
        if let Ty::Opt(inner) = &got
            && assignable(want, inner)
        {
            d.notes
                .push("the value may be missing; check it with `is not missing` first".into());
        } else if *want == Ty::Text && !matches!(got, Ty::List(_) | Ty::Record(_)) {
            d.notes.push(format!(
                "turn it into text with `{} as text`",
                arg_text(arg)
            ));
        }
        d.notes.extend(note);
    }

    /// A phrase of one value (`lines of order`) given a record that has a
    /// field of the same name: the note that says how to read that field.
    /// The phrase word always means the built-in (spec/core.md §5.8).
    fn field_note(&mut self, name: &str, arg: &Expr, got: &Ty) -> Option<String> {
        let Ty::Record(idx) = got else {
            return None;
        };
        if !matches!(
            name,
            "count" | "length" | "first" | "last" | "keys" | "lines" | "characters"
        ) {
            return None;
        }
        if !self.record_fields(*idx).iter().any(|(n, _, _)| n == name) {
            return None;
        }
        let a = arg_text(arg);
        Some(format!(
            "`{name} of` always means the built-in; to read the field `{name}` of `{a}`, write `{a}.{name}`"
        ))
    }

    // ----- tests -----

    /// Find a question referenced from a test of `flow` in module `m`:
    /// `q`, `module.q`, `flow.q`, or `module.flow.q`.
    fn find_step(&self, m: usize, flow: &str, q: &QualName) -> Option<(String, StepInfo)> {
        let in_flow = |mm: usize, f: &str, s: &str| -> Option<(String, StepInfo)> {
            let steps = self.steps.get(&(mm, f.to_string()))?;
            let mut found = steps.iter().find(|x| x.name == s)?.clone();
            // A name asked in branches that never both run: asked in a loop
            // if either one is.
            found.in_loop = steps.iter().any(|x| x.name == s && x.in_loop);
            Some((format!("{mm}.{f}.{s}"), found))
        };
        match q.parts.as_slice() {
            [s] => in_flow(m, flow, &s.name),
            [a, s] => {
                if let Resolved::Found(t) = self.resolve_module(m, &a.name) {
                    let hits: Vec<_> = self.flows[t]
                        .keys()
                        .filter_map(|f| in_flow(t, f, &s.name))
                        .collect();
                    if hits.len() == 1 {
                        return hits.into_iter().next();
                    }
                }
                in_flow(m, &a.name, &s.name)
            }
            [a, f, s] => match self.resolve_module(m, &a.name) {
                Resolved::Found(t) => in_flow(t, &f.name, &s.name),
                _ => None,
            },
            _ => None,
        }
    }

    /// The flow a `run` or `hand over to` names, without reporting problems
    /// (`check_run` does that).
    fn run_target(&self, m: usize, q: &QualName) -> Option<(usize, &'a FlowDecl)> {
        match q.parts.as_slice() {
            [f] => self.flows[m].get(&f.name).map(|d| (m, *d)),
            [module, f] => match self.resolve_module(m, &module.name) {
                Resolved::Found(t) => self.flows[t].get(&f.name).map(|d| (t, *d)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The questions on the paths through `stmts` that start with `acc`
    /// asked. A `when` on a question with one pretended answer follows only
    /// the branch it picks; `if` and loops follow every branch (spec §8).
    fn paths(
        &self,
        m: usize,
        f: &str,
        stmts: &'a [Stmt],
        acc: Asked,
        cx: &mut PathCx<'_, 'a>,
    ) -> Paths {
        let mut hit = Asked::new();
        let mut cur = acc;
        for s in stmts {
            let p = self.paths_stmt(m, f, s, cur, cx);
            hit.extend(p.hit);
            match p.through {
                Some(t) => cur = t,
                None => return Paths { through: None, hit },
            }
        }
        Paths {
            through: Some(cur),
            hit,
        }
    }

    /// Every question a run of `fd` may ask, through any ending.
    fn callee_asks(&self, fm: usize, fd: &'a FlowDecl, cx: &mut PathCx<'_, 'a>) -> Asked {
        let key = (fm, fd.name.name.clone());
        if !cx.visiting.insert(key.clone()) {
            return Asked::new();
        }
        let target = cx.target.take();
        let p = self.paths(fm, &fd.name.name, &fd.body, Asked::new(), cx);
        cx.target = target;
        cx.visiting.remove(&key);
        let mut all = p.hit;
        all.extend(p.through.unwrap_or_default());
        all
    }

    /// Questions asked by every `run` inside `e`.
    fn run_asks(&self, m: usize, e: &'a Expr, cx: &mut PathCx<'_, 'a>) -> Asked {
        let mut runs = vec![];
        expr_runs(e, &mut runs);
        let mut out = Asked::new();
        for r in runs {
            out.extend(self.one_run_asks(m, r, cx));
        }
        out
    }

    fn one_run_asks(&self, m: usize, r: &'a Run, cx: &mut PathCx<'_, 'a>) -> Asked {
        let mut out = Asked::new();
        for (_, a) in &r.args {
            out.extend(self.run_asks(m, a, cx));
        }
        if let Some((fm, fd)) = self.run_target(m, &r.target) {
            out.extend(self.callee_asks(fm, fd, cx));
        }
        out
    }

    fn paths_stmt(
        &self,
        m: usize,
        f: &str,
        s: &'a Stmt,
        mut cur: Asked,
        cx: &mut PathCx<'_, 'a>,
    ) -> Paths {
        // A flow run along the way asks its own questions, and may stop.
        let exprs: Vec<&'a Expr> = match s {
            Stmt::Ask(a) => a.about.iter().flatten().collect(),
            Stmt::Set { value, .. } | Stmt::Add { value, .. } | Stmt::Expr(value) => vec![value],
            Stmt::Finish { value, .. } => value.iter().collect(),
            Stmt::Stop { message, .. } => vec![message],
            Stmt::If { cond, .. } | Stmt::RepeatWhile { cond, .. } => vec![cond],
            Stmt::When(g) => vec![&g.subject],
            Stmt::ForEach { iter, .. } => vec![iter],
            Stmt::ForRange { from, to, .. } => vec![from, to],
            Stmt::SetEntry { key, value, .. } => vec![key, value],
            Stmt::Remove { key, .. } => vec![key],
            Stmt::HandOver { .. } | Stmt::Together { .. } => vec![],
        };
        let mut hit = Asked::new();
        for e in exprs {
            let asked = self.run_asks(m, e, cx);
            if !asked.is_empty() {
                cur.extend(asked);
                hit.extend(cur.iter().cloned());
            }
        }
        let ends = |hit: Asked| Paths { through: None, hit };
        match s {
            Stmt::Ask(a) => {
                cur.insert(format!("{m}.{f}.{}", a.name.name));
                Paths {
                    through: Some(cur),
                    hit,
                }
            }
            Stmt::Finish { .. } => {
                if cx.target.is_none() {
                    hit.extend(cur);
                }
                ends(hit)
            }
            Stmt::Stop { message, .. } => {
                let matches = match (&cx.target, &message.kind) {
                    (Some(want), ExprKind::Str(got)) => want == got,
                    _ => true,
                };
                if matches {
                    hit.extend(cur);
                }
                ends(hit)
            }
            Stmt::HandOver { run, .. } => {
                cur.extend(self.one_run_asks(m, run, cx));
                hit.extend(cur);
                ends(hit)
            }
            Stmt::If {
                then, otherwise, ..
            } => {
                let mut out = self.paths(m, f, then, cur.clone(), cx);
                let other = match otherwise {
                    Some(b) => self.paths(m, f, b, cur, cx),
                    None => Paths {
                        through: Some(cur),
                        hit: Asked::new(),
                    },
                };
                out.merge(other);
                out.hit.extend(hit);
                out
            }
            Stmt::When(g) => {
                let pretended = match g.subject.as_path().as_deref() {
                    Some([name]) => cx.answers.get(&format!("{m}.{f}.{name}")).copied(),
                    _ => None,
                };
                let mut out = match pretended {
                    Some(answer) => {
                        let picked = g
                            .arms
                            .iter()
                            .find(|arm| arm.values.iter().any(|v| same_answer(v, answer)));
                        match (picked, &g.otherwise) {
                            (Some(arm), _) => self.paths(m, f, &arm.body, cur, cx),
                            (None, Some(b)) => self.paths(m, f, b, cur, cx),
                            // No branch matches: the run ends with an error.
                            (None, None) => ends(Asked::new()),
                        }
                    }
                    None => {
                        let mut out = ends(Asked::new());
                        for arm in &g.arms {
                            let p = self.paths(m, f, &arm.body, cur.clone(), cx);
                            out.merge(p);
                        }
                        if let Some(b) = &g.otherwise {
                            let p = self.paths(m, f, b, cur, cx);
                            out.merge(p);
                        }
                        out
                    }
                };
                out.hit.extend(hit);
                out
            }
            Stmt::ForEach { body, .. }
            | Stmt::ForRange { body, .. }
            | Stmt::RepeatWhile { body, .. } => {
                // Any round may follow any other: start the second one with
                // what every earlier round could have asked.
                let once = self.paths(m, f, body, cur.clone(), cx);
                let mut rounds = cur;
                rounds.extend(once.hit);
                rounds.extend(once.through.unwrap_or_default());
                let again = self.paths(m, f, body, rounds.clone(), cx);
                hit.extend(again.hit);
                Paths {
                    through: Some(rounds),
                    hit,
                }
            }
            Stmt::Together { branches, .. } => {
                let mut out = self.paths(m, f, branches, cur, cx);
                out.hit.extend(hit);
                out
            }
            Stmt::Set { .. }
            | Stmt::Add { .. }
            | Stmt::SetEntry { .. }
            | Stmt::Remove { .. }
            | Stmt::Expr(_) => Paths {
                through: Some(cur),
                hit,
            },
        }
    }

    /// Returns the flow tested and whether the test runs offline.
    fn check_test(&mut self, m: usize, t: &'a TestDecl) -> Option<(String, bool)> {
        let flow: &'a FlowDecl = match &t.flow {
            Some(n) => match self.flows[m].get(&n.name) {
                Some(f) => f,
                None => {
                    self.err(
                        "E0296",
                        n.span,
                        format!("no flow `{}` in this file", n.name),
                    );
                    return None;
                }
            },
            None => {
                let all: Vec<&'a FlowDecl> = self.flows[m].values().copied().collect();
                match all.as_slice() {
                    [one] => one,
                    [] => {
                        self.err("E0296", t.span, "this file has no flow to test");
                        return None;
                    }
                    _ => {
                        self.err("E0296", t.span, "this file has several flows; say which one: `test \"...\" for <flow>:`");
                        return None;
                    }
                }
            }
        };
        let fname = flow.name.name.clone();
        let mut ctx = FlowCtx::new(m);
        // Values in a test are compared with what the flow gives and asks.
        ctx.comparing = true;

        let mut given = HashSet::new();
        for (n, v) in &t.inputs {
            match flow.inputs.iter().find(|i| i.name.name == n.name) {
                Some(i) => {
                    let ty = self.input_type(m, i, true);
                    self.check_given(&mut ctx, v, &ty);
                    given.insert(n.name.clone());
                }
                None => {
                    let names = flow
                        .inputs
                        .iter()
                        .map(|i| i.name.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.err(
                        "E0290",
                        n.span,
                        format!("`{fname}` has no input `{}`", n.name),
                    )
                    .notes
                    .push(format!("inputs: {names}"));
                }
            }
        }
        for i in &flow.inputs {
            if !given.contains(&i.name.name) {
                self.err(
                    "E0290",
                    t.span,
                    format!("test \"{}\" does not give input `{}`", t.name, i.name.name),
                );
            }
        }

        let mut pinned = HashSet::new();
        let mut answers: HashMap<String, &'a Expr> = HashMap::new();
        for pr in &t.pretends {
            match self.find_step(m, &fname, &pr.target) {
                Some((key, step)) => {
                    if !step.in_loop && pr.values.len() > 1 {
                        self.err(
                            "E0294",
                            pr.target.span,
                            format!(
                                "`{}` is asked once, so it takes one answer",
                                pr.target.text()
                            ),
                        );
                    }
                    for v in &pr.values {
                        // Quoted text stands for an answer outside the list,
                        // to test the `otherwise` that catches it.
                        if matches!(step.ty, Ty::Choice(_)) && matches!(v.kind, ExprKind::Str(_)) {
                            continue;
                        }
                        self.check_expr(&mut ctx, v, &step.ty);
                    }
                    // One answer to a question asked once picks a `when` branch.
                    if let [v] = pr.values.as_slice()
                        && !step.in_loop
                    {
                        answers.insert(key.clone(), v);
                    }
                    pinned.insert(key);
                }
                None => {
                    self.err(
                        "E0291",
                        pr.target.span,
                        format!("no question `{}` to pretend", pr.target.text()),
                    )
                    .notes
                    .push(
                        "write the `ask` name, or `module.name` for a question in another file"
                            .into(),
                    );
                }
            }
        }

        if let Some(r) = &t.expect_result {
            if matches!(t.expect, Some(Expect::Stop(_))) {
                self.err(
                    "E0297",
                    t.result_start.unwrap_or(r.span),
                    "a test that expects a stop has no result to check",
                )
                .notes
                .push("keep `expect stop: ...` or `expect result: ...`, not both".into());
            }
            match &flow.gives {
                Some(g) => {
                    let mut ty = self.resolve_type(m, g, true);
                    if flow.gives_optional {
                        ty = Ty::Opt(Box::new(ty));
                    }
                    self.check_expr(&mut ctx, r, &ty);
                }
                None if matches!(r.kind, ExprKind::Missing) => {}
                None => {
                    self.err(
                        "E0250",
                        r.span,
                        format!("`{fname}` gives nothing, so its result is `missing`"),
                    );
                }
            }
        }

        let offline = match &t.expect {
            None if t.expect_result.is_some() => {
                // Every question the flow may ask needs a `pretend`.
                let mut cx = PathCx {
                    answers: &answers,
                    target: None,
                    visiting: HashSet::from([(m, fname.clone())]),
                };
                let p = self.paths(m, &fname, &flow.body, Asked::new(), &mut cx);
                p.hit.iter().all(|k| pinned.contains(k))
            }
            None => {
                self.err(
                    "E0293",
                    t.span,
                    format!("test \"{}\" has no `expect` line", t.name),
                )
                .notes
                .push(
                    "add `expect steps: ...`, `expect result: ...` or `expect stop: \"...\"`"
                        .into(),
                );
                false
            }
            Some(Expect::Steps(steps)) => {
                let mut all_pinned = true;
                for q in steps {
                    match self.find_step(m, &fname, q) {
                        Some((key, _)) => all_pinned &= pinned.contains(&key),
                        None => {
                            self.err("E0292", q.span, format!("no question `{}`", q.text()));
                            all_pinned = false;
                        }
                    }
                }
                all_pinned
            }
            Some(Expect::Stop(e)) => {
                if !matches!(e.kind, ExprKind::Str(_)) {
                    self.err("E0295", e.span, "write the expected message in quotes");
                }
                // Only the questions on a path to this stop need a `pretend`.
                let mut cx = PathCx {
                    answers: &answers,
                    target: match &e.kind {
                        ExprKind::Str(want) => Some(want.clone()),
                        _ => None,
                    },
                    visiting: HashSet::from([(m, fname.clone())]),
                };
                let p = self.paths(m, &fname, &flow.body, Asked::new(), &mut cx);
                p.hit.iter().all(|k| pinned.contains(k))
            }
        };
        Some((fname, offline))
    }

    // ----- summary -----

    fn summaries(&self, tests: &HashMap<(usize, String), (usize, usize)>) -> Vec<FlowSummary> {
        let mut ai: HashSet<(usize, String)> = self
            .steps
            .iter()
            .filter(|(_, s)| !s.is_empty())
            .map(|(k, _)| k.clone())
            .collect();
        loop {
            let before = ai.len();
            for (k, callees) in &self.calls {
                if callees.iter().any(|c| ai.contains(c)) {
                    ai.insert(k.clone());
                }
            }
            if ai.len() == before {
                break;
            }
        }
        let mut out = vec![];
        for (m, module) in self.p.modules.iter().enumerate() {
            for d in &module.ast.decls {
                let Decl::Flow(f) = d else { continue };
                let key = (m, f.name.name.clone());
                let (n, off) = tests.get(&key).copied().unwrap_or((0, 0));
                out.push(FlowSummary {
                    module: module.rel.clone(),
                    name: f.name.name.clone(),
                    steps: self
                        .steps
                        .get(&key)
                        .map(|s| {
                            let mut names: Vec<String> = vec![];
                            for s in s {
                                if !names.contains(&s.name) {
                                    names.push(s.name.clone());
                                }
                            }
                            names
                        })
                        .unwrap_or_default(),
                    uses_ai: ai.contains(&key),
                    tests: n,
                    offline_tests: off,
                });
            }
        }
        out
    }
}

/// `name` changed: what was known about whether it (or a field of it) is
/// missing, and about which option it holds, is gone.
fn forget(ctx: &mut FlowCtx, name: &str) {
    let inside = format!("{name}.");
    ctx.nonnull.retain(|p| p != name && !p.starts_with(&inside));
    ctx.narrowed
        .retain(|(p, _, _)| p != name && !p.starts_with(&inside));
}

/// Entering a loop: a name the loop's body sets may be missing, or hold
/// another option, in the next round.
fn forget_set_in(ctx: &mut FlowCtx, body: &[Stmt]) {
    let mut names = vec![];
    set_names(body, &mut names);
    for n in names {
        forget(ctx, n);
    }
}

/// The names set anywhere in `stmts`.
fn set_names<'s>(stmts: &'s [Stmt], out: &mut Vec<&'s str>) {
    for s in stmts {
        match s {
            Stmt::Set { name, .. } => out.push(&name.name),
            Stmt::If {
                then, otherwise, ..
            } => {
                set_names(then, out);
                set_names(otherwise.as_deref().unwrap_or_default(), out);
            }
            Stmt::When(g) => {
                for arm in &g.arms {
                    set_names(&arm.body, out);
                }
                set_names(g.otherwise.as_deref().unwrap_or_default(), out);
            }
            Stmt::ForEach { body, .. }
            | Stmt::ForRange { body, .. }
            | Stmt::RepeatWhile { body, .. } => set_names(body, out),
            Stmt::Together { branches, .. } => set_names(branches, out),
            _ => {}
        }
    }
}

/// Strip "optional" from a path that was checked with `is not missing`.
fn narrow(ctx: &FlowCtx, e: &Expr, t: Ty) -> Ty {
    if let Ty::Opt(inner) = &t
        && let Some(p) = e.as_path()
        && ctx.nonnull.contains(&p.join("."))
    {
        return (**inner).clone();
    }
    t
}

fn builtin_type(name: &str) -> Option<Ty> {
    Some(match name {
        "text" => Ty::Text,
        "number" => Ty::Num,
        "integer" => Ty::Int,
        _ => return None,
    })
}

/// Built-in functions. `count` and `sum` are basic; the rest work with
/// text, lists and files (advanced, spec §5.10).
const BUILTIN_FNS: &[&str] = &[
    "count",
    "sum",
    "length",
    "characters",
    "part",
    "starts_with",
    "ends_with",
    "contains",
    "split",
    "lines",
    "join",
    "trim",
    "lower",
    "upper",
    "text_of",
    "number_of",
    "integer_of",
    "item",
    "first",
    "last",
    "read_file",
    "is_letter",
    "is_numeric",
    "is_mark",
    "normalize",
    "decompose",
    "character_of",
    "keys",
    "value_or",
    "sort",
    "div",
    "rem",
];

/// How a message names a built-in: by the words of its phrase.
fn builtin_shown(name: &str) -> &str {
    match name {
        "count" => "count of",
        "sum" => "sum of",
        "length" => "length of",
        "characters" => "characters of",
        "part" => "characters a to b of",
        "starts_with" => "starts with",
        "ends_with" => "ends with",
        "lines" => "lines of",
        "split" => "split by",
        "join" => "joined with",
        "trim" => "trimmed",
        "lower" => "lowercased",
        "upper" => "uppercased",
        "text_of" => "as text",
        "number_of" => "as number",
        "integer_of" => "as integer",
        "first" => "first of",
        "last" => "last of",
        "read_file" => "read file",
        "is_letter" => "is a letter",
        "is_numeric" => "is a digit",
        "is_mark" => "is a mark",
        "normalize" => "normalized",
        "decompose" => "decomposed",
        "character_of" => "character of",
        "keys" => "keys of",
        "value_or" => "otherwise",
        "sort" => "sorted",
        "rem" => "mod",
        other => other,
    }
}

fn builtin_fn(name: &str) -> bool {
    BUILTIN_FNS.contains(&name)
}

/// How many values a built-in takes.
fn builtin_arity(name: &str) -> usize {
    match name {
        "part" => 3,
        "sum" | "starts_with" | "ends_with" | "contains" | "split" | "join" | "item"
        | "value_or" | "div" | "rem" | "sort" => 2,
        _ => 1,
    }
}

fn short_of(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// ASCII form of a name for JSON and APIs: accents removed, `đ` -> `d`.
pub fn slug(name: &str) -> String {
    name.nfd()
        .filter(|c| !is_combining_mark(*c))
        .map(|c| match c {
            'đ' => 'd',
            'Đ' => 'D',
            c => c,
        })
        .collect()
}

fn arith_result(l: &Ty, r: &Ty) -> Ty {
    let strip = |t: &Ty| match t {
        Ty::Opt(i) => (**i).clone(),
        t => t.clone(),
    };
    if strip(l) == Ty::Int && strip(r) == Ty::Int {
        Ty::Int
    } else {
        Ty::Num
    }
}

/// Paths proven present by a condition when it is `yes`:
/// `a is not missing and b.c is not missing`.
fn nonnull_facts(e: &Expr) -> Vec<String> {
    match &e.kind {
        ExprKind::Binary(BinOp::And, l, r) => {
            let mut v = nonnull_facts(l);
            v.extend(nonnull_facts(r));
            v
        }
        ExprKind::Binary(BinOp::Ne, l, r) => compared_with_missing(l, r),
        ExprKind::Unary(UnOp::Not, inner) => missing_facts(inner),
        _ => vec![],
    }
}

/// Paths proven present by a condition when it is `no`:
/// `a is missing or b.c is missing`.
fn missing_facts(e: &Expr) -> Vec<String> {
    match &e.kind {
        ExprKind::Binary(BinOp::Or, l, r) => {
            let mut v = missing_facts(l);
            v.extend(missing_facts(r));
            v
        }
        ExprKind::Binary(BinOp::Eq, l, r) => compared_with_missing(l, r),
        ExprKind::Unary(UnOp::Not, inner) => nonnull_facts(inner),
        _ => vec![],
    }
}

/// The path compared with `missing` in `path is missing` or
/// `path is not missing`.
fn compared_with_missing(l: &Expr, r: &Expr) -> Vec<String> {
    match (&l.kind, &r.kind) {
        (_, ExprKind::Missing) => l.as_path().map(|p| vec![p.join(".")]).unwrap_or_default(),
        (ExprKind::Missing, _) => r.as_path().map(|p| vec![p.join(".")]).unwrap_or_default(),
        _ => vec![],
    }
}

/// Question keys, written `m.flow.step` like `find_step` writes them.
type Asked = HashSet<String>;

/// The questions a test may ask through part of a flow.
struct Paths {
    /// On paths that go on past this part; `None` if every path ends here.
    through: Option<Asked>,
    /// On paths that end here the way the test expects.
    hit: Asked,
}

impl Paths {
    fn merge(&mut self, other: Paths) {
        self.hit.extend(other.hit);
        self.through = match (self.through.take(), other.through) {
            (Some(mut a), Some(b)) => {
                a.extend(b);
                Some(a)
            }
            (a, b) => a.or(b),
        };
    }
}

struct PathCx<'c, 'a> {
    /// One pretended answer per question asked once.
    answers: &'c HashMap<String, &'a Expr>,
    /// The expected stop message; `None` counts every ending.
    target: Option<String>,
    /// Flows being walked, so a flow that runs itself ends.
    visiting: HashSet<(usize, String)>,
}

/// Whether a `when` value matches a pretended answer. Quoted text in a
/// `pretend` may also name an answer of a choice.
fn same_answer(when_value: &Expr, answer: &Expr) -> bool {
    // `node.ask { ... }` or `node.done`: the option is the last name.
    let option = match &answer.kind {
        ExprKind::Record { ty: Some(q), .. } if q.parts.len() > 1 => q.parts.last(),
        ExprKind::Field(_, o) => Some(o),
        _ => None,
    };
    if let Some(o) = option {
        return matches!(&when_value.kind, ExprKind::Var(a) | ExprKind::Str(a) if *a == o.name);
    }
    match (&when_value.kind, &answer.kind) {
        (ExprKind::Var(a), ExprKind::Str(b)) | (ExprKind::Str(a), ExprKind::Var(b)) => a == b,
        _ => literal_key(when_value) == literal_key(answer),
    }
}

/// Every `run` inside an expression.
fn expr_runs<'e>(e: &'e Expr, out: &mut Vec<&'e Run>) {
    match &e.kind {
        ExprKind::Run(r) => out.push(r),
        ExprKind::Field(b, _) | ExprKind::Unary(_, b) => expr_runs(b, out),
        ExprKind::Index(a, b) | ExprKind::Has(a, b) | ExprKind::Binary(_, a, b) => {
            expr_runs(a, out);
            expr_runs(b, out);
        }
        ExprKind::Call(f, args) => {
            expr_runs(f, out);
            args.iter().for_each(|a| expr_runs(a, out));
        }
        ExprKind::OneOf { value, items, .. } => {
            expr_runs(value, out);
            items.iter().for_each(|i| expr_runs(i, out));
        }
        ExprKind::List(items) => items.iter().for_each(|i| expr_runs(i, out)),
        ExprKind::Record { fields, .. } => fields.iter().for_each(|(_, v)| expr_runs(v, out)),
        ExprKind::Update(base, fields) => {
            expr_runs(base, out);
            fields.iter().for_each(|(_, v)| expr_runs(v, out));
        }
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::Missing
        | ExprKind::NewTable(_)
        | ExprKind::Var(_) => {}
    }
}

fn literal_key(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Str(s) => format!("{s:?}"),
        ExprKind::Int(n) => n.to_string(),
        ExprKind::Float(f) => f.to_string(),
        ExprKind::Bool(true) => "yes".into(),
        ExprKind::Bool(false) => "no".into(),
        ExprKind::Missing => "missing".into(),
        ExprKind::Var(n) => n.clone(),
        ExprKind::Unary(UnOp::Neg, i) => format!("-{}", literal_key(i)),
        _ => "?".into(),
    }
}

fn expr_text(e: &Expr) -> String {
    e.as_path()
        .map(|p| p.join("."))
        .unwrap_or_else(|| "value".into())
}

/// A value as it would be written in a suggestion: a name, a literal, or
/// `...` for anything longer.
fn arg_text(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Int(n) => n.to_string(),
        ExprKind::Float(f) => f.to_string(),
        ExprKind::Bool(b) => if *b { "yes" } else { "no" }.into(),
        _ => e
            .as_path()
            .map(|p| p.join("."))
            .unwrap_or_else(|| "...".into()),
    }
}

fn op_text(op: BinOp) -> &'static str {
    match op {
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::And => "and",
        BinOp::Or => "or",
        BinOp::Eq => "is",
        BinOp::Ne => "is not",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn slug_removes_vietnamese_accents() {
        assert_eq!(super::slug("chủ_đề"), "chu_de");
        assert_eq!(super::slug("Đơn_hàng"), "Don_hang");
    }
}
