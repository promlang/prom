//! The types the checker gives the rest of prom (spec/typed.md §2.1).
//!
//! The checker written in prom (`selfhost/checker.prom`, read by
//! `crate::prom_types`) works out a type for every expression it looks at; [`Types`] keeps them, so that lowering (`crate::runtime`) does
//! not infer types again:
//!
//! - a **type table**: every type met in the project, interned, so a
//!   [`TypeId`] is compared as a number;
//! - the type of each **expression**, by the address of its node (the trees
//!   of a project never move or change while the project lives; the shapes
//!   of the runtime are kept by address the same way);
//! - for each **record literal**, the type it is made as: the record, choice
//!   or table it is checked against (its *contextual* type), or, with none,
//!   its *structural* type ([`Type::Structural`]: exactly its fields);
//! - for each **flow**, the type of each variable (the join of every value
//!   it is given, [`Types::join`]) and the reads of a variable that may
//!   have no value there ([`FlowTypes::maybe_unset`]).
//!
//! Internal: nothing here is part of the language or of `stability.md`.

pub use crate::ast::Keys;
use crate::ast::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

/// A type of the [`Types`] table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct TypeId(pub u32);

/// A type. Records and choices are named by where they are declared: the
/// module and the number of the declaration in its file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    /// Not known statically: any value (the checker's `unknown`).
    Dyn,
    Integer,
    Number,
    YesNo,
    Text,
    /// `bytes` (spec/system.md §5): laid out as `Text` is.
    Bytes,
    /// The value `missing`.
    Missing,
    /// What a flow without `gives` returns.
    Nothing,
    List(TypeId),
    /// `table of X`, `table of X by integer` (spec/core.md §5.12).
    Table(TypeId, Keys),
    /// `T, optional`: a `T` or `missing`.
    Optional(TypeId),
    Record {
        module: usize,
        decl: usize,
    },
    /// A choice: declared (`decl`), or written inline (`one of a, b`).
    Choice {
        decl: Option<(usize, usize)>,
        options: Box<[String]>,
    },
    /// A record written without a type and without a contextual one:
    /// exactly its fields, sorted by name, each at the type of its value.
    Structural(Box<[(String, TypeId)]>),
    /// `outcome of X` (spec/system.md §6.2): a choice with fields, `done`
    /// with `value: X` or `failed` with `problem: system problem`; its
    /// options are in [`Types::variant`] as a declared choice's are.
    Outcome(TypeId),
    /// A built-in record: `system problem` (spec/system.md §6.2), `folder
    /// entry` or `file details` (§8.3); its fields are in [`Types::fields`]
    /// as a declared record's are.
    Builtin(Builtin),
}

/// The records built into prom (spec/system.md §6.2, §8.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Builtin {
    /// `system problem`.
    Problem,
    /// `folder entry`.
    Entry,
    /// `file details`.
    Details,
    /// `command` (spec/system.md §10.1): what `run command` and `start
    /// command` run.
    Command,
    /// `finished command`: how a program ended, and what it wrote.
    Finished,
}

impl Builtin {
    /// Its name, as a program writes it.
    pub fn name(self) -> &'static str {
        match self {
            Builtin::Problem => "system problem",
            Builtin::Entry => "folder entry",
            Builtin::Details => "file details",
            Builtin::Command => "command",
            Builtin::Finished => "finished command",
        }
    }
}

/// The options of `outcome of X`, in order.
pub const OUTCOME_OPTIONS: [&str; 2] = ["done", "failed"];

/// The kinds of a `system problem` (`problem kind`, spec/system.md §6.2),
/// in order.
pub const PROBLEM_KINDS: [&str; 15] = [
    "not found",
    "not allowed",
    "already exists",
    "not a folder",
    "is a folder",
    "not empty",
    "not valid",
    "timed out",
    "closed",
    "interrupted",
    "no room",
    "too large",
    "refused",
    "not available",
    "other",
];

/// The kinds of a `folder entry` and of `file details` (`entry kind`,
/// spec/system.md §8.3), in order.
pub const ENTRY_KINDS: [&str; 4] = ["file", "folder", "link", "other"];

/// What a command does with its standard output or error (`stream use`,
/// spec/system.md §10.1), in order.
pub const STREAM_USES: [&str; 3] = ["piped", "inherited", "discarded"];

/// A field of a declared record type: its name, type and whether it is
/// optional (its type is then `Optional`).
pub type FieldType = (String, TypeId, bool);

/// An option of a choice with fields: its name and its fields.
pub type VariantOption = (String, Box<[FieldType]>);

/// What is known of the variables of one flow.
#[derive(Debug, Default, PartialEq)]
pub struct FlowTypes {
    /// For each variable made by `set` or `ask`: the join of the types of
    /// every value it is given ([`Types::join`]). Inputs keep their declared
    /// type ([`FlowTypes::inputs`]); loop items are typed where they are
    /// read.
    pub vars: BTreeMap<String, TypeId>,
    /// The inputs, in order, at their declared types.
    pub inputs: Vec<(String, TypeId)>,
    /// What the flow gives: its declared type (`T, optional` for `gives T,
    /// optional`), or `nothing` for a flow without `gives`.
    pub gives: Option<TypeId>,
    /// The variables (`vars`) by number, for [`FlowTypes::surely_set_at`].
    made: HashMap<String, usize>,
    /// For each `run` (by address), the variables surely set where it
    /// runs: an input of the flow run that is given by name reads one
    /// (spec/typed.md §5.2).
    runs: HashMap<usize, Bits, BuildAddr>,
    /// The `add`, `set t[k] to` and `remove` lines (by address) whose list
    /// or table may have no value yet where they run.
    unset_targets: HashSet<usize, BuildAddr>,
    /// The reads of a variable (`ExprKind::Var`, by address) where it may
    /// have no value yet: there it reads as the answer spelled like its name
    /// (spec/ir.md §1), not as a value of its type.
    maybe_unset: HashSet<usize, BuildAddr>,
}

impl FlowTypes {
    /// Whether the read `e` of a variable may find it without a value.
    pub fn maybe_unset(&self, e: &Expr) -> bool {
        self.maybe_unset.contains(&addr(e))
    }

    /// How many reads may find their variable without a value.
    pub fn maybe_unset_count(&self) -> usize {
        self.maybe_unset.len()
    }

    /// Whether variable `name` surely has a value where `run` runs (an
    /// input or a name no line makes counts as set: it is not a variable
    /// that may be without a value).
    pub fn surely_set_at(&self, run: &Run, name: &str) -> bool {
        match (self.made.get(name), self.runs.get(&addr(run))) {
            (Some(&i), Some(set)) => set.contains(i),
            (Some(_), None) => false,
            (None, _) => true,
        }
    }

    /// Whether the list or table of `s` (`add`, `set t[k] to`, `remove`)
    /// may have no value where `s` runs.
    pub fn target_maybe_unset(&self, s: &Stmt) -> bool {
        self.unset_targets.contains(&addr(s))
    }

    /// The variables made in the flow (`set`, `ask`, `add`), by number.
    pub fn made_names(&self) -> Vec<&str> {
        let mut out: Vec<(&str, usize)> = self.made.iter().map(|(n, i)| (n.as_str(), *i)).collect();
        out.sort_unstable_by_key(|(_, i)| *i);
        out.into_iter().map(|(n, _)| n).collect()
    }

    /// The numbers of the variables surely set where `run` runs, `None`
    /// when nothing was noted there.
    pub fn set_at(&self, run: &Run) -> Option<Vec<usize>> {
        let bits = self.runs.get(&addr(run))?;
        Some((0..self.made.len()).filter(|&i| bits.contains(i)).collect())
    }

