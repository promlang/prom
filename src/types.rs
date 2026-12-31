//! The types the checker gives the rest of prom (spec/typed.md §2.1).
//!
//! The checker written in prom (`selfhost/checker.prom`, read by
//! `crate::prom_types`) works out a type for every expression it looks at; [`Types`] keeps them, so that lowering (`crate::runtime`) does
//! not infer types again:
//!
//! - a **type table**: every type met in the project, interned, so a
//!   [`TypeId`] is compared as a number;
//! - for each **flow**, by its module and declaration ([`FlowAt`]): the TIR
//!   `selfhost/lower.prom` made of it, the type of each variable and how
//!   many reads of a variable may find no value there
//!   ([`FlowTypes::maybe_unset`]); and, for `prom fmt` alone, the type of
//!   each of its values by its number among them ([`Types::values`]).
//!
//! Internal: nothing here is part of the language or of `stability.md`.

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};

/// What a table is keyed by (spec/core.md §5.12): text (`table of X`) or
/// integers (`table of X by integer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Keys {
    Text,
    Integer,
}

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

/// A flow, by its module and the place of its declaration in its file: how
/// the types of a project know each flow, as the TIR knows it.
pub type FlowAt = (usize, usize);

/// What is known of the variables of one flow (for `PROM_TYPES_DUMP` and
/// the bridges of its signature).
#[derive(Debug, Default, PartialEq)]
pub struct FlowTypes {
    /// For each variable made by `set` or `ask`: the join of the types of
    /// every value it is given. Inputs keep their declared type
    /// ([`FlowTypes::inputs`]); loop items are typed where they are read.
    pub vars: BTreeMap<String, TypeId>,
    /// The inputs, in order, at their declared types.
    pub inputs: Vec<(String, TypeId)>,
    /// What the flow gives: its declared type (`T, optional` for `gives T,
    /// optional`), or `nothing` for a flow without `gives`.
    pub gives: Option<TypeId>,
    /// How many reads of a variable may find it without a value.
    pub maybe_unset: usize,
}

impl FlowTypes {
    /// How many reads may find their variable without a value.
    pub fn maybe_unset_count(&self) -> usize {
        self.maybe_unset
    }
}

/// What `selfhost/lower.prom` made of a flow: its TIR, as the lowered
/// program's codec writes it, or why it did not lower the flow
/// (spec/typed.md §6.87).
pub(crate) type PromTir = Result<Box<[u8]>, Box<str>>;

/// The types of a project (see the module documentation).
#[derive(Debug, Default)]
pub struct Types {
    table: Vec<Type>,
    at: HashMap<Type, TypeId>,
    /// The type of each value of each flow, by its number among the values
    /// of the flow (spec/tir-codec.md §9), in rising order: kept only when
    /// asked for ([`crate::prom_types::decode_values`]), by `prom fmt`.
    values: HashMap<FlowAt, Box<[(u32, TypeId)]>, BuildKey>,
    /// The fields of each declared record type met.
    fields: HashMap<TypeId, Box<[FieldType]>>,
    /// The options of each choice with fields met: the name of each, and
    /// its fields (none for an option without).
    variants: HashMap<TypeId, Box<[VariantOption]>>,
    flows: HashMap<FlowAt, FlowTypes, BuildKey>,
    dyn_id: Option<TypeId>,
    /// The flows where the checker warned that a value that may be missing
    /// is used unchecked (W0280): there the types it worked out may not
    /// hold when the flow runs (spec/typed.md §2.7, §6.6).
    unsound: std::collections::HashSet<FlowAt, BuildKey>,
    /// The TIR `selfhost/lower.prom` made of each flow, written
    /// (spec/tir-codec.md §7), or why it did not lower the flow
    /// (spec/typed.md §6.87).
    prom_tirs: HashMap<FlowAt, PromTir, BuildKey>,
}

/// What a `dyn` value of [`Types::handle`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    Channel,
    Task,
    /// `listen on a` (spec/system.md §13): `for each c in l:` accepts.
    Listener,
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

    #[cfg(test)]
    pub fn dyn_type(&mut self) -> TypeId {
        if let Some(id) = self.dyn_id {
            return id;
        }
        let id = self.intern(Type::Dyn);
        self.dyn_id = Some(id);
        id
    }

    /// The type of each value of flow `f` that lowering typed, by its
    /// number among the flow's values, rising: when they were kept
    /// ([`crate::prom_types::decode_values`]).
    pub fn values(&self, f: FlowAt) -> &[(u32, TypeId)] {
        self.values.get(&f).map_or(&[], |v| &v[..])
    }

    pub(crate) fn set_values(&mut self, f: FlowAt, values: Box<[(u32, TypeId)]>) {
        self.values.insert(f, values);
    }

    /// Notes that the checker warned in `f` of a value that may be missing
    /// and is used unchecked (W0280).
    pub fn set_unsound(&mut self, f: FlowAt) {
        self.unsound.insert(f);
    }

    /// Whether the checker warned in `f` of a value that may be missing and
    /// is used unchecked (W0280): its types may not hold when it runs.
    pub fn is_unsound(&self, f: FlowAt) -> bool {
        self.unsound.contains(&f)
    }

    pub fn flow(&self, f: FlowAt) -> Option<&FlowTypes> {
        self.flows.get(&f)
    }

    /// Notes the TIR `selfhost/lower.prom` made of `f`, or why it made none
    /// (spec/typed.md §6.87).
    pub(crate) fn set_prom_tir(&mut self, f: FlowAt, tir: PromTir) {
        self.prom_tirs.insert(f, tir);
    }

    /// The TIR `selfhost/lower.prom` made of `f`, or why it made none;
    /// `None` when it was not asked to lower `f`.
    pub(crate) fn prom_tir(&self, f: FlowAt) -> Option<&PromTir> {
        self.prom_tirs.get(&f)
    }

    /// The types of the variables of `f`, worked out elsewhere (lowering
    /// written in prom, spec/typed.md §6.82).
    pub(crate) fn set_flow(&mut self, f: FlowAt, ft: FlowTypes) {
        self.flows.insert(f, ft);
    }

    /// The fields of a declared record type, once known.
    pub fn fields(&self, record: TypeId) -> Option<&[FieldType]> {
        self.fields.get(&record).map(|f| &f[..])
    }

    pub fn has_fields(&self, record: TypeId) -> bool {
        self.fields.contains_key(&record)
    }

    #[cfg(test)]
    pub fn set_fields(&mut self, record: TypeId, fields: Vec<FieldType>) {
        self.fields.insert(record, fields.into());
    }

    /// The options of a choice with fields, once known; `None` for a
    /// choice without fields.
    pub fn variant(&self, choice: TypeId) -> Option<&[VariantOption]> {
        self.variants.get(&choice).map(|o| &o[..])
    }

    #[cfg(test)]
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
}

/// Hashes the place of a flow: its module and declaration are distinct
/// already, and small.
#[derive(Default)]
pub struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3);
        }
    }
    fn write_usize(&mut self, n: usize) {
        self.0 = (self.0.rotate_left(29) ^ n as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

type BuildKey = BuildHasherDefault<KeyHasher>;