    /// The types of a flow from their parts (lowering written in prom,
    /// spec/typed.md §6.82): `made`, the variables by number; `runs`, the
    /// `run`s (by their node) and the numbers of the variables surely set
    /// at each; the lines and reads by their nodes.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn from_parts(
        vars: BTreeMap<String, TypeId>,
        inputs: Vec<(String, TypeId)>,
        gives: Option<TypeId>,
        made: Vec<String>,
        runs: Vec<(&Run, Vec<usize>)>,
        unset_targets: Vec<&Stmt>,
        maybe_unset: Vec<&Expr>,
    ) -> Option<FlowTypes> {
        let n = made.len();
        let mut bits_of = HashMap::default();
        for (r, set) in runs {
            let mut bits = Bits::new(n);
            for i in set {
                if i >= n {
                    return None;
                }
                bits.insert(i);
            }
            bits_of.insert(addr(r), bits);
        }
        let made: HashMap<String, usize> =
            made.into_iter().enumerate().map(|(i, k)| (k, i)).collect();
        if made.len() != n {
            return None;
        }
        Some(FlowTypes {
            vars,
            inputs,
            gives,
            made,
            runs: bits_of,
            unset_targets: unset_targets.into_iter().map(addr).collect(),
            maybe_unset: maybe_unset.into_iter().map(addr).collect(),
        })
    }
}

/// What `selfhost/lower.prom` made of a flow: its TIR, as the lowered
/// program's codec writes it, or why it left the flow to the Rust lowering
/// (spec/typed.md §6.87).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type PromTir = Result<Box<[u8]>, Box<str>>;

/// The types of a project (see the module documentation).
#[derive(Debug, Default)]
pub struct Types {
    table: Vec<Type>,
    at: HashMap<Type, TypeId>,
    exprs: HashMap<usize, TypeId, BuildAddr>,
    /// The fields of each declared record type met.
    fields: HashMap<TypeId, Box<[FieldType]>>,
    /// The options of each choice with fields met: the name of each, and
    /// its fields (none for an option without).
    variants: HashMap<TypeId, Box<[VariantOption]>>,
    /// The answer type of each `ask`, by the address of the statement.
    asks: HashMap<usize, TypeId, BuildAddr>,
    /// By the address of the flow's declaration.
    flows: HashMap<usize, FlowTypes, BuildAddr>,
    dyn_id: Option<TypeId>,
    /// The values (by their address) that are channels or tasks (spec/
    /// system.md §12): `dyn` values both, which `for each` and `wait for`
    /// go through differently.
    handles: HashMap<usize, Handle, BuildAddr>,
    /// The flows (by the address of their declaration) where the checker
    /// warned that a value that may be missing is used unchecked (W0280):
    /// there the types it worked out may not hold when the flow runs
    /// (spec/typed.md §2.7, §6.6).
    unsound: std::collections::HashSet<usize, BuildAddr>,
    /// The TIR `selfhost/lower.prom` made of each flow (by the address of
    /// its declaration), written (spec/tir-codec.md §7), or why it left
    /// the flow to the Rust lowering (spec/typed.md §6.87).
    #[cfg(not(target_arch = "wasm32"))]
    prom_tirs: HashMap<usize, PromTir, BuildAddr>,
}

/// What a `dyn` value of [`Types::handle`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    Channel,
    Task,
    /// `listen on a` (spec/system.md §13): `for each c in l:` accepts.
    Listener,
}

fn addr<T>(x: &T) -> usize {
    x as *const T as usize
}

impl Types {
    pub fn intern(&mut self, t: Type) -> TypeId {
        if let Some(&id) = self.at.get(&t) {
            return id;
        }
        let id = TypeId(self.table.len() as u32);
        self.table.push(t.clone());
        self.at.insert(t, id);
        id
    }

    /// `system problem` (spec/system.md §6.2), with its fields.
    pub fn problem(&mut self) -> TypeId {
        let id = self.intern(Type::Builtin(Builtin::Problem));
        if !self.has_fields(id) {
            let kinds = PROBLEM_KINDS.iter().map(|k| k.to_string()).collect();
            let kind = self.intern(Type::Choice {
                decl: None,
                options: kinds,
            });
            let text = self.intern(Type::Text);
            let int = self.intern(Type::Integer);
            let path = self.intern(Type::Optional(text));
            let code = self.intern(Type::Optional(int));
            self.set_fields(
                id,
                vec![
                    ("kind".into(), kind, false),
                    ("message".into(), text, false),
                    ("path".into(), path, true),
                    ("code".into(), code, true),
                ],
            );
        }
        id
    }

    /// `folder entry` or `file details` (spec/system.md §8.3), with its
    /// fields; `system problem` for [`Builtin::Problem`].
    pub fn builtin(&mut self, b: Builtin) -> TypeId {
        if b == Builtin::Problem {
            return self.problem();
        }
        let id = self.intern(Type::Builtin(b));
        if !self.has_fields(id) && matches!(b, Builtin::Command | Builtin::Finished) {
            let fields = self.command_fields(b);
            self.set_fields(id, fields);
        }
        if !self.has_fields(id) {
            let kinds = ENTRY_KINDS.iter().map(|k| k.to_string()).collect();
            let kind = self.intern(Type::Choice {
                decl: None,
                options: kinds,
            });
            let text = self.intern(Type::Text);
            let int = self.intern(Type::Integer);
            let yes_no = self.intern(Type::YesNo);
            let fields = match b {
                Builtin::Entry => vec![
                    ("name".into(), text, false),
                    ("kind".into(), kind, false),
                    ("size".into(), int, false),
                    ("modified".into(), int, false),
                ],
                _ => vec![
                    ("kind".into(), kind, false),
                    ("size".into(), int, false),
                    ("modified".into(), int, false),
                    ("private".into(), yes_no, false),
                ],
            };
            self.set_fields(id, fields);
        }
        id
    }

    /// The fields of `command` or `finished command` (spec/system.md
    /// §10.1), in the order the design lists them.
    fn command_fields(&mut self, b: Builtin) -> Vec<FieldType> {
        let text = self.intern(Type::Text);
        let int = self.intern(Type::Integer);
        let bytes = self.intern(Type::Bytes);
        if b == Builtin::Finished {
            let code = self.intern(Type::Optional(int));
            return vec![
                ("exit_code".into(), code, true),
                ("output".into(), bytes, false),
                ("errors".into(), bytes, false),
            ];
        }
        let uses = self.intern(Type::Choice {
            decl: None,
            options: STREAM_USES.iter().map(|k| k.to_string()).collect(),
        });
        let texts = self.intern(Type::List(text));
        let table = self.intern(Type::Table(text, crate::ast::Keys::Text));
        let opt = |t: &mut Types, x: TypeId| t.intern(Type::Optional(x));
        let arguments = opt(self, texts);
        let folder = opt(self, text);
        let environment = opt(self, table);
        let input = opt(self, bytes);
        let uses = opt(self, uses);
        vec![
            ("program".into(), text, false),
            ("arguments".into(), arguments, true),
            ("folder".into(), folder, true),
            ("environment".into(), environment, true),
            ("input".into(), input, true),
            ("output_to".into(), uses, true),
            ("errors_to".into(), uses, true),
        ]
    }

    /// `outcome of value` (spec/system.md §6.2), with its options.
    pub fn outcome(&mut self, value: TypeId) -> TypeId {
        let id = self.intern(Type::Outcome(value));
        if !self.has_variant(id) {
            let problem = self.problem();
            // The plain `outcome` of an operation that gives nothing (`try
            // write v to file p`): `done` has no field.
            let done = if matches!(self.get(value), Type::Nothing) {
                vec![]
            } else {
                vec![("value".into(), value, false)]
            };
            self.set_variant(
                id,
                vec![
                    (OUTCOME_OPTIONS[0].into(), done.into()),
                    (
                        OUTCOME_OPTIONS[1].into(),
                        vec![("problem".into(), problem, false)].into(),
                    ),
                ],
            );
        }
        id
    }

    /// The options of the choice `t` (declared, written inline, or an
    /// outcome), in order; `None` for any other type.
    pub fn options(&self, t: TypeId) -> Option<&[String]> {
        static OUTCOME: std::sync::OnceLock<[String; 2]> = std::sync::OnceLock::new();
        match self.get(t) {
            Type::Choice { options, .. } => Some(options),
            Type::Outcome(_) => Some(OUTCOME.get_or_init(|| OUTCOME_OPTIONS.map(String::from))),
            _ => None,
        }
    }

    /// The id of `t`, when the table has it.
    pub fn find(&self, t: &Type) -> Option<TypeId> {
        self.at.get(t).copied()
    }

    /// The type `id` stands for.
    pub fn get(&self, id: TypeId) -> &Type {
        &self.table[id.0 as usize]
    }

    pub fn dyn_type(&mut self) -> TypeId {
        if let Some(id) = self.dyn_id {
            return id;
        }
        let id = self.intern(Type::Dyn);
        self.dyn_id = Some(id);
        id
    }

    /// The type of expression `e`, when the checker looked at it.
    pub fn expr(&self, e: &Expr) -> Option<TypeId> {
        self.exprs.get(&addr(e)).copied()
    }

    /// Room for about `exprs` expressions, so the table is not grown again
    /// and again.
    pub fn reserve(&mut self, exprs: usize) {
        self.exprs.reserve(exprs);
    }

    pub fn set_expr(&mut self, e: &Expr, t: TypeId) {
        self.exprs.insert(addr(e), t);
    }

    /// Whether `e` is a channel or a task (spec/system.md §12).
    pub fn handle(&self, e: &Expr) -> Option<Handle> {
        self.handles.get(&addr(e)).copied()
    }

    pub fn set_handle(&mut self, e: &Expr, h: Handle) {
        self.handles.insert(addr(e), h);
    }

    /// How many expressions have a type.
    pub fn expr_count(&self) -> usize {
        self.exprs.len()
    }

    /// The answer type of `ask`.
    pub fn ask(&self, a: &AskStmt) -> Option<TypeId> {
        self.asks.get(&addr(a)).copied()
    }

    pub fn set_ask(&mut self, a: &AskStmt, t: TypeId) {
        self.asks.insert(addr(a), t);
    }

    /// Notes that the checker warned in `f` of a value that may be missing
    /// and is used unchecked (W0280).
    pub fn set_unsound(&mut self, f: &FlowDecl) {
        self.unsound.insert(addr(f));
    }

    /// Whether the checker warned in `f` of a value that may be missing and
    /// is used unchecked (W0280): its types may not hold when it runs.
    pub fn is_unsound(&self, f: &FlowDecl) -> bool {
        self.unsound.contains(&addr(f))
    }

    pub fn flow(&self, f: &FlowDecl) -> Option<&FlowTypes> {
        self.flows.get(&addr(f))
    }

    /// Notes the TIR `selfhost/lower.prom` made of `f`, or why it made none
    /// (spec/typed.md §6.87).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_prom_tir(&mut self, f: &FlowDecl, tir: PromTir) {
        self.prom_tirs.insert(addr(f), tir);
    }

    /// The TIRs `selfhost/lower.prom` made, taken from `other` (types of
    /// the same project).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn take_prom_tirs(&mut self, other: &mut Types) {
        self.prom_tirs = std::mem::take(&mut other.prom_tirs);
    }

    /// Whether `selfhost/lower.prom` left a flow to the Rust lowering
    /// (one with a task, a channel or a shared cell, whose types it reads
    /// as `dyn`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn prom_left_any(&self) -> bool {
        self.prom_tirs.values().any(|t| t.is_err())
    }

    /// The TIR `selfhost/lower.prom` made of `f`, or why it made none;
    /// `None` when it was not asked to lower `f`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn prom_tir(&self, f: &FlowDecl) -> Option<&PromTir> {
        self.prom_tirs.get(&addr(f))
    }

    /// The types of the variables of `f`, worked out elsewhere (lowering
    /// written in prom, spec/typed.md §6.82).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_flow(&mut self, f: &FlowDecl, ft: FlowTypes) {
        self.flows.insert(addr(f), ft);
    }

    /// The fields of a declared record type, once known.
    pub fn fields(&self, record: TypeId) -> Option<&[FieldType]> {
        self.fields.get(&record).map(|f| &f[..])
    }

    pub fn has_fields(&self, record: TypeId) -> bool {
        self.fields.contains_key(&record)
    }

    pub fn set_fields(&mut self, record: TypeId, fields: Vec<FieldType>) {
        self.fields.insert(record, fields.into());
    }

    /// The options of a choice with fields, once known; `None` for a
    /// choice without fields.
    pub fn variant(&self, choice: TypeId) -> Option<&[VariantOption]> {
        self.variants.get(&choice).map(|o| &o[..])
    }

    pub fn has_variant(&self, choice: TypeId) -> bool {
        self.variants.contains_key(&choice)
    }

    pub fn set_variant(&mut self, choice: TypeId, options: Vec<VariantOption>) {
        self.variants.insert(choice, options.into());
    }

    /// How many types the table holds: their ids are `0..len`.
    pub fn len(&self) -> usize {
        self.table.len()
    }

    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    /// The fields of every declared record type met, by type, in order.
    pub fn all_fields(&self) -> Vec<(TypeId, &[FieldType])> {
        let mut out: Vec<_> = self.fields.iter().map(|(t, f)| (*t, &f[..])).collect();
        out.sort_unstable_by_key(|(t, _)| *t);
        out
    }

    /// The options of every choice with fields met, by type, in order.
    pub fn all_variants(&self) -> Vec<(TypeId, &[VariantOption])> {
        let mut out: Vec<_> = self.variants.iter().map(|(t, o)| (*t, &o[..])).collect();
        out.sort_unstable_by_key(|(t, _)| *t);
        out
    }

    /// A table of types alone, without the types of any expression or flow
    /// (they are found by the addresses of trees of one process): the one
    /// of a typed program kept between processes (`runtime::tvm`'s user
    /// cache). `None` unless it is a table [`Types::intern`] could have
    /// made: each type once, and every type a type names, a field or an
    /// option has in it.
    pub fn from_table(
        table: Vec<Type>,
        fields: Vec<(TypeId, Box<[FieldType]>)>,
        variants: Vec<(TypeId, Box<[VariantOption]>)>,
    ) -> Option<Types> {
        let n = table.len();
        let ok = |t: &TypeId| (t.0 as usize) < n;
        let mut types = Types::default();
        for t in table {
            // A type names only types before it, as [`Types::intern`] makes
            // them: a table read from bytes with a type that holds itself
            // would have no layout.
            let made = types.len();
            let before = |t: &TypeId| (t.0 as usize) < made;
            let named_ok = match &t {
                Type::List(i) | Type::Table(i, _) | Type::Optional(i) | Type::Outcome(i) => {
                    before(i)
                }
                Type::Structural(f) => f.iter().all(|(_, t)| before(t)),
                _ => true,
            };
            if !named_ok || types.find(&t).is_some() {
                return None;
            }
            types.intern(t);
        }
        for (t, f) in fields {
            if !ok(&t) || !f.iter().all(|(_, t, _)| ok(t)) {
                return None;
            }
            types.fields.insert(t, f);
        }
        for (t, o) in variants {
            if !ok(&t) || !o.iter().all(|(_, f)| f.iter().all(|(_, t, _)| ok(t))) {
                return None;
            }
            types.variants.insert(t, o);
        }
        types.dyn_id = types.find(&Type::Dyn);
        Some(types)
    }

    /// A type as prom writes it, for dumps and messages.
    pub fn show(&self, id: TypeId, p: &crate::project::Project) -> String {
        match self.get(id) {
            Type::Dyn => "dyn".into(),
            Type::Integer => "integer".into(),
            Type::Number => "number".into(),
            Type::YesNo => "yes/no".into(),
            Type::Text => "text".into(),
            Type::Bytes => "bytes".into(),
            Type::Missing => "missing".into(),
            Type::Nothing => "nothing".into(),
            Type::List(t) => format!("list of {}", self.show(*t, p)),
            Type::Table(t, Keys::Text) => format!("table of {}", self.show(*t, p)),
            Type::Table(t, Keys::Integer) => format!("table of {} by integer", self.show(*t, p)),
            Type::Optional(t) => format!("{}, optional", self.show(*t, p)),
            Type::Record { module, decl } => match p.modules[*module].decls().decls.get(*decl) {
                Some(crate::decls::Decl::Record(r)) => r.name.clone(),
                _ => "?".into(),
            },
            Type::Choice {
                decl: Some((m, d)), ..
            } => match p.modules[*m].decls().decls.get(*d) {
                Some(crate::decls::Decl::Choice(c)) => c.name.clone(),
                _ => "?".into(),
            },
            Type::Choice { options, .. } => format!("one of {}", options.join(", ")),
            Type::Outcome(t) => format!("outcome of {}", self.show(*t, p)),
            Type::Builtin(b) => b.name().into(),
            Type::Structural(fields) => {
                let fields: Vec<String> = fields
                    .iter()
                    .map(|(n, t)| format!("{n}: {}", self.show(*t, p)))
                    .collect();
                format!("{{ {} }}", fields.join(", "))
            }
        }
    }

    /// Whether every value of type `a` is a value of type `b` (giving a
    /// structural record where a declared one is expected is a widening,
    /// spec/typed.md §3.5).
    pub fn fits(&self, a: TypeId, b: TypeId) -> bool {
        self.fits_in(a, b, &mut vec![])
    }

    fn fits_in(&self, a: TypeId, b: TypeId, seen: &mut Vec<(TypeId, TypeId)>) -> bool {
        if a == b || seen.contains(&(a, b)) {
            return true;
        }
        match (self.get(a), self.get(b)) {
            (_, Type::Dyn) => true,
            (Type::Integer, Type::Number) => true,
            (Type::Missing, Type::Optional(_)) => true,
            (Type::Optional(x), Type::Optional(y)) => self.fits_in(*x, *y, seen),
            (_, Type::Optional(y)) => self.fits_in(a, *y, seen),
            // `[]` written in a record: no items, so a list of any type.
            (Type::List(x), Type::List(_)) if *self.get(*x) == Type::Nothing => true,
            (Type::List(x), Type::List(y)) => self.fits_in(*x, *y, seen),
            (Type::Table(x, kx), Type::Table(y, ky)) => kx == ky && self.fits_in(*x, *y, seen),
            (Type::Choice { options: x, .. }, Type::Choice { options: y, .. }) => x == y,
            (Type::Structural(have), Type::Record { .. } | Type::Builtin(_)) => {
                let Some(want) = self.fields(b) else {
                    return false;
                };
                seen.push((a, b));
                let ok = have.iter().all(|(n, t)| {
                    want.iter()
                        .any(|(m, u, _)| m == n && self.fits_in(*t, *u, seen))
                }) && want
                    .iter()
                    .all(|(n, _, opt)| *opt || have.iter().any(|(m, _)| m == n));
                seen.pop();
                ok
            }
            (Type::Structural(x), Type::Structural(y)) => {
                x.len() == y.len()
                    && x.iter()
                        .zip(y.iter())
                        .all(|((n, t), (m, u))| n == m && self.fits_in(*t, *u, seen))
            }
            _ => false,
        }
    }

    /// Whether a value of type `a` can be given where `b` is expected
    /// without a check (`Conv::Widen`, spec/typed.md §2.7): it fits
    /// ([`Types::fits`]), or it is a record (declared or structural) with
    /// every field of the record type `b` (one left out only when
    /// optional), each widening to the field's type, and fields `b` does
    /// not declare (kept in `extra`, §3.5); or a list, table or optional
    /// value of such.
    pub fn widens(&self, a: TypeId, b: TypeId) -> bool {
        self.widens_in(a, b, &mut vec![])
    }

    fn widens_in(&self, a: TypeId, b: TypeId, seen: &mut Vec<(TypeId, TypeId)>) -> bool {
        if a == b || seen.contains(&(a, b)) || self.fits(a, b) {
            return true;
        }
        match (self.get(a), self.get(b)) {
            (Type::List(x), Type::List(y)) => self.widens_in(*x, *y, seen),
            (Type::Table(x, kx), Type::Table(y, ky)) => kx == ky && self.widens_in(*x, *y, seen),
            (Type::Optional(x), Type::Optional(y)) => self.widens_in(*x, *y, seen),
            (Type::Missing, Type::Optional(_)) => true,
            (_, Type::Optional(y)) => self.widens_in(a, *y, seen),
            (
                Type::Structural(_) | Type::Record { .. } | Type::Builtin(_),
                Type::Record { .. } | Type::Builtin(_),
            ) => {
                let Some(want) = self.fields(b) else {
                    return false;
                };
                let have: Vec<(String, TypeId)> = match self.get(a) {
                    Type::Structural(f) => f.to_vec(),
                    _ => match self.fields(a) {
                        Some(f) => f.iter().map(|(n, t, _)| (n.clone(), *t)).collect(),
                        None => return false,
                    },
                };
                seen.push((a, b));
                let ok = want
                    .iter()
                    .all(|(n, t, opt)| match have.iter().find(|(m, _)| m == n) {
                        Some((_, u)) => self.widens_in(*u, *t, seen),
                        None => *opt,
                    });
                seen.pop();
                ok
            }
            _ => false,
        }
    }

    /// Whether no value of type `a` is a value of type `b`: a widening from
    /// `a` to `b` would fail whatever the value. The checker leaves such
    /// conversions to the runtime (spec/typed.md §2.4), which fails where
    /// the value is next checked; the typed engines run a flow that has one
    /// with every value `dyn` (§6.9, §6.74). Conservative: `false` where a
    /// value might fit (an empty list, `missing`, a text for a choice).
    pub fn never_widens(&self, a: TypeId, b: TypeId) -> bool {
        let scalar = |t: &Type| {
            matches!(
                t,
                Type::Integer
                    | Type::Number
                    | Type::YesNo
                    | Type::Text
                    | Type::Bytes
                    | Type::Missing
            )
        };
        if a == b || self.widens(a, b) {
            return false;
        }
        match (self.get(a), self.get(b)) {
            (Type::Dyn, _) | (_, Type::Dyn) => false,
            (Type::Choice { .. } | Type::Outcome(_), _)
            | (_, Type::Choice { .. } | Type::Outcome(_)) => false,
            (Type::Optional(_) | Type::Missing, _) => false,
            (_, Type::Optional(y)) => self.never_widens(a, *y),
            (x, y) if scalar(x) && scalar(y) => true,
            (x, Type::Record { .. } | Type::Builtin(_) | Type::List(_) | Type::Table(..))
                if scalar(x) =>
            {
                true
            }
            (Type::Record { .. } | Type::Builtin(_) | Type::List(_) | Type::Table(..), y)
                if scalar(y) =>
            {
                true
            }
            (Type::Structural(have), Type::Record { .. } | Type::Builtin(_)) => {
                let Some(want) = self.fields(b) else {
                    return false;
                };
                want.iter()
                    .any(|(n, t, opt)| match have.iter().find(|(m, _)| m == n) {
                        Some((_, u)) => self.never_widens(*u, *t),
                        None => !*opt,
                    })
            }
            _ => false,
        }
    }

    /// The type of a variable given values of types `a` and `b`
    /// (spec/typed.md §2.3): `T` and `missing` give `T, optional`; a type
    /// and one it fits in give the wider one (an integer and a number give
    /// `number`, a structural record and a declared type it fits give the
    /// declared type); lists, tables and optional values join what they
    /// hold; anything else gives `dyn`.
    pub fn join(&mut self, a: TypeId, b: TypeId) -> TypeId {
        if a == b {
            return a;
        }
        match (self.get(a).clone(), self.get(b).clone()) {
            (Type::Dyn, _) | (_, Type::Dyn) => self.dyn_type(),
            (Type::Missing, Type::Optional(_)) => b,
            (Type::Optional(_), Type::Missing) => a,
            (Type::Missing, _) => self.intern(Type::Optional(b)),
            (_, Type::Missing) => self.intern(Type::Optional(a)),
            (Type::Optional(x), Type::Optional(y)) => {
                let t = self.join(x, y);
                self.optional(t)
            }
            (Type::Optional(x), _) => {
                let t = self.join(x, b);
                self.optional(t)
            }
            (_, Type::Optional(y)) => {
                let t = self.join(a, y);
                self.optional(t)
            }
            // `[]` written in a record ([`Types::empty_list`]) takes the
            // item type of the other list.
            (Type::List(x), Type::List(_)) if *self.get(x) == Type::Nothing => b,
            (Type::List(_), Type::List(y)) if *self.get(y) == Type::Nothing => a,
            (Type::List(x), Type::List(y)) => {
                let t = self.join(x, y);
                self.intern(Type::List(t))
            }
            (Type::Table(x, kx), Type::Table(y, ky)) if kx == ky => {
                let t = self.join(x, y);
                self.intern(Type::Table(t, kx))
            }
            _ if self.fits(a, b) => b,
            _ if self.fits(b, a) => a,
            // Two records written with the same fields: the join of each.
            (Type::Structural(x), Type::Structural(y))
                if x.len() == y.len() && x.iter().zip(y.iter()).all(|(f, g)| f.0 == g.0) =>
            {
                let fields: Vec<(String, TypeId)> = x
                    .iter()
                    .zip(y.iter())
                    .map(|((n, t), (_, u))| (n.clone(), self.join(*t, *u)))
                    .collect();
                self.intern(Type::Structural(fields.into()))
            }
            // Two records of different fields: the declared record type both
            // fit, when there is one.
            (
                Type::Structural(_) | Type::Record { .. } | Type::Builtin(_),
                Type::Structural(_) | Type::Record { .. } | Type::Builtin(_),
            ) => match self.common_record(a, b) {
                Some(r) => r,
                None => self.dyn_type(),
            },
            _ => self.dyn_type(),
        }
    }

    /// The declared record type that values of both `a` and `b` widen to
    /// ([`Types::widens`]: their other fields kept in its `extra` word,
    /// spec/typed.md §3.5): of those, the one that declares the most
    /// fields, then the one met first.
    fn common_record(&self, a: TypeId, b: TypeId) -> Option<TypeId> {
        let mut best: Option<(usize, TypeId)> = None;
        for (&r, fields) in &self.fields {
            if !(self.widens(a, r) && self.widens(b, r)) {
                continue;
            }
            let better = match best {
                None => true,
                Some((n, t)) => fields.len() > n || (fields.len() == n && r < t),
            };
            if better {
                best = Some((fields.len(), r));
            }
        }
        best.map(|(_, r)| r)
    }

    /// Whether `t` is `dyn` or holds it: in a list, table, optional value or
    /// a field of a structural record.
    fn holds_dyn(&self, t: TypeId) -> bool {
        match self.get(t) {
            Type::Dyn => true,
            Type::List(x) | Type::Table(x, _) | Type::Optional(x) => self.holds_dyn(*x),
            Type::Structural(f) => f.iter().any(|(_, t)| self.holds_dyn(*t)),
            _ => false,
        }
    }

    /// `t` with each structural record type in it (in lists, tables and
    /// optional values too) replaced by the declared type whose fields are
    /// exactly its own ([`Types::same_record`]), where there is one.
    fn declared(&mut self, t: TypeId) -> TypeId {
        match self.get(t).clone() {
            Type::Structural(_) => self.same_record(t).unwrap_or(t),
            Type::List(x) => {
                let y = self.declared(x);
                if y == x {
                    t
                } else {
                    self.intern(Type::List(y))
                }
            }
            Type::Table(x, keys) => {
                let y = self.declared(x);
                if y == x {
                    t
                } else {
                    self.intern(Type::Table(y, keys))
                }
            }
            Type::Optional(x) => {
                let y = self.declared(x);
                if y == x {
                    t
                } else {
                    self.intern(Type::Optional(y))
                }
            }
            _ => t,
        }
    }

    /// The declared record type whose fields are exactly those of the
    /// structural type `s`, each of whose values fits the field's type:
    /// a variable that holds only such records holds values of that type
    /// (built so, not widened where it is given to one). `None` when there
    /// is no such type, or more than one.
    fn same_record(&self, s: TypeId) -> Option<TypeId> {
        let Type::Structural(have) = self.get(s) else {
            return None;
        };
        let mut found = None;
        for (&r, fields) in &self.fields {
            if fields.len() != have.len()
                || !fields
                    .iter()
                    .all(|(n, _, _)| have.iter().any(|(m, _)| m == n))
                || !self.fits(s, r)
            {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some(r);
        }
        found
    }

    /// `T, optional`; `dyn` stays `dyn` (it may be `missing` already).
    fn optional(&mut self, t: TypeId) -> TypeId {
        match self.get(t) {
            Type::Dyn | Type::Optional(_) => t,
            Type::Missing => t,
            _ => self.intern(Type::Optional(t)),
        }
    }

    /// Works out the [`FlowTypes`] of `f` from the types of its
    /// expressions and asks: where a variable may be read before it has a
    /// value, and the join of what each variable is given. On the way, the
    /// holes the checker leaves (`dyn`) are filled with what its types say
    /// all the same ([`Refine`]). `inputs`: the declared type of each input.
    /// `gives`: what the flow gives ([`FlowTypes::gives`]).
    pub fn finish_flow(
        &mut self,
        f: &FlowDecl,
        inputs: Vec<(String, TypeId)>,
        gives: Option<TypeId>,
    ) {
        let mut made = Names::default();
        made_names(&f.body, &mut made);
        let mut walk = Assigned {
            made: &made,
            inputs: inputs.iter().map(|(n, _)| n.as_str()).collect(),
            loops: vec![],
            maybe_unset: HashSet::default(),
            runs: HashMap::default(),
            unset_targets: HashSet::default(),
        };
        let mut set = Bits::new(made.list.len());
        walk.block(&f.body, &mut set);
        let Assigned {
            maybe_unset,
            runs,
            unset_targets,
            ..
        } = walk;
        let vars = Refine::flow(self, f, &made, &maybe_unset);
        let made = made
            .list
            .iter()
            .enumerate()
            .map(|(i, n)| (n.to_string(), i))
            .collect();
        self.flows.insert(
            addr(f),
            FlowTypes {
                vars,
                inputs,
                gives,
                made,
                runs,
                unset_targets,
                maybe_unset,
            },
        );
    }
}

/// A type being worked out by [`Refine`]: nothing known yet (`None`), or a
/// type.
type Partial = Option<TypeId>;

/// What one `set`, `ask` or `add` gives a variable.
enum Given {
    Type(Partial),
    /// `[]`: no items, so it takes the item type of the other lists the
    /// variable is given.
    EmptyList,
    /// `add b to x`, `b` bytes: `x` is bytes when it is given bytes
    /// otherwise (a buffer, spec/system.md §5.1), else a list of bytes.
    AddBytes,
}

/// Fills the holes of the checker's types (`dyn`) in a flow with what the
/// types around them say (spec/typed.md §2.3: structural types are worked
/// out on the typed tree): a variable read where it surely has a value has
/// the join of what it is given, a loop item the item type of its list, a
/// field of a record the field's type, `a with ...` of a structural record
/// that record with the fields given, an item of a list the list's item
/// type, `+`, `-`, `*` of integers an integer.
///
/// Variables refer to each other (`set cx to cx with ...`), so the types
/// are found as a least fixed point: a hole starts as nothing known and
/// rises with every round until no variable's join changes; only then are
/// the types written. Only `dyn` changes, to a type every value there has.
struct Refine<'t, 'v> {
    types: &'t mut Types,
    names: &'v Names<'v>,
    /// By the number of the name in `names`.
    vars: Vec<Partial>,
    given: Vec<Vec<Given>>,
    maybe_unset: &'v HashSet<usize, BuildAddr>,
    /// The loop items around, innermost last, and the type of each.
    loops: Vec<(&'v str, Partial)>,
    /// The last round: the holes found are written.
    write: bool,
    /// Whether a round met a hole that may be filled: without one, the
    /// first round's joins are the answer.
    holes: bool,
}

/// Rounds before giving up on a flow whose types keep growing
/// (`set x to [x]`): its holes stay `dyn`.
const ROUNDS: usize = 16;

impl<'t, 'v> Refine<'t, 'v> {
    /// The join of what each variable of `f` is given, the holes filled.
    fn flow(
        types: &'t mut Types,
        f: &'v FlowDecl,
        names: &'v Names<'v>,
        maybe_unset: &'v HashSet<usize, BuildAddr>,
    ) -> BTreeMap<String, TypeId> {
        let n = names.list.len();
        let mut r = Refine {
            types,
            names,
            // Nothing known yet of any variable.
            vars: vec![None; n],
            given: (0..n).map(|_| vec![]).collect(),
            maybe_unset,
            loops: vec![],
            write: false,
            holes: false,
        };
        let mut stable = false;
        for _ in 0..ROUNDS {
            r.clear();
            r.block(&f.body);
            let vars = r.joins();
            if !r.holes {
                r.vars = vars;
                return r.result();
            }
            if vars == r.vars {
                stable = true;
                break;
            }
            r.vars = vars;
        }
        if stable {
            r.write = true;
            r.clear();
            r.block(&f.body);
        } else {
            // Without holes filled: what the checker says, joined.
            let dyn_type = r.types.dyn_type();
            r.vars = vec![Some(dyn_type); n];
            r.clear();
            r.write = false;
            r.block(&f.body);
            r.vars = r.joins();
        }
        r.result()
    }

    fn clear(&mut self) {
        for g in &mut self.given {
            g.clear();
        }
    }

    fn result(&mut self) -> BTreeMap<String, TypeId> {
        let dyn_type = self.types.dyn_type();
        self.names
            .list
            .iter()
            .zip(&self.vars)
            .map(|(k, t)| (k.to_string(), t.unwrap_or(dyn_type)))
            .collect()
    }

    fn joins(&mut self) -> Vec<Partial> {
        let mut vars = Vec::with_capacity(self.given.len());
        for given in &self.given {
            let mut t: Partial = None;
            let mut empty_list = false;
            let mut any = false;
            for g in given {
                match g {
                    Given::Type(Some(u)) => {
                        any = true;
                        t = Some(match t {
                            None => *u,
                            Some(t) => self.types.join(t, *u),
                        });
                    }
                    Given::Type(None) => any = true,
                    Given::EmptyList => empty_list = true,
                    Given::AddBytes => {}
                }
            }
            if given.iter().any(|g| matches!(g, Given::AddBytes))
                && !t.is_some_and(|t| *self.types.get(t) == Type::Bytes)
            {
                any = true;
                let bytes = self.types.intern(Type::Bytes);
                let list = self.types.intern(Type::List(bytes));
                t = Some(match t {
                    None => list,
                    Some(t) => self.types.join(t, list),
                });
            }
            // Records only of one shape, which a declared type has exactly:
            // values of that type.
            let t = t.map(|t| self.types.declared(t));
            let t = match t {
                Some(t) if !empty_list || matches!(self.types.get(t), Type::List(_)) => Some(t),
                Some(_) => Some(self.types.dyn_type()),
                None if any => None,
                None => {
                    let d = self.types.dyn_type();
                    Some(self.types.intern(Type::List(d)))
                }
            };
            vars.push(t);
        }
        vars
    }

    fn give(&mut self, name: &str, g: Given) {
        if let Some(&i) = self.names.at.get(name) {
            self.given[i].push(g);
        }
    }

    fn block(&mut self, stmts: &'v [Stmt]) {
        for s in stmts {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &'v Stmt) {
        match s {
            Stmt::Ask(a) => {
                for e in a.about.iter().flatten() {
                    self.expr(e);
                }
                let t = self.types.ask(a).unwrap_or_else(|| self.types.dyn_type());
                self.give(&a.name.name, Given::Type(Some(t)));
            }
            Stmt::Set { name, value } => {
                let t = self.expr(value);
                let g = match &value.kind {
                    ExprKind::List(items) if items.is_empty() => Given::EmptyList,
                    _ => Given::Type(t),
                };
                self.give(&name.name, g);
            }
            // `add v to xs`: `xs` holds values of the type of `v`.
            Stmt::Add { value, list, .. } => {
                let t = self.expr(value);
                if t.is_some_and(|t| *self.types.get(t) == Type::Bytes) {
                    self.give(&list.name, Given::AddBytes);
                } else {
                    let t = t.map(|t| self.types.intern(Type::List(t)));
                    self.give(&list.name, Given::Type(t));
                }
            }
            Stmt::SetEntry { key, value, .. } => {
                self.expr(key);
                self.expr(value);
            }
            Stmt::Remove { key, .. } => {
                self.expr(key);
            }
            Stmt::If {
                cond,
                then,
                otherwise,
                ..
            } => {
                self.expr(cond);
                self.block(then);
                self.block(otherwise.as_deref().unwrap_or_default());
            }
            Stmt::When(g) => {
                self.expr(&g.subject);
                for arm in &g.arms {
                    for v in &arm.values {
                        self.expr(v);
                    }
                    self.block(&arm.body);
                }
                self.block(g.otherwise.as_deref().unwrap_or_default());
            }
            Stmt::ForEach {
                var, iter, body, ..
            } => {
                let item = match self.expr(iter) {
                    None => None,
                    Some(t) => match self.types.get(t) {
                        Type::List(i) => Some(*i),
                        Type::Bytes => Some(self.types.intern(Type::Integer)),
                        _ => Some(self.types.dyn_type()),
                    },
                };
                self.looped(&var.name, item, body);
            }
            Stmt::ForRange {
                var,
                from,
                to,
                body,
                ..
            } => {
                self.expr(from);
                self.expr(to);
                let int = self.types.intern(Type::Integer);
                self.looped(&var.name, Some(int), body);
            }
            Stmt::RepeatWhile { cond, body, .. } => {
                self.expr(cond);
                self.block(body);
            }
            Stmt::Finish { value, .. } => {
                if let Some(v) = value {
                    self.expr(v);
                }
            }
            Stmt::Stop { message, .. } => {
                self.expr(message);
            }
            Stmt::HandOver { run, .. } => {
                for (_, v) in &run.args {
                    self.expr(v);
                }
            }
            Stmt::Together { branches, .. } => self.block(branches),
            Stmt::Expr(e) => {
                self.expr(e);
            }
        }
    }

    fn looped(&mut self, var: &'v str, item: Partial, body: &'v [Stmt]) {
        self.loops.push((var, item));
        self.block(body);
        self.loops.pop();
    }

    /// The type of `e` in this round, its children worked out first.
    fn expr(&mut self, e: &'v Expr) -> Partial {
        // The types of the children a hole is worked out from (an update's
        // fields are kept apart: few values have them).
        let mut kids: [Partial; 2] = [None, None];
        let mut fields: Vec<Partial> = vec![];
        match &e.kind {
            ExprKind::Field(b, _) | ExprKind::Unary(_, b) => kids[0] = self.expr(b),
            ExprKind::Index(a, b) | ExprKind::Has(a, b) | ExprKind::Binary(_, a, b) => {
                kids = [self.expr(a), self.expr(b)];
            }
            ExprKind::Call(_, args) => {
                for (k, a) in args.iter().enumerate() {
                    let t = self.expr(a);
                    if k == 0 {
                        kids[0] = t;
                    }
                }
            }
            ExprKind::Run(r) => {
                for (_, v) in &r.args {
                    self.expr(v);
                }
            }
            ExprKind::OneOf { value, items, .. } => {
                self.expr(value);
                for i in items {
                    self.expr(i);
                }
            }
            ExprKind::List(items) => {
                fields = items.iter().map(|i| self.expr(i)).collect();
            }
            ExprKind::Update(b, fs) => {
                kids[0] = self.expr(b);
                fields = fs.iter().map(|(_, v)| self.expr(v)).collect();
            }
            ExprKind::Record { fields: fs, .. } => {
                fields = fs.iter().map(|(_, v)| self.expr(v)).collect();
            }
            _ => {}
        }
        // Not looked at by the checker: nothing is said of it.
        let Some(id) = self.types.expr(e) else {
            return Some(self.types.dyn_type());
        };
        // A record written without a type whose fields hold holes: its
        // structural type with the types of its values (`{ at: s.at + 1 }`).
        if let ExprKind::Record {
            ty: None,
            fields: fs,
        } = &e.kind
            && let Type::Structural(have) = self.types.get(id)
        {
            return self.structural(e, id, have.to_vec(), fs, &fields);
        }
        if !matches!(self.types.get(id), Type::Dyn) {
            // A variable the checker gives a type with `dyn` inside (`list
            // of dyn` for a list made with `add`): the join of what it is
            // given, when every value of that has the checker's type.
            if let ExprKind::Var(n) = &e.kind
                && self.types.holds_dyn(id)
                && !self.loops.iter().any(|(l, _)| l == n)
                && !self.maybe_unset.contains(&addr(e))
                && let Some(&i) = self.names.at.get(n.as_str())
            {
                self.holes = true;
                if let Some(t) = self.vars[i]
                    && t != id
                    && !matches!(self.types.get(t), Type::Dyn)
                    && self.types.fits(t, id)
                {
                    if self.write {
                        self.types.set_expr(e, t);
                    }
                    return Some(t);
                }
            }
            // A list written out that the checker gives `list of dyn` (its
            // items records written without a type): a list of the join of
            // its items' types.
            if let ExprKind::List(items) = &e.kind
                && !items.is_empty()
                && self.types.holds_dyn(id)
            {
                self.holes = true;
                let mut item: Option<TypeId> = None;
                for t in &fields {
                    let Some(t) = *t else { return Some(id) };
                    item = Some(match item {
                        None => t,
                        Some(i) => self.types.join(i, t),
                    });
                }
                if let Some(i) = item
                    && !matches!(self.types.get(i), Type::Dyn)
                {
                    let t = self.types.intern(Type::List(i));
                    if t != id && self.types.fits(t, id) {
                        if self.write {
                            self.types.set_expr(e, t);
                        }
                        return Some(t);
                    }
                }
            }
            return Some(id);
        }
        if matches!(
            e.kind,
            ExprKind::Var(_)
                | ExprKind::Field(..)
                | ExprKind::Index(..)
                | ExprKind::Update(..)
                | ExprKind::Binary(..)
                | ExprKind::Call(..)
        ) {
            self.holes = true;
        }
        let t = self.hole(e, &kids, &fields);
        if self.write
            && let Some(t) = t
            && t != id
        {
            self.types.set_expr(e, t);
        }
        t
    }

    /// The structural type `have` of the record `e` written out, its
    /// fields of type `dyn` given the types of their values (`given`, in
    /// written order) where they are known.
    fn structural(
        &mut self,
        e: &Expr,
        id: TypeId,
        have: Vec<(String, TypeId)>,
        written: &[(Ident, Expr)],
        given: &[Partial],
    ) -> Partial {
        let dyn_type = self.types.dyn_type();
        // A name written twice: left as the checker has it.
        let twice = (1..have.len()).any(|i| have[i].0 == have[i - 1].0);
        if twice {
            return Some(id);
        }
        // `[]` written for a field (the checker's `list of dyn`): a list of
        // no items, which fits a list of any type ([`Types::fits`]), so
        // that `{ at: 1, errors: [] }` joins with a declared type whose
        // `errors` is a list of something.
        let (have, id) = {
            let list_of_dyn = self.types.find(&Type::List(dyn_type));
            let empty = |k: &str| {
                written.iter().rev().find(|(n, _)| n.name == k).is_some_and(
                    |(_, v)| matches!(&v.kind, ExprKind::List(items) if items.is_empty()),
                )
            };
            if list_of_dyn.is_some()
                && have
                    .iter()
                    .any(|(n, t)| Some(*t) == list_of_dyn && empty(n))
            {
                let nothing = self.types.intern(Type::Nothing);
                let none = self.types.intern(Type::List(nothing));
                let out: Vec<(String, TypeId)> = have
                    .into_iter()
                    .map(|(n, t)| {
                        let t = if Some(t) == list_of_dyn && empty(&n) {
                            none
                        } else {
                            t
                        };
                        (n, t)
                    })
                    .collect();
                let t = self.types.intern(Type::Structural(out.clone().into()));
                // Known now, whatever the rounds find: written at once.
                self.types.set_expr(e, t);
                (out, t)
            } else {
                (have, id)
            }
        };
        let holes = have.iter().any(|(_, t)| *t == dyn_type);
        if !holes {
            return Some(id);
        }
        self.holes = true;
        let mut out = have;
        for ((k, _), v) in written.iter().zip(given) {
            if let Some(slot) = out.iter_mut().find(|(n, _)| *n == k.name)
                && slot.1 == dyn_type
            {
                slot.1 = (*v)?;
            }
        }
        let t = self.types.intern(Type::Structural(out.into()));
        if self.write && t != id {
            self.types.set_expr(e, t);
        }
        Some(t)
    }

    /// What the types around a `dyn` expression say of it (`None`: nothing
    /// yet).
    fn hole(&mut self, e: &Expr, kids: &[Partial; 2], fields_given: &[Partial]) -> Partial {
        let dyn_type = self.types.dyn_type();
        let first = kids[0];
        let known = |t: Option<TypeId>| t.ok_or(());
        match &e.kind {
            ExprKind::Var(n) => match self.loops.iter().rev().find(|(l, _)| l == n) {
                Some((_, item)) => *item,
                None if !self.maybe_unset.contains(&addr(e)) => {
                    match self.names.at.get(n.as_str()) {
                        Some(&i) => self.vars[i],
                        None => Some(dyn_type),
                    }
                }
                None => Some(dyn_type),
            },
            ExprKind::Field(_, f) => {
                let Ok(b) = known(first) else { return None };
                Some(match self.types.get(b) {
                    Type::Structural(fields) => fields
                        .iter()
                        .find(|(n, _)| *n == f.name)
                        .map_or(dyn_type, |(_, t)| *t),
                    Type::Record { .. } | Type::Builtin(_) => self
                        .types
                        .fields(b)
                        .and_then(|fs| fs.iter().find(|(n, _, _)| *n == f.name))
                        .map_or(dyn_type, |(_, t, _)| *t),
                    _ => dyn_type,
                })
            }
            // `first(xs)`, `last(xs)`: an item of the list.
            ExprKind::Call(f, args)
                if args.len() == 1
                    && matches!(&f.kind, ExprKind::Var(n) if n == "first" || n == "last") =>
            {
                let Ok(b) = known(first) else { return None };
                Some(match self.types.get(b) {
                    Type::List(i) => *i,
                    _ => dyn_type,
                })
            }
            ExprKind::Index(..) => {
                let Ok(b) = known(first) else { return None };
                Some(match self.types.get(b) {
                    Type::List(i) => *i,
                    _ => dyn_type,
                })
            }
            ExprKind::Update(_, fields) => {
                let Ok(b) = known(first) else { return None };
                let Type::Structural(have) = self.types.get(b) else {
                    return Some(match self.types.get(b) {
                        Type::Record { .. } | Type::Builtin(_) => b,
                        _ => dyn_type,
                    });
                };
                let mut out: Vec<(String, TypeId)> = have.to_vec();
                for ((k, _), v) in fields.iter().zip(fields_given) {
                    let v = (*v)?;
                    match out.iter_mut().find(|(n, _)| *n == k.name) {
                        Some(slot) => slot.1 = v,
                        None => out.push((k.name.clone(), v)),
                    }
                }
                out.sort_by(|a, b| a.0.cmp(&b.0));
                Some(self.types.intern(Type::Structural(out.into())))
            }
            ExprKind::Binary(op, ..) => {
                let second = kids[1];
                let (Ok(a), Ok(b)) = (known(first), known(second)) else {
                    return None;
                };
                let (a, b) = (self.types.get(a).clone(), self.types.get(b).clone());
                Some(match (op, a, b) {
                    (BinOp::Add | BinOp::Sub | BinOp::Mul, Type::Integer, Type::Integer) => {
                        self.types.intern(Type::Integer)
                    }
                    (BinOp::Add, Type::Text, Type::Text) => self.types.intern(Type::Text),
                    _ => dyn_type,
                })
            }
            _ => Some(dyn_type),
        }
    }
}

/// The variables of a flow, numbered.
#[derive(Default)]
struct Names<'f> {
    list: Vec<&'f str>,
    at: HashMap<&'f str, usize, BuildAddr>,
}

impl<'f> Names<'f> {
    fn add(&mut self, n: &'f str) {
        if !self.at.contains_key(n) {
            self.at.insert(n, self.list.len());
            self.list.push(n);
        }
    }
}

/// A set of variables, by their numbers in [`Names`].
#[derive(Clone, PartialEq, Debug, Default)]
struct Bits(Vec<u64>);

impl Bits {
    fn new(n: usize) -> Bits {
        Bits(vec![0; n.div_ceil(64)])
    }
    fn insert(&mut self, i: usize) {
        self.0[i / 64] |= 1 << (i % 64);
    }
    fn contains(&self, i: usize) -> bool {
        self.0[i / 64] & (1 << (i % 64)) != 0
    }
    fn meet(&mut self, other: &Bits) {
        for (a, b) in self.0.iter_mut().zip(&other.0) {
            *a &= b;
        }
    }
    fn union(&mut self, other: &Bits) {
        for (a, b) in self.0.iter_mut().zip(&other.0) {
            *a |= b;
        }
    }
}

/// The names `set`, `ask` and `add` make in `stmts`.
fn made_names<'f>(stmts: &'f [Stmt], out: &mut Names<'f>) {
    for s in stmts {
        match s {
            Stmt::Ask(a) => out.add(&a.name.name),
            Stmt::Set { name, .. } => out.add(&name.name),
            Stmt::Add { list, .. } => out.add(&list.name),
            Stmt::If {
                then, otherwise, ..
            } => {
                made_names(then, out);
                made_names(otherwise.as_deref().unwrap_or_default(), out);
            }
            Stmt::When(g) => {
                for arm in &g.arms {
                    made_names(&arm.body, out);
                }
                made_names(g.otherwise.as_deref().unwrap_or_default(), out);
            }
            Stmt::ForEach { body, .. }
            | Stmt::ForRange { body, .. }
            | Stmt::RepeatWhile { body, .. } => made_names(body, out),
            Stmt::Together { branches, .. } => made_names(branches, out),
            _ => {}
        }
    }
}

/// Definite assignment: which reads of a variable may find it without a
/// value. `set` holds the variables surely set where the walk is.
struct Assigned<'m, 'f> {
    /// The variables: the names `set`, `ask` or `add` make.
    made: &'m Names<'f>,
    inputs: HashSet<&'f str>,
    /// The loop items around, innermost last.
    loops: Vec<&'f str>,
    maybe_unset: HashSet<usize, BuildAddr>,
    /// [`FlowTypes::runs`].
    runs: HashMap<usize, Bits, BuildAddr>,
    /// [`FlowTypes::unset_targets`].
    unset_targets: HashSet<usize, BuildAddr>,
}

impl<'f> Assigned<'_, 'f> {
    /// Walks `stmts`; returns whether they always end the flow (`finish`,
    /// `stop`, `hand over to`). After a block that ends, every variable
    /// counts as set (no path goes on).
    fn block(&mut self, stmts: &'f [Stmt], set: &mut Bits) -> bool {
        for s in stmts {
            if self.stmt(s, set) {
                return true;
            }
        }
        false
    }

    fn stmt(&mut self, s: &'f Stmt, set: &mut Bits) -> bool {
        match s {
            Stmt::Ask(a) => {
                for e in a.about.iter().flatten() {
                    self.expr(e, set);
                }
                self.mark(set, &a.name.name);
                false
            }
            Stmt::Set { name, value } => {
                self.expr(value, set);
                self.mark(set, &name.name);
                false
            }
            Stmt::Add { value, list, .. } => {
                self.expr(value, set);
                self.target(s, &list.name, set);
                false
            }
            Stmt::SetEntry {
                key, value, table, ..
            } => {
                self.expr(key, set);
                self.expr(value, set);
                self.target(s, &table.name, set);
                false
            }
            Stmt::Remove { key, table, .. } => {
                self.expr(key, set);
                self.target(s, &table.name, set);
                false
            }
            Stmt::If {
                cond,
                then,
                otherwise,
                ..
            } => {
                self.expr(cond, set);
                let mut a = set.clone();
                let ta = self.block(then, &mut a);
                let mut b = set.clone();
                let tb = match otherwise {
                    Some(o) => self.block(o, &mut b),
                    None => false,
                };
                self.meet(set, &[(a, ta), (b, tb)])
            }
            Stmt::When(g) => {
                self.expr(&g.subject, set);
                let mut outs = vec![];
                for arm in &g.arms {
                    for v in &arm.values {
                        self.expr(v, set);
                    }
                    let mut a = set.clone();
                    let ends = self.block(&arm.body, &mut a);
                    outs.push((a, ends));
                }
                match &g.otherwise {
                    Some(o) => {
                        let mut a = set.clone();
                        let ends = self.block(o, &mut a);
                        outs.push((a, ends));
                    }
                    // No answer matched: nothing ran.
                    None => outs.push((set.clone(), false)),
                }
                self.meet(set, &outs)
            }
            Stmt::ForEach {
                var, iter, body, ..
            } => {
                self.expr(iter, set);
                self.looped(&var.name, body, set);
                false
            }
            Stmt::ForRange {
                var,
                from,
                to,
                body,
                ..
            } => {
                self.expr(from, set);
                self.expr(to, set);
                self.looped(&var.name, body, set);
                false
            }
            Stmt::RepeatWhile { cond, body, .. } => {
                // The condition is read first with what is set before the
                // loop, then after each round with more.
                self.expr(cond, set);
                let mut inner = set.clone();
                self.block(body, &mut inner);
                false
            }
            Stmt::Finish { value, .. } => {
                if let Some(v) = value {
                    self.expr(v, set);
                }
                true
            }
            Stmt::Stop { message, .. } => {
                self.expr(message, set);
                true
            }
            Stmt::HandOver { run, .. } => {
                for (_, v) in &run.args {
                    self.expr(v, set);
                }
                self.runs.insert(addr(run), set.clone());
                true
            }
            // Every branch runs; none reads what another one makes.
            Stmt::Together { branches, .. } => {
                let before = set.clone();
                for b in branches {
                    let mut own = before.clone();
                    self.stmt(b, &mut own);
                    set.union(&own);
                }
                false
            }
            Stmt::Expr(e) => {
                self.expr(e, set);
                false
            }
        }
    }

    /// A loop body: it may run no round at all, so what it sets is not
    /// surely set after it.
    fn looped(&mut self, var: &'f str, body: &'f [Stmt], set: &Bits) {
        self.loops.push(var);
        let mut inner = set.clone();
        self.block(body, &mut inner);
        self.loops.pop();
    }

    /// After branches: set where every branch that goes on set it. Returns
    /// whether every branch ends.
    fn meet(&self, set: &mut Bits, outs: &[(Bits, bool)]) -> bool {
        let mut going = outs.iter().filter(|(_, ends)| !ends).map(|(s, _)| s);
        let Some(first) = going.next() else {
            return true;
        };
        let mut both = first.clone();
        for s in going {
            both.meet(s);
        }
        *set = both;
        false
    }

    /// Notes `s` when its list or table `name` may have no value.
    fn target(&mut self, s: &Stmt, name: &str, set: &Bits) {
        if let Some(&i) = self.made.at.get(name)
            && !set.contains(i)
            && !self.loops.contains(&name)
        {
            self.unset_targets.insert(addr(s));
        }
    }

    fn mark(&self, set: &mut Bits, name: &str) {
        if let Some(&i) = self.made.at.get(name) {
            set.insert(i);
        }
    }

    fn expr(&mut self, e: &'f Expr, set: &Bits) {
        match &e.kind {
            ExprKind::Var(n) => {
                if let Some(&i) = self.made.at.get(n.as_str())
                    && !set.contains(i)
                    && !self.loops.contains(&n.as_str())
                    && !self.inputs.contains(n.as_str())
                {
                    self.maybe_unset.insert(addr(e));
                }
            }
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Bool(_)
            | ExprKind::Missing
            | ExprKind::NewTable(..) => {}
            ExprKind::Field(b, _) | ExprKind::Unary(_, b) => self.expr(b, set),
            ExprKind::Index(a, b) | ExprKind::Has(a, b) | ExprKind::Binary(_, a, b) => {
                self.expr(a, set);
                self.expr(b, set);
            }
            ExprKind::Call(f, args) => {
                // A built-in is called by its name, which is not a read.
                if !matches!(f.kind, ExprKind::Var(_)) {
                    self.expr(f, set);
                }
                for a in args {
                    self.expr(a, set);
                }
            }
            ExprKind::Run(r) => {
                for (_, v) in &r.args {
                    self.expr(v, set);
                }
                self.runs.insert(addr(r), set.clone());
            }
            ExprKind::OneOf { value, items, .. } => {
                self.expr(value, set);
                for i in items {
                    self.expr(i, set);
                }
            }
            ExprKind::List(items) => {
                for i in items {
                    self.expr(i, set);
                }
            }
            ExprKind::Update(b, fields) => {
                self.expr(b, set);
                for (_, v) in fields {
                    self.expr(v, set);
                }
            }
            ExprKind::Record { fields, .. } => {
                for (_, v) in fields {
                    self.expr(v, set);
                }
            }
        }
    }
}

/// Hashes addresses: they are distinct already, and 8-aligned.
#[derive(Default)]
pub struct AddrHasher(u64);

impl Hasher for AddrHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3);
        }
    }
    fn write_usize(&mut self, n: usize) {
        self.0 = ((n as u64) >> 3).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

type BuildAddr = BuildHasherDefault<AddrHasher>;
