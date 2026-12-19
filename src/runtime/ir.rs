//! The intermediate representation (IR) of a flow, and its lowering from
//! the syntax tree. `spec/ir.md` describes it; it is internal, not stable.
//!
//! A flow becomes one list of instructions over numbered registers:
//!
//! - **Registers.** The first ones are the flow's variables, inputs and
//!   loop items (one each, as in [`super::code`]); the others are
//!   temporaries. A temporary read as [`Op::Tmp`] is read once, and the
//!   instruction that reads it takes its value; one read as [`Op::Reg`] is
//!   read several times and cleared by an explicit [`Ins::Clear`].
//! - **Control flow is explicit.** Conditions, `when`, `one of`, loops,
//!   `and`, `or` and `value_or` become jumps between labels (instruction
//!   numbers). A *block* is a run of instructions that only the first is
//!   jumped to, ending with a jump, a return or a failure.
//! - **Operands** are registers, constants or *paths* (a variable and the
//!   names of fields read from it, lent without copying).
//! - **Typed operations** where the types are known in the flow (integers
//!   counted, compared and added); each falls back to the general operation
//!   on other values, so a wrong guess changes nothing but speed. The types
//!   are the checker's ([`crate::types::Types`], spec/typed.md §2.1); the
//!   inference lowering used before them is kept only to check, in debug
//!   builds, that they are never weaker ([`Lower::cross`]).
//! - **Runtime services** (running another flow, asking, `together`,
//!   built-ins, files) are single instructions that call the runtime
//!   (`super::vm`), the future boundary between generated code and the
//!   runtime kernel.
//!
//! Lowering keeps every observable behaviour of the tree interpreter: the
//! order values are worked out in, which error comes first, and what each
//! message says. Where a path is read later than the tree interpreter would
//! read it, it is only when nothing in between can fail or do anything.

use super::code::TextFn;
use super::{Runtime, has_fallback, says};
use crate::ast::*;
use crate::types::{Type, TypeId, Types};
use crate::value::{FieldSchema, Name, Schema, Text, Value, name};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::AtomicU32;

mod live;

/// A register of a frame.
pub(super) type Reg = u32;
/// The number of an instruction, the start of a block.
pub(super) type Label = u32;

/// An operand.
#[derive(Clone, Copy, Debug)]
pub(super) enum Op {
    /// A temporary read once: the instruction takes its value.
    Tmp(Reg),
    /// A temporary read several times (cleared by [`Ins::Clear`]).
    Reg(Reg),
    /// A variable, input or loop item; when it has no value, the name is an
    /// answer of a choice: the constant `label`.
    Var(Reg, u32),
    /// [`Op::Var`] read for the last time (no later instruction reads the
    /// variable before it is set again; see [`live`]): the instruction
    /// takes the value instead of copying it, so a value held by that name
    /// alone stays unshared.
    Move(Reg, u32),
    /// A constant.
    Const(u32),
    /// A variable and fields read from it ([`PathInfo`]), lent.
    Path(u32),
}

/// What lowering needs to know of a value's type: whether typed
/// instructions apply ([`Ty::Int`]) and the shape of a record changed with
/// `with` ([`Ty::Rec`]). Worked out from the checker's types
/// ([`Lower::ty`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ty {
    /// Nothing is known yet (a variable not set anywhere seen so far).
    None,
    Int,
    Num,
    Text,
    Bool,
    List,
    Record,
    /// A record of a declared type: its shape is `Lower::recs[i]`.
    Rec(u32),
    /// A list whose items have the shape `Lower::items[i]`.
    ListOf(u32),
    Table,
    Any,
}

impl Ty {
    fn join(self, other: Ty) -> Ty {
        match (self, other) {
            (Ty::None, t) | (t, Ty::None) => t,
            (a, b) if a == b => a,
            (Ty::Rec(_) | Ty::Record, Ty::Rec(_) | Ty::Record) => Ty::Record,
            (Ty::ListOf(_) | Ty::List, Ty::ListOf(_) | Ty::List) => Ty::List,
            _ => Ty::Any,
        }
    }
}

/// `with` on a record of a declared type: the field set, and what it takes
/// for the record to keep the shape it has (see [`Ins::UpdateField`]).
pub(super) struct UpdateInfo {
    pub name: Name,
    /// The key of the record's shape, and the shape of the field (`None`
    /// when the type does not declare it: any value keeps the shape).
    pub keep: Option<(u64, Option<FieldSchema>)>,
}

/// `x.a.b`: a variable (or loop item, or input) and the fields read from
/// it. When the variable has no value, the whole is `unset`.
pub(super) struct PathInfo {
    pub slot: Reg,
    /// Each field, and where it was found last time (see
    /// [`crate::value::Fields::get_hinted`]).
    pub names: Box<[(Name, AtomicU32)]>,
    /// A constant (an option of a choice with fields written without
    /// fields), or an error message.
    pub unset: Result<u32, u32>,
}

/// The built-ins with a fixed number of values.
#[derive(Clone, Copy, Debug)]
pub(super) enum Builtin {
    Count,
    Keys,
    /// `sum(list, field)`: the field's name (a text).
    Sum(u32),
    ReadFile,
    First,
    Last,
    Part,
    Item,
    /// `sort(list)` or `sort(list, field)`: the field's name (a text).
    Sort(Option<u32>),
    Div,
    Rem,
    /// The built-ins that only look at their values: the name (a text).
    Text(TextFn, u32),
}

/// What `when` or `one of` with only written answers jumps to: the label for
/// each text, the first one written winning.
pub(super) struct SwitchInfo {
    pub small: Box<[(Text, Label)]>,
    pub map: HashMap<Box<str>, Label, BuildFnv>,
    /// The short texts of `map` (kept in a value itself), by their two
    /// words ([`Text::words`]), in a table of a power of two places found
    /// by [`word_slot`]: each place holds the words and the label plus 1,
    /// or 0 when empty. A short text is looked up here; a long one in
    /// `map`.
    pub words: Box<[([u64; 2], u32)]>,
    pub default: Label,
}

/// Where the probe for `w` starts in a table of `len` places (a power of
/// two) of [`SwitchInfo::words`].
#[inline(always)]
pub(super) fn word_slot(w: [u64; 2], len: usize) -> usize {
    let h = (w[0].wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ w[1]).wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
    (h >> 32) as usize & (len - 1)
}

/// The table of [`SwitchInfo::words`] for the texts of `map`.
fn word_table(map: &HashMap<Box<str>, Label, BuildFnv>) -> Box<[([u64; 2], u32)]> {
    let short: Vec<([u64; 2], Label)> = map
        .iter()
        .filter_map(|(t, &l)| Text::from(&**t).words().map(|w| (w, l)))
        .collect();
    if short.is_empty() {
        return Box::new([]);
    }
    let len = (short.len() * 2).next_power_of_two();
    let mut table = vec![([0u64; 2], 0u32); len];
    for (w, l) in short {
        let mut at = word_slot(w, len);
        while table[at].1 != 0 {
            at = (at + 1) & (len - 1);
        }
        table[at] = (w, l + 1);
    }
    table.into()
}

/// `{ ... }`: the values in written order, then the fields of the record in
/// the order of their names, each the value with that number or `kind`.
pub(super) struct RecordInfo {
    /// No value is a path (so reading them cannot fail), and each is used
    /// by one field: the fields can be read in the order of their names.
    pub direct: bool,
    pub values: Box<[Op]>,
    pub layout: Box<[(Name, Option<usize>)]>,
    pub kind: Option<Value>,
    /// For each value, the field it goes to ([`NO_FIELD`] for a value a
    /// later one of the same name replaces), so that each goes straight to
    /// its place as it is worked out; empty for a record of more than 64
    /// fields (see [`places`]).
    pub place: Box<[u32]>,
}

/// In [`RecordInfo::place`]: the value goes to no field.
pub(super) const NO_FIELD: u32 = u32::MAX;

/// [`RecordInfo::place`] for `values` values and the fields `layout`.
pub(super) fn places(values: usize, layout: &[(Name, Option<usize>)]) -> Box<[u32]> {
    if layout.len() > 64 {
        return Box::new([]);
    }
    let mut place = vec![NO_FIELD; values];
    for (j, (_, from)) in layout.iter().enumerate() {
        if let Some(i) = *from {
            if place[i] != NO_FIELD {
                return Box::new([]);
            }
            place[i] = j as u32;
        }
    }
    place.into()
}

pub(super) struct CallInfo {
    /// The flow run: its module, the place of its declaration in the module,
    /// and its number in the project's cache.
    pub module: usize,
    pub decl: usize,
    pub id: u32,
    /// The values after `with`, in written order.
    pub args: Box<[Op]>,
    pub inputs: Box<[From]>,
    /// For each value after `with`, the input it gives (`None` when a
    /// later value gives the same input).
    pub arg_input: Box<[Option<u32>]>,
}

#[derive(Clone, Copy)]
pub(super) enum From {
    /// The value after `with` with that number.
    Arg(usize),
    /// The variable of the same name, if there is one.
    Name(Option<Reg>),
}

/// An input of a flow run in place: its register, its name, its shape,
/// what a value that has the shape remembers, and the values that fit it
/// as they are.
pub(super) type InlineInput = (Reg, String, Schema, Option<u64>, Fits);

/// The branches of a `together`: where the value of each goes, and its
/// block.
pub(super) type Branches = Box<[(Reg, Label)]>;

/// A flow run in place: its inputs, as the runtime checks them when it
/// starts a flow.
pub(super) struct InlineInfo {
    pub flow: String,
    /// The register of each input, its name, its shape, what a value that
    /// has the shape remembers, and the values that fit it as they are.
    pub inputs: Box<[InlineInput]>,
    /// The same, as the virtual machine checks them first: the register,
    /// what a value of the shape remembers, and the values that fit as they
    /// are (kept apart, so that the check reads little memory).
    pub fast: Box<[(Reg, Option<u64>, Fits)]>,
}

/// One `ask`, with what it needs from the tree (owned, so that the IR can be
/// kept in the project).
pub(super) struct AskInfo {
    pub name: String,
    pub prompt: String,
    pub answer: TypeRef,
    pub using: Option<String>,
    pub with: Vec<QualName>,
    pub fallback: bool,
    pub about: AskAbout,
}

pub(super) enum AskAbout {
    Given(Box<[(String, Op)]>),
    Inputs(Box<[(String, Option<Reg>)]>),
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Ins {
    /// `dst = a`.
    Mov {
        dst: Reg,
        a: Op,
    },
    /// `dst` has no value.
    Clear {
        dst: Reg,
    },
    /// Registers `from` to `to` (not included) have no value.
    ClearRange {
        from: Reg,
        to: Reg,
    },
    /// `dst` is what `src` is, or has no value when `src` has none.
    Copy {
        dst: Reg,
        src: Reg,
    },
    /// The start of a flow run in place ([`InlineInfo`]): fails when flows
    /// run too deep or an input has no value, and gives each input its
    /// declared shape (a runtime service).
    Inputs {
        info: u32,
    },
    /// Reads `a` (which may fail) and forgets it.
    Drop {
        a: Op,
    },
    /// Fails with the message `msg` (a text).
    Fail {
        msg: u32,
    },
    /// `base.name` of a value that is not a variable.
    Field {
        dst: Reg,
        a: Op,
        name: u32,
    },
    Index {
        dst: Reg,
        a: Op,
        b: Op,
    },
    Has {
        dst: Reg,
        a: Op,
        b: Op,
    },
    Neg {
        dst: Reg,
        a: Op,
    },
    /// `a is "text"` (`eq`) or `a is not "text"`, as a value.
    IsText {
        dst: Reg,
        a: Op,
        text: u32,
        eq: bool,
    },
    /// The operators that compare, and `-`, `*`, `/`.
    Bin {
        op: BinOp,
        dst: Reg,
        a: Op,
        b: Op,
    },
    /// `a + b`: joins texts and lists in place when `a` is a temporary.
    Add {
        dst: Reg,
        a: Op,
        b: Op,
    },
    /// `a + b`, `a - b`, `a * b` on integers (else as `Add` and `Bin`).
    AddInt {
        dst: Reg,
        a: Op,
        b: Op,
    },
    SubInt {
        dst: Reg,
        a: Op,
        b: Op,
    },
    MulInt {
        dst: Reg,
        a: Op,
        b: Op,
    },
    /// `slot = slot + a`, `slot` having a value: appends in place.
    Append {
        slot: Reg,
        a: Op,
    },
    Call {
        f: Builtin,
        dst: Reg,
        args: [Op; 3],
    },
    /// A built-in that only looks at its values, given any number of them.
    CallN {
        f: TextFn,
        name: u32,
        dst: Reg,
        args: u32,
    },
    /// Fails unless `a` is a whole number, or text (`what` names the
    /// operation, a text).
    NeedInt {
        a: Op,
        what: u32,
    },
    NeedText {
        a: Op,
        what: u32,
    },
    List {
        dst: Reg,
        items: u32,
    },
    Record {
        dst: Reg,
        rec: u32,
    },
    /// Fails unless `a` is a record (`with`, when the fields are worked out
    /// before the record is read; see [`Ins::UpdateStart`]).
    NeedRecord {
        a: Op,
    },
    /// `dst = a`, which must be a record (`with`).
    UpdateStart {
        dst: Reg,
        a: Op,
    },
    /// A field of the record in `dst` is `a` ([`UpdateInfo`]). A record
    /// known to have the shape of its declared type keeps it when the value
    /// fits the field, so it is not checked again when given to a flow.
    UpdateField {
        dst: Reg,
        upd: u32,
        a: Op,
    },
    /// `add a to list`.
    Push {
        list: Option<Reg>,
        name: u32,
        a: Op,
    },
    /// `set table[key] to a`.
    SetEntry {
        table: Option<Reg>,
        name: u32,
        key: Op,
        a: Op,
    },
    /// `remove key from table`.
    Remove {
        table: Option<Reg>,
        name: u32,
        key: Op,
    },
    /// Runs another flow (a runtime service).
    Run {
        dst: Reg,
        call: u32,
    },
    /// Asks the AI (a runtime service).
    Ask {
        dst: Reg,
        ask: u32,
    },
    /// Runs the branches of `together` (a runtime service): each branch is
    /// a block of this flow that ends with `Ret`, and its value goes to its
    /// register.
    Together {
        t: u32,
    },
    // ----- control flow -----
    Jmp {
        to: Label,
    },
    /// On `a`, which must be yes/no.
    Br {
        a: Op,
        t: Label,
        f: Label,
    },
    BrCmp {
        op: BinOp,
        a: Op,
        b: Op,
        t: Label,
        f: Label,
    },
    /// `BrCmp` on two integers (else as `BrCmp`).
    BrCmpInt {
        op: BinOp,
        a: Op,
        b: Op,
        t: Label,
        f: Label,
    },
    BrText {
        a: Op,
        text: u32,
        eq: bool,
        t: Label,
        f: Label,
    },
    BrEq {
        a: Op,
        b: Op,
        t: Label,
        f: Label,
    },
    /// `a is one of b` where `b` is one value (a list, or not).
    BrIn {
        a: Op,
        b: Op,
        t: Label,
        f: Label,
    },
    BrMissing {
        a: Op,
        t: Label,
        f: Label,
    },
    /// On whether `slot` has a value.
    BrSet {
        slot: Reg,
        t: Label,
        f: Label,
    },
    /// To the label of the text `a` is ([`SwitchInfo`]).
    Switch {
        a: Op,
        table: u32,
    },
    /// `no when matched a`.
    NoMatch {
        a: Op,
    },
    /// `for each` over a list: `list = a`, `at = 0`.
    IterStart {
        list: Reg,
        at: Reg,
        a: Op,
    },
    /// The next item into `item`, or to `exit`.
    IterNext {
        list: Reg,
        at: Reg,
        item: Reg,
        exit: Label,
    },
    /// `for each n from ... to ...`: the next number into `item`, or to
    /// `exit`. `cur` and `end` hold whole numbers (`cur` none once past
    /// the end).
    RangeNext {
        cur: Reg,
        end: Reg,
        item: Reg,
        exit: Label,
    },
    /// One more round of `repeat while`: fails with `msg` past the limit.
    Tick {
        counter: Reg,
        limit: u64,
        msg: u32,
    },
    Ret {
        a: Op,
    },
    Stop {
        a: Op,
    },
}

/// The values that fit an input's type as they are, without looking further.
#[derive(Clone, Copy, Debug)]
pub(super) enum Fits {
    Text,
    Int,
    Bool,
    /// Others: the shape a list or record remembers, or `conform`.
    Other,
}

/// A flow lowered to IR.
pub(super) struct Ir {
    /// The flow: its module and its place among the module's declarations.
    pub module: usize,
    pub decl: usize,
    pub regs: u32,
    /// The registers of the variables and inputs come first (then those of
    /// loop items, then temporaries): how many.
    pub vars: u32,
    pub inputs: Box<[Reg]>,
    /// Each input has a register of its own (no two inputs of one name).
    pub distinct_inputs: bool,
    /// For each input, the values that fit its type as they are.
    pub fits: Box<[Fits]>,
    /// The shape of each input, and what a value that has it remembers.
    pub schemas: Box<[(Schema, Option<u64>)]>,
    pub code: Box<[Ins]>,
    pub consts: Box<[Value]>,
    pub texts: Box<[Text]>,
    pub names: Box<[Name]>,
    pub updates: Box<[UpdateInfo]>,
    pub paths: Box<[PathInfo]>,
    pub lists: Box<[Box<[Op]>]>,
    pub records: Box<[RecordInfo]>,
    pub calls: Box<[CallInfo]>,
    pub asks: Box<[AskInfo]>,
    pub switches: Box<[SwitchInfo]>,
    /// For each `together`: each branch's register and block.
    pub togethers: Box<[Branches]>,
    pub inlines: Box<[InlineInfo]>,
    /// The flow compiled to native code, once the native engine first runs
    /// it (`None`: it runs on the virtual machine). See [`super::native`].
    #[cfg_attr(not(prom_native), allow(dead_code))]
    pub native: std::sync::OnceLock<Option<super::native::NativeFn>>,
}

impl Ir {
    /// Checks what the virtual machine relies on without checking it as
    /// it runs (it reaches registers by address, see `vm::frame_at`):
    /// every register an instruction, an operand or a table of the IR
    /// names is one of the frame's `regs`, and every label is an
    /// instruction. Run once for each flow, when its IR is made (release
    /// builds too); an error names the first thing out of place.
    pub(super) fn verify(&self) -> Result<(), String> {
        let n = self.regs;
        let code = self.code.len() as u32;
        let reg = |r: Reg, what: &str| -> Result<(), String> {
            match r < n {
                true => Ok(()),
                false => Err(format!("{what} names register {r}, of {n}")),
            }
        };
        let op = |o: Op, what: &str| -> Result<(), String> {
            match o {
                Op::Tmp(r) | Op::Reg(r) | Op::Var(r, _) | Op::Move(r, _) => reg(r, what),
                Op::Const(_) => Ok(()),
                Op::Path(p) => match self.paths.get(p as usize) {
                    Some(info) => reg(info.slot, what),
                    None => Err(format!("{what} names path {p}, of {}", self.paths.len())),
                },
            }
        };
        let label = |l: Label, what: &str| -> Result<(), String> {
            match l < code {
                true => Ok(()),
                false => Err(format!("{what} jumps to {l}, of {code} instructions")),
            }
        };
        let table = |i: u32, len: usize, what: &str| -> Result<(), String> {
            match (i as usize) < len {
                true => Ok(()),
                false => Err(format!("{what} names entry {i}, of {len}")),
            }
        };
        for &r in self.inputs.iter() {
            reg(r, "an input")?;
        }
        for p in self.paths.iter() {
            reg(p.slot, "a path")?;
        }
        for l in self.lists.iter() {
            for &o in l.iter() {
                op(o, "an item of a list")?;
            }
        }
        for r in self.records.iter() {
            for &o in r.values.iter() {
                op(o, "a value of a record")?;
            }
        }
        for c in self.calls.iter() {
            for &o in c.args.iter() {
                op(o, "a value given to a flow")?;
            }
            for f in c.inputs.iter() {
                if let From::Name(Some(r)) = *f {
                    reg(r, "an input given by name")?;
                }
            }
        }
        for a in self.asks.iter() {
            match &a.about {
                AskAbout::Given(list) => {
                    for (_, o) in list.iter() {
                        op(*o, "a value asked about")?;
                    }
                }
                AskAbout::Inputs(list) => {
                    for (_, r) in list.iter() {
                        if let Some(r) = *r {
                            reg(r, "an input asked about")?;
                        }
                    }
                }
            }
        }
        for t in self.togethers.iter() {
            for &(r, l) in t.iter() {
                reg(r, "a branch of `together`")?;
                label(l, "a branch of `together`")?;
            }
        }
        for i in self.inlines.iter() {
            for (r, ..) in i.inputs.iter() {
                reg(*r, "an input of a flow run in place")?;
            }
            for (r, ..) in i.fast.iter() {
                reg(*r, "an input of a flow run in place")?;
            }
        }
        for s in self.switches.iter() {
            label(s.default, "a switch")?;
            for (_, l) in s.small.iter() {
                label(*l, "a switch")?;
            }
            for l in s.map.values() {
                label(*l, "a switch")?;
            }
            for (_, l) in s.words.iter() {
                if *l != 0 {
                    label(*l - 1, "a switch")?;
                }
            }
        }
        // Every instruction, each kind named (a new one must be added here).
        for (at, ins) in self.code.iter().enumerate() {
            let what = "it";
            let check = || -> Result<(), String> {
                match *ins {
                    Ins::Mov { dst, a } | Ins::Neg { dst, a } | Ins::UpdateStart { dst, a } => {
                        reg(dst, what)?;
                        op(a, what)?;
                    }
                    Ins::Field { dst, a, .. }
                    | Ins::IsText { dst, a, .. }
                    | Ins::UpdateField { dst, a, .. } => {
                        reg(dst, what)?;
                        op(a, what)?;
                    }
                    Ins::Clear { dst } => reg(dst, what)?,
                    Ins::ClearRange { from, to } => {
                        if from > to || to > n {
                            return Err(format!("{what} clears {from}..{to}, of {n}"));
                        }
                    }
                    Ins::Copy { dst, src } => {
                        reg(dst, what)?;
                        reg(src, what)?;
                    }
                    Ins::Inputs { info } => table(info, self.inlines.len(), what)?,
                    Ins::Drop { a }
                    | Ins::NeedInt { a, .. }
                    | Ins::NeedText { a, .. }
                    | Ins::NeedRecord { a }
                    | Ins::NoMatch { a }
                    | Ins::Ret { a }
                    | Ins::Stop { a } => op(a, what)?,
                    Ins::Fail { .. } => {}
                    Ins::Index { dst, a, b }
                    | Ins::Has { dst, a, b }
                    | Ins::Bin { dst, a, b, .. }
                    | Ins::Add { dst, a, b }
                    | Ins::AddInt { dst, a, b }
                    | Ins::SubInt { dst, a, b }
                    | Ins::MulInt { dst, a, b } => {
                        reg(dst, what)?;
                        op(a, what)?;
                        op(b, what)?;
                    }
                    Ins::Append { slot, a } => {
                        reg(slot, what)?;
                        op(a, what)?;
                    }
                    Ins::Call { dst, args, .. } => {
                        reg(dst, what)?;
                        for o in args {
                            op(o, what)?;
                        }
                    }
                    Ins::CallN { dst, args, .. } => {
                        reg(dst, what)?;
                        table(args, self.lists.len(), what)?;
                    }
                    Ins::List { dst, items } => {
                        reg(dst, what)?;
                        table(items, self.lists.len(), what)?;
                    }
                    Ins::Record { dst, rec } => {
                        reg(dst, what)?;
                        table(rec, self.records.len(), what)?;
                    }
                    Ins::Push { list, a, .. } => {
                        if let Some(r) = list {
                            reg(r, what)?;
                        }
                        op(a, what)?;
                    }
                    Ins::SetEntry {
                        table: t, key, a, ..
                    } => {
                        if let Some(r) = t {
                            reg(r, what)?;
                        }
                        op(key, what)?;
                        op(a, what)?;
                    }
                    Ins::Remove { table: t, key, .. } => {
                        if let Some(r) = t {
                            reg(r, what)?;
                        }
                        op(key, what)?;
                    }
                    Ins::Run { dst, call } => {
                        reg(dst, what)?;
                        table(call, self.calls.len(), what)?;
                    }
                    Ins::Ask { dst, ask } => {
                        reg(dst, what)?;
                        table(ask, self.asks.len(), what)?;
                    }
                    Ins::Together { t } => table(t, self.togethers.len(), what)?,
                    Ins::Jmp { to } => label(to, what)?,
                    Ins::Br { a, t, f }
                    | Ins::BrText { a, t, f, .. }
                    | Ins::BrMissing { a, t, f } => {
                        op(a, what)?;
                        label(t, what)?;
                        label(f, what)?;
                    }
                    Ins::BrCmp { a, b, t, f, .. }
                    | Ins::BrCmpInt { a, b, t, f, .. }
                    | Ins::BrEq { a, b, t, f }
                    | Ins::BrIn { a, b, t, f } => {
                        op(a, what)?;
                        op(b, what)?;
                        label(t, what)?;
                        label(f, what)?;
                    }
                    Ins::BrSet { slot, t, f } => {
                        reg(slot, what)?;
                        label(t, what)?;
                        label(f, what)?;
                    }
                    Ins::Switch { a, table: s } => {
                        op(a, what)?;
                        table(s, self.switches.len(), what)?;
                    }
                    Ins::IterStart { list, at, a } => {
                        reg(list, what)?;
                        reg(at, what)?;
                        op(a, what)?;
                    }
                    Ins::IterNext {
                        list,
                        at,
                        item,
                        exit,
                    } => {
                        reg(list, what)?;
                        reg(at, what)?;
                        reg(item, what)?;
                        label(exit, what)?;
                    }
                    Ins::RangeNext {
                        cur,
                        end,
                        item,
                        exit,
                    } => {
                        reg(cur, what)?;
                        reg(end, what)?;
                        reg(item, what)?;
                        label(exit, what)?;
                    }
                    Ins::Tick { counter, .. } => reg(counter, what)?,
                }
                Ok(())
            };
            check().map_err(|e| format!("instruction {at} ({ins:?}): {e}"))?;
        }
        Ok(())
    }
}

/// FNV-1a: texts in a switch, and names, are short.
#[derive(Default, Clone, Copy)]
pub(super) struct BuildFnv;

pub(super) struct Fnv(u64);

impl std::hash::BuildHasher for BuildFnv {
    type Hasher = Fnv;
    fn build_hasher(&self) -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
}

impl std::hash::Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3);
        }
    }
}

/// A flow of at most this many instructions that runs no other flow is run
/// in place.
const INLINE_MAX: usize = 48;

/// Whether `stmts` run no other flow, ask nothing and have no `together`.
fn leaf(stmts: &[Stmt]) -> bool {
    stmts.iter().all(|s| match s {
        Stmt::Ask(_) | Stmt::HandOver { .. } | Stmt::Together { .. } => false,
        Stmt::Set { value, .. } | Stmt::Add { value, .. } => leaf_expr(value),
        Stmt::SetEntry { key, value, .. } => leaf_expr(key) && leaf_expr(value),
        Stmt::Remove { key, .. } => leaf_expr(key),
        Stmt::If {
            cond,
            then,
            otherwise,
            ..
        } => leaf_expr(cond) && leaf(then) && otherwise.as_deref().is_none_or(leaf),
        Stmt::When(g) => {
            leaf_expr(&g.subject)
                && g.arms
                    .iter()
                    .all(|a| a.values.iter().all(leaf_expr) && leaf(&a.body))
                && g.otherwise.as_deref().is_none_or(leaf)
        }
        Stmt::ForEach { iter, body, .. } => leaf_expr(iter) && leaf(body),
        Stmt::ForRange { from, to, body, .. } => leaf_expr(from) && leaf_expr(to) && leaf(body),
        Stmt::RepeatWhile { cond, body, .. } => leaf_expr(cond) && leaf(body),
        Stmt::Finish { value, .. } => value.as_ref().is_none_or(leaf_expr),
        Stmt::Stop { message, .. } => leaf_expr(message),
        Stmt::Expr(e) => leaf_expr(e),
    })
}

fn leaf_expr(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Run(_) => false,
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::Missing
        | ExprKind::Var(_)
        | ExprKind::NewTable(_) => true,
        ExprKind::Field(b, _) | ExprKind::Unary(_, b) => leaf_expr(b),
        ExprKind::Index(a, b) | ExprKind::Has(a, b) | ExprKind::Binary(_, a, b) => {
            leaf_expr(a) && leaf_expr(b)
        }
        ExprKind::Call(f, args) => leaf_expr(f) && args.iter().all(leaf_expr),
        ExprKind::OneOf { value, items, .. } => leaf_expr(value) && items.iter().all(leaf_expr),
        ExprKind::List(items) => items.iter().all(leaf_expr),
        ExprKind::Record { fields, .. } => fields.iter().all(|(_, v)| leaf_expr(v)),
        ExprKind::Update(b, fields) => leaf_expr(b) && fields.iter().all(|(_, v)| leaf_expr(v)),
    }
}

/// Up to this many texts, a switch compares them one by one.
const SMALL_SWITCH: usize = 6;

struct Lower<'r, 'p, 'a> {
    rt: &'r Runtime<'p, 'a>,
    m: usize,
    flow: &'p FlowDecl,
    vars: HashMap<&'p str, Reg, BuildFnv>,
    /// The checker's types (spec/typed.md §2.1).
    types: &'p Types,
    /// Whether every type lowering asks for is checked against the
    /// inference lowering did before it had the checker's types
    /// ([`Lower::legacy_ty`]): never weaker. Debug builds, or
    /// `PROM_TYPES_CHECK=1`.
    cross: bool,
    /// Lowering with the types it inferred, not the checker's (tests only:
    /// [`Runtime::lower_every_flow`]).
    legacy: bool,
    /// For [`Lower::cross`]: the type inferred of each variable.
    var_ty: HashMap<&'p str, Ty, BuildFnv>,
    /// The loop items around, innermost last; with [`Lower::cross`], the
    /// type inferred of each.
    loops: Vec<(&'p str, Reg, Ty)>,
    slots: u32,
    /// The next free temporary, and the most used.
    next: u32,
    top: u32,
    code: Vec<Ins>,
    /// Where each label is, once placed.
    labels: Vec<u32>,
    /// Where the last label was placed: labels are placed in order.
    last_place: u32,
    consts: Vec<Value>,
    texts: Vec<Text>,
    text_at: HashMap<String, u32, BuildFnv>,
    names: Vec<Name>,
    updates: Vec<UpdateInfo>,
    /// The shapes of the record types met ([`Ty::Rec`]).
    recs: RefCell<Vec<Schema>>,
    /// The shapes of the items of lists ([`Ty::ListOf`]).
    items: RefCell<Vec<Schema>>,
    paths: Vec<PathInfo>,
    lists: Vec<Box<[Op]>>,
    records: Vec<RecordInfo>,
    calls: Vec<CallInfo>,
    asks: Vec<AskInfo>,
    switches: Vec<SwitchInfo>,
    togethers: Vec<Branches>,
    inlines: Vec<InlineInfo>,
    /// The constant of each answer written as a name.
    label_at: HashMap<String, u32, BuildFnv>,
}

const UNPLACED: u32 = u32::MAX;

impl<'p, 'a> Runtime<'p, 'a> {
    /// Lowers `flow` (declaration `decl` of module `m`) to IR.
    pub(super) fn lower(&self, m: usize, decl: usize, flow: &'p FlowDecl) -> Ir {
        self.lower_with(m, decl, flow, false)
    }

    /// [`Runtime::lower`]; with `legacy`, with the types lowering inferred
    /// before it had the checker's (to measure what they gain, in tests).
    fn lower_with(&self, m: usize, decl: usize, flow: &'p FlowDecl, legacy: bool) -> Ir {
        let types = self.checked_types();
        let mut l = Lower {
            rt: self,
            m,
            flow,
            vars: HashMap::default(),
            types,
            cross: legacy || cross_check(),
            legacy,
            var_ty: HashMap::default(),
            loops: vec![],
            slots: 0,
            next: 0,
            top: 0,
            code: vec![],
            labels: vec![],
            last_place: u32::MAX,
            consts: vec![],
            texts: vec![],
            text_at: HashMap::default(),
            names: vec![],
            updates: vec![],
            recs: RefCell::new(vec![]),
            items: RefCell::new(vec![]),
            paths: vec![],
            lists: vec![],
            records: vec![],
            calls: vec![],
            asks: vec![],
            switches: vec![],
            togethers: vec![],
            inlines: vec![],
            label_at: HashMap::default(),
        };
        // Constant 0 is `missing`: the operand of unused places.
        l.konst(Value::Missing);
        let inputs: Vec<Reg> = flow.inputs.iter().map(|i| l.var(&i.name.name)).collect();
        l.declare(&flow.body);
        if l.cross {
            l.infer();
        }
        // Every loop gets its own slot as the body is lowered; temporaries
        // come after all of them, so they are counted first.
        let vars = l.slots;
        l.slots += count_loops(&flow.body);
        l.next = l.slots;
        l.top = l.slots;
        let mut loop_slot = l.slots - count_loops(&flow.body);
        l.block(&flow.body, &mut loop_slot);
        match &flow.gives {
            None => {
                let c = l.konst(Value::Missing);
                l.emit(Ins::Ret { a: Op::Const(c) });
            }
            Some(_) => {
                let msg = l.text(&format!("flow `{}` ended without `finish`", flow.name.name));
                l.emit(Ins::Fail { msg });
            }
        }
        let ir = l.finish(decl, vars, inputs);
        // A debugging aid (spec/ir.md): the instructions of the flows named.
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(names) = std::env::var("PROM_IR_DUMP")
            && names.split(',').any(|n| n == flow.name.name)
        {
            eprintln!("flow {} ({} registers):", flow.name.name, ir.regs);
            for (i, c) in ir.code.iter().enumerate() {
                eprintln!("{i:5}  {c:?}");
            }
        }
        // The typed IR of the flow (spec/typed.md §2.7): made only here,
        // when asked; no engine runs it yet.
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(names) = std::env::var("PROM_TIR_DUMP")
            && names.split(',').any(|n| n == flow.name.name)
        {
            let layouts = crate::typed::Layouts::new(self.checked_types());
            let tir = self.tir_owned(m, decl, &layouts);
            eprint!("{}", tir.dump(self.checked_types(), &layouts, self.p));
        }
        // The same for the checker's types of the flow's names
        // (spec/typed.md §2.1).
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(names) = std::env::var("PROM_TYPES_DUMP")
            && names.split(',').any(|n| n == flow.name.name)
        {
            eprint!("{}", self.types_dump(flow));
        }
        ir
    }

    /// Lowers every flow of the project and gives how many, with how many
    /// instructions each kind of typed instruction got: in debug builds the
    /// checker's types are checked against lowering's own inference on each
    /// ([`Lower::cross`]). For tests (`tests/types.rs`).
    #[doc(hidden)]
    pub fn lower_every_flow(&self, legacy: bool) -> (usize, BTreeMap<&'static str, usize>) {
        let mut flows = 0;
        let mut typed = BTreeMap::new();
        for (m, module) in self.p.modules.iter().enumerate() {
            for (d, decl) in module.ast.decls.iter().enumerate() {
                if let Decl::Flow(f) = decl {
                    let ir = self.lower_with(m, d, f, legacy);
                    flows += 1;
                    for ins in ir.code.iter() {
                        let kind = match ins {
                            Ins::AddInt { .. } => "AddInt",
                            Ins::SubInt { .. } => "SubInt",
                            Ins::MulInt { .. } => "MulInt",
                            Ins::BrCmpInt { .. } => "BrCmpInt",
                            Ins::UpdateField { upd, .. }
                                if ir.updates[*upd as usize].keep.is_some() =>
                            {
                                "UpdateField (shape kept)"
                            }
                            _ => continue,
                        };
                        *typed.entry(kind).or_default() += 1;
                    }
                }
            }
        }
        (flows, typed)
    }

    /// The IR of every flow of the project, written out: its instructions,
    /// constants and what each `with` keeps, flow by flow, in the order they
    /// are declared (`--selfhost=compare` lowers with each checker's types,
    /// spec/typed.md §6.56).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn ir_dump(&self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        for (m, module) in self.p.modules.iter().enumerate() {
            for (d, decl) in module.ast.decls.iter().enumerate() {
                if let Decl::Flow(f) = decl {
                    let ir = self.lower(m, d, f);
                    let _ = writeln!(out, "ir flow {} ({} registers):", f.name.name, ir.regs);
                    for (i, c) in ir.code.iter().enumerate() {
                        let _ = writeln!(out, "{i:5}  {c:?}");
                    }
                    for (i, c) in ir.consts.iter().enumerate() {
                        let _ = writeln!(out, "  const {i}: {c:?}");
                    }
                    for (i, u) in ir.updates.iter().enumerate() {
                        let keep = u.keep.as_ref().map(|(k, f)| (k, f.is_some()));
                        let _ = writeln!(out, "  with {i}: {} keeps {keep:?}", u.name.as_str());
                    }
                }
            }
        }
        out
    }

    /// What `PROM_TYPES_DUMP` prints for `flow`: the type of each input
    /// and variable, and how many reads may find a variable without a value.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn types_dump(&self, flow: &FlowDecl) -> String {
        let types = self.checked_types();
        let mut out = format!("types of flow {}:\n", flow.name.name);
        match types.flow(flow) {
            Some(ft) => {
                for (n, t) in &ft.inputs {
                    out.push_str(&format!("  input {n}: {}\n", types.show(*t, self.p)));
                }
                for (n, t) in &ft.vars {
                    out.push_str(&format!("  {n}: {}\n", types.show(*t, self.p)));
                }
                out.push_str(&format!(
                    "  reads that may find no value: {}\n",
                    ft.maybe_unset_count()
                ));
            }
            None => out.push_str("  (not checked)\n"),
        }
        out
    }
}

/// Whether lowering checks the checker's types against its own inference
/// ([`Lower::cross`]).
fn cross_check() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        cfg!(debug_assertions)
            || *ON.get_or_init(|| std::env::var("PROM_TYPES_CHECK").is_ok_and(|v| v == "1"))
    }
    #[cfg(target_arch = "wasm32")]
    cfg!(debug_assertions)
}

/// How many loops `stmts` has, nested ones included.
fn count_loops(stmts: &[Stmt]) -> u32 {
    stmts
        .iter()
        .map(|s| match s {
            Stmt::ForEach { body, .. } | Stmt::ForRange { body, .. } => 1 + count_loops(body),
            Stmt::RepeatWhile { body, .. } => count_loops(body),
            Stmt::If {
                then, otherwise, ..
            } => count_loops(then) + otherwise.as_deref().map_or(0, count_loops),
            Stmt::When(g) => {
                g.arms.iter().map(|a| count_loops(&a.body)).sum::<u32>()
                    + g.otherwise.as_deref().map_or(0, count_loops)
            }
            _ => 0,
        })
        .sum()
}

impl<'p> Lower<'_, 'p, '_> {
    fn finish(mut self, decl: usize, vars: u32, inputs: Vec<Reg>) -> Ir {
        // Labels become instruction numbers.
        let labels = std::mem::take(&mut self.labels);
        let at = |l: Label| {
            let to = labels[l as usize];
            debug_assert!(to != UNPLACED, "a label never placed");
            to
        };
        for ins in &mut self.code {
            match ins {
                Ins::Jmp { to } => *to = at(*to),
                Ins::Br { t, f, .. }
                | Ins::BrCmp { t, f, .. }
                | Ins::BrCmpInt { t, f, .. }
                | Ins::BrText { t, f, .. }
                | Ins::BrEq { t, f, .. }
                | Ins::BrIn { t, f, .. }
                | Ins::BrMissing { t, f, .. }
                | Ins::BrSet { t, f, .. } => {
                    *t = at(*t);
                    *f = at(*f);
                }
                Ins::IterNext { exit, .. } | Ins::RangeNext { exit, .. } => *exit = at(*exit),
                _ => {}
            }
        }
        for s in &mut self.switches {
            for (_, l) in s.small.iter_mut() {
                *l = at(*l);
            }
            for l in s.map.values_mut() {
                *l = at(*l);
            }
            s.default = at(s.default);
        }
        for t in &mut self.togethers {
            for (_, l) in t.iter_mut() {
                *l = at(*l);
            }
        }
        self.tidy();
        self.moves();
        let rt = self.rt;
        let schemas: Box<[(Schema, Option<u64>)]> = self
            .flow
            .inputs
            .iter()
            .map(|i| {
                let s = rt.input_schema_in(self.m, i, true);
                let key = s.shape_key();
                (s, key)
            })
            .collect();
        let fits = schemas
            .iter()
            .map(|(s, _)| match s {
                Schema::Text => Fits::Text,
                Schema::Integer => Fits::Int,
                Schema::Bool => Fits::Bool,
                _ => Fits::Other,
            })
            .collect();
        let mut seen = inputs.clone();
        seen.sort_unstable();
        seen.dedup();
        // The labels are where they end up only now.
        for s in &mut self.switches {
            s.words = word_table(&s.map);
        }
        let flow = &self.flow.name.name;
        let ir = Ir {
            distinct_inputs: seen.len() == inputs.len(),
            fits,
            module: self.m,
            decl,
            regs: self.top,
            vars,
            inputs: inputs.into(),
            schemas,
            code: self.code.into(),
            consts: self.consts.into(),
            texts: self.texts.into(),
            names: self.names.into(),
            updates: self.updates.into(),
            paths: self.paths.into(),
            lists: self.lists.into(),
            records: self.records.into(),
            calls: self.calls.into(),
            asks: self.asks.into(),
            switches: self.switches.into(),
            togethers: self.togethers.into(),
            inlines: self.inlines.into(),
            native: Default::default(),
        };
        // The virtual machine reaches registers without checking bounds:
        // a register out of the frame is a bug of lowering, caught here.
        if let Err(e) = ir.verify() {
            panic!("the IR of flow `{flow}` is not sound: {e}");
        }
        ir
    }

    // ----- registers, constants, labels -----

    fn var(&mut self, name: &'p str) -> Reg {
        if let Some(&s) = self.vars.get(name) {
            return s;
        }
        let s = self.slots;
        self.slots += 1;
        self.vars.insert(name, s);
        s
    }

    fn emits(&self, e: &Expr) -> bool {
        emits_code_in(self, e)
    }

    fn tmp(&mut self) -> Reg {
        let r = self.next;
        self.next += 1;
        self.top = self.top.max(self.next);
        r
    }

    fn konst(&mut self, v: Value) -> u32 {
        self.consts.push(v);
        (self.consts.len() - 1) as u32
    }

    fn text(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.text_at.get(s) {
            return i;
        }
        self.texts.push(s.into());
        let i = (self.texts.len() - 1) as u32;
        self.text_at.insert(s.to_string(), i);
        i
    }

    fn name(&mut self, s: &str) -> u32 {
        self.names.push(name(s));
        (self.names.len() - 1) as u32
    }

    /// The [`UpdateInfo`] of setting field `name` of a record of type `t`.
    fn update(&mut self, t: Ty, name: &str) -> u32 {
        let keep = match t {
            Ty::Rec(i) => {
                let key = self.recs.borrow()[i as usize].shape_key();
                key.map(|k| (k, self.field_of(t, name)))
            }
            _ => None,
        };
        self.updates.push(UpdateInfo {
            name: crate::value::name(name),
            keep,
        });
        (self.updates.len() - 1) as u32
    }

    fn label(&mut self) -> Label {
        self.labels.push(UNPLACED);
        (self.labels.len() - 1) as Label
    }

    fn place(&mut self, l: Label) {
        self.labels[l as usize] = self.code.len() as u32;
        self.last_place = self.code.len() as u32;
    }

    fn emit(&mut self, i: Ins) {
        self.code.push(i);
    }

    /// Puts the value of `a` in a new temporary.
    fn in_tmp(&mut self, a: Op) -> Reg {
        if let Op::Tmp(r) = a {
            return r;
        }
        let r = self.tmp();
        self.emit(Ins::Mov { dst: r, a });
        r
    }

    // ----- names and types -----

    fn declare(&mut self, stmts: &'p [Stmt]) {
        for s in stmts {
            match s {
                Stmt::Ask(a) => {
                    self.var(&a.name.name);
                }
                Stmt::Set { name, .. } => {
                    self.var(&name.name);
                }
                Stmt::If {
                    then, otherwise, ..
                } => {
                    self.declare(then);
                    if let Some(b) = otherwise {
                        self.declare(b);
                    }
                }
                Stmt::When(g) => {
                    for arm in &g.arms {
                        self.declare(&arm.body);
                    }
                    if let Some(b) = &g.otherwise {
                        self.declare(b);
                    }
                }
                Stmt::ForEach { body, .. }
                | Stmt::ForRange { body, .. }
                | Stmt::RepeatWhile { body, .. } => self.declare(body),
                Stmt::Together { branches, .. } => self.declare(branches),
                _ => {}
            }
        }
    }

    /// What is known of the type of each variable: the declared type of an
    /// input, joined with the type of every value `set` gives it, until
    /// nothing changes.
    fn infer(&mut self) {
        for i in &self.flow.inputs {
            let named;
            let t = match &i.ty {
                Some(t) => t,
                None => {
                    // An input written without a type has the type of its
                    // name.
                    named = TypeRef::Named(QualName {
                        parts: vec![i.name.clone()],
                        span: i.name.span,
                    });
                    &named
                }
            };
            let t = self.type_ref(self.m, t);
            self.var_ty.insert(&i.name.name, t);
        }
        loop {
            let before = self.var_ty.clone();
            let mut loops = vec![];
            self.infer_block(&self.flow.body, &mut loops);
            if before == self.var_ty {
                break;
            }
        }
    }

    /// What is known of a value of type `t`, written in module `m`.
    fn type_ref(&self, m: usize, t: &TypeRef) -> Ty {
        match t {
            TypeRef::YesNo(_) => Ty::Bool,
            TypeRef::List(..) => self.shape_ty(&self.rt.schema_in(m, t, &mut vec![], true)),
            TypeRef::Table(..) => Ty::Table,
            TypeRef::OneOf(..) => Ty::Any,
            TypeRef::Named(q) => match q.parts.as_slice() {
                [n] if n.name == "text" => Ty::Text,
                [n] if n.name == "integer" => Ty::Int,
                [n] if n.name == "number" => Ty::Any,
                _ => match self.rt.type_decl(m, q) {
                    Some((_, Decl::Record(_))) => {
                        self.rec_ty(&self.rt.schema_in(m, t, &mut vec![], true))
                    }
                    _ => Ty::Any,
                },
            },
        }
    }

    /// What is known of a value of shape `s`.
    fn shape_ty(&self, s: &Schema) -> Ty {
        match s {
            Schema::Text => Ty::Text,
            Schema::Integer => Ty::Int,
            Schema::Bool => Ty::Bool,
            Schema::List(inner) => {
                // The same shape is the same type (else two `set`s of one
                // list type would join to a list of unknown items).
                let key = inner.shape_key();
                let mut items = self.items.borrow_mut();
                let at = key
                    .and_then(|k| items.iter().position(|s| s.shape_key() == Some(k)))
                    .unwrap_or_else(|| {
                        items.push((**inner).clone());
                        items.len() - 1
                    });
                Ty::ListOf(at as u32)
            }
            Schema::Table(_) => Ty::Table,
            Schema::Record { .. } | Schema::Again { .. } => self.rec_ty(s),
            _ => Ty::Any,
        }
    }

    /// What is known of an item of a list of type `t`.
    fn item_ty(&self, t: Ty) -> Ty {
        match t {
            Ty::ListOf(i) => {
                let s = self.items.borrow()[i as usize].clone();
                self.shape_ty(&s)
            }
            _ => Ty::Any,
        }
    }

    /// [`Ty::Rec`] for the record shape `s`.
    fn rec_ty(&self, s: &Schema) -> Ty {
        let Some(s) = s.record_shape() else {
            return Ty::Record;
        };
        let Schema::Record { id, .. } = &s else {
            return Ty::Record;
        };
        let mut recs = self.recs.borrow_mut();
        let at = match recs
            .iter()
            .position(|r| matches!(r, Schema::Record { id: i, .. } if i == id))
        {
            Some(at) => at,
            None => {
                recs.push(s);
                recs.len() - 1
            }
        };
        Ty::Rec(at as u32)
    }

    /// The shape of field `name` of a record of type `t`.
    fn field_of(&self, t: Ty, name: &str) -> Option<FieldSchema> {
        let Ty::Rec(i) = t else {
            return None;
        };
        let recs = self.recs.borrow();
        let fields = recs[i as usize].fields()?;
        fields.iter().find(|f| f.name == name).cloned()
    }

    /// What is known of `x.f`, `x` being of type `t`: a field that may be
    /// missing is not known.
    fn field_ty(&self, t: Ty, name: &str) -> Ty {
        match self.field_of(t, name) {
            Some(f) if !f.optional => self.shape_ty(&f.schema),
            _ => Ty::Any,
        }
    }

    fn infer_block(&mut self, stmts: &'p [Stmt], loops: &mut Vec<(&'p str, Ty)>) {
        for s in stmts {
            match s {
                Stmt::Ask(a) => self.widen(&a.name.name, Ty::Any),
                Stmt::Set { name, value } => {
                    let t = self.ty_in(value, loops);
                    self.widen(&name.name, t);
                }
                Stmt::If {
                    then, otherwise, ..
                } => {
                    self.infer_block(then, loops);
                    if let Some(b) = otherwise {
                        self.infer_block(b, loops);
                    }
                }
                Stmt::When(g) => {
                    for arm in &g.arms {
                        self.infer_block(&arm.body, loops);
                    }
                    if let Some(b) = &g.otherwise {
                        self.infer_block(b, loops);
                    }
                }
                Stmt::ForEach {
                    var, iter, body, ..
                } => {
                    let t = self.item_ty(self.ty_in(iter, loops));
                    loops.push((&var.name, t));
                    self.infer_block(body, loops);
                    loops.pop();
                }
                Stmt::ForRange { var, body, .. } => {
                    loops.push((&var.name, Ty::Int));
                    self.infer_block(body, loops);
                    loops.pop();
                }
                Stmt::RepeatWhile { body, .. } => self.infer_block(body, loops),
                Stmt::Together { branches, .. } => self.infer_block(branches, loops),
                _ => {}
            }
        }
    }

    fn widen(&mut self, name: &'p str, t: Ty) {
        let e = self.var_ty.entry(name).or_insert(Ty::None);
        *e = e.join(t);
    }

    /// What is known of the type of `e`, with `loops` the loop items around.
    fn ty_in(&self, e: &Expr, loops: &[(&str, Ty)]) -> Ty {
        match &e.kind {
            ExprKind::Int(_) => Ty::Int,
            ExprKind::Float(_) => Ty::Num,
            ExprKind::Str(_) if self.rt.quoted_answer(e) => Ty::Any,
            ExprKind::Str(_) => Ty::Text,
            ExprKind::Bool(_) => Ty::Bool,
            ExprKind::Var(n) => match loops.iter().rev().find(|(l, _)| l == n) {
                Some((_, t)) => *t,
                None => self.var_ty.get(n.as_str()).copied().unwrap_or(Ty::Any),
            },
            ExprKind::Unary(UnOp::Not, _) => Ty::Bool,
            ExprKind::Unary(UnOp::Neg, x) => match self.ty_in(x, loops) {
                Ty::Int => Ty::Int,
                _ => Ty::Any,
            },
            ExprKind::Binary(op, l, r) => match op {
                BinOp::And
                | BinOp::Or
                | BinOp::Eq
                | BinOp::Ne
                | BinOp::Lt
                | BinOp::Le
                | BinOp::Gt
                | BinOp::Ge => Ty::Bool,
                BinOp::Div => Ty::Any,
                _ => match (self.ty_in(l, loops), self.ty_in(r, loops)) {
                    (Ty::Int, Ty::Int) => Ty::Int,
                    (Ty::Text, Ty::Text) if *op == BinOp::Add => Ty::Text,
                    (Ty::List, Ty::List) if *op == BinOp::Add => Ty::List,
                    (Ty::None, _) | (_, Ty::None) => Ty::None,
                    _ => Ty::Any,
                },
            },
            ExprKind::Field(b, f) => {
                let t = self.ty_in(b, loops);
                self.field_ty(t, &f.name)
            }
            ExprKind::Update(b, _) => match self.ty_in(b, loops) {
                t @ (Ty::Rec(_) | Ty::Record) => t,
                _ => Ty::Any,
            },
            ExprKind::Run(run) => self.gives_ty(run),
            // An item of a list is there (or the run fails).
            ExprKind::Index(l, _) => self.item_ty(self.ty_in(l, loops)),
            ExprKind::OneOf { .. } | ExprKind::Has(..) => Ty::Bool,
            ExprKind::List(_) => Ty::List,
            ExprKind::NewTable(_) => Ty::Table,
            ExprKind::Record { .. } => Ty::Record,
            ExprKind::Call(f, args) => match (&f.kind, args.as_slice()) {
                (ExprKind::Var(n), _) => match n.as_str() {
                    "count" | "length" | "div" | "rem" => Ty::Int,
                    "trim" | "lower" | "upper" | "join" | "text_of" | "normalize" | "decompose"
                    | "character_of" | "read_file" => Ty::Text,
                    "starts_with" | "ends_with" | "contains" | "is_letter" | "is_numeric"
                    | "is_mark" => Ty::Bool,
                    "characters" | "lines" | "split" | "keys" | "sort" => Ty::List,
                    _ => Ty::Any,
                },
                _ => Ty::Any,
            },
            _ => Ty::Any,
        }
    }

    /// What is known of the value a `run` gives: the type the flow says.
    fn gives_ty(&self, run: &Run) -> Ty {
        let rt = self.rt;
        let target = match run.target.parts.as_slice() {
            [f] => rt.flow_at(self.m, &f.name).map(|d| (self.m, d)),
            [module, f] => rt
                .module(self.m, &module.name)
                .and_then(|t| rt.flow_at(t, &f.name).map(|d| (t, d))),
            _ => None,
        };
        match target.map(|(m, d)| (m, &rt.p.modules[m].ast.decls[d])) {
            Some((m, Decl::Flow(f))) => match &f.gives {
                Some(t) => self.type_ref(m, t),
                None => Ty::Any,
            },
            _ => Ty::Any,
        }
    }

    /// What lowering knows of the type of `e`: the checker's type
    /// ([`Lower::typed`]), checked against the old inference with
    /// [`Lower::cross`].
    fn ty(&self, e: &Expr) -> Ty {
        if self.legacy {
            return self.legacy_ty(e);
        }
        let t = self.typed(e);
        if self.cross {
            let old = self.legacy_ty(e);
            if !self.at_least(t, old, 4) {
                let (line, col) = self
                    .rt
                    .p
                    .sources
                    .get(e.span.file)
                    .line_col(e.span.start as usize);
                panic!(
                    "lowering flow `{}`: the checker's type of the value at line {line}, column {col} ({t:?}, from {:?}) is weaker than lowering's own ({old:?})",
                    self.flow.name.name,
                    self.types.expr(e).map(|id| self.types.get(id)),
                );
            }
        }
        t
    }

    /// The checker's type of `e` ([`Types::expr`]).
    fn typed(&self, e: &Expr) -> Ty {
        match self.types.expr(e) {
            Some(id) => self.ty_of_type(id),
            None => Ty::Any,
        }
    }

    /// [`Ty`] of a checker's type.
    fn ty_of_type(&self, id: TypeId) -> Ty {
        match self.types.get(id) {
            Type::Integer => Ty::Int,
            Type::Number => Ty::Num,
            Type::Text => Ty::Text,
            Type::YesNo => Ty::Bool,
            Type::Table(_) => Ty::Table,
            Type::Structural(_) => Ty::Record,
            Type::Record { .. } => match self.type_schema(id) {
                Some(s) => self.rec_ty(&s),
                None => Ty::Record,
            },
            Type::List(_) => match self.type_schema(id) {
                Some(s) => self.shape_ty(&s),
                None => Ty::List,
            },
            // Most often a `T`: typed instructions check their operands
            // and fall back, so `missing` only takes the slower way.
            Type::Optional(t) => self.ty_of_type(*t),
            Type::Dyn | Type::Missing | Type::Nothing | Type::Choice { .. } => Ty::Any,
        }
    }

    /// The runtime's shape of a checker's type; `None` for a type that has
    /// none (`dyn`, optional values, structural records).
    fn type_schema(&self, id: TypeId) -> Option<Schema> {
        let p = self.rt.p;
        Some(match self.types.get(id) {
            Type::Integer => Schema::Integer,
            Type::Number => Schema::Number,
            Type::Text => Schema::Text,
            Type::YesNo => Schema::Bool,
            Type::List(t) => Schema::List(Box::new(self.type_schema(*t)?)),
            Type::Table(t) => Schema::Table(Box::new(self.type_schema(*t)?)),
            Type::Record { module, decl } => match p.modules.get(*module)?.ast.decls.get(*decl)? {
                Decl::Record(r) => self.rt.record_schema(*module, r),
                _ => return None,
            },
            Type::Choice {
                decl: Some((m, d)), ..
            } => match p.modules.get(*m)?.ast.decls.get(*d)? {
                Decl::Choice(c) => {
                    let t = TypeRef::Named(QualName {
                        parts: vec![c.name.clone()],
                        span: c.name.span,
                    });
                    self.rt.schema_in(*m, &t, &mut vec![], true)
                }
                _ => return None,
            },
            Type::Choice {
                decl: None,
                options,
            } => Schema::Choice {
                name: None,
                options: options.iter().map(|o| (o.clone(), None)).collect(),
            },
            Type::Dyn | Type::Missing | Type::Nothing | Type::Optional(_) | Type::Structural(_) => {
                return None;
            }
        })
    }

    /// Whether `new` says at least what `old` says ([`Lower::cross`]).
    fn at_least(&self, new: Ty, old: Ty, depth: u32) -> bool {
        match (new, old) {
            (_, Ty::None | Ty::Any) => true,
            (Ty::Rec(a), Ty::Rec(b)) => {
                // The same shape, or the same record type made into a shape
                // twice: two runtimes lowering flows of one project at the
                // same time can each make it before one is kept, with ids
                // of their own.
                let recs = self.recs.borrow();
                let key = |s: &Schema| match s {
                    Schema::Record { id, name, fields } => Some((
                        *id,
                        name.clone(),
                        fields.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
                    )),
                    _ => None,
                };
                match (key(&recs[a as usize]), key(&recs[b as usize])) {
                    (Some((x, nx, fx)), Some((y, ny, fy))) => x == y || (nx == ny && fx == fy),
                    (x, y) => x == y,
                }
            }
            (Ty::Rec(_) | Ty::Record, Ty::Record) => true,
            (Ty::List | Ty::ListOf(_), Ty::List | Ty::ListOf(_)) => {
                depth == 0 || self.at_least(self.item_ty(new), self.item_ty(old), depth - 1)
            }
            (a, b) => a == b,
        }
    }

    /// What lowering inferred of the type of `e` before it had the
    /// checker's types ([`Lower::cross`]).
    fn legacy_ty(&self, e: &Expr) -> Ty {
        let loops: Vec<(&str, Ty)> = self.loops.iter().map(|(n, _, t)| (*n, *t)).collect();
        self.ty_in(e, &loops)
    }

    /// The register `name` reads where the line being lowered runs: the
    /// innermost loop item of that name, else the variable.
    fn lookup(&self, name: &str) -> Option<Reg> {
        self.loops
            .iter()
            .rev()
            .find_map(|(n, s, _)| (*n == name).then_some(*s))
            .or_else(|| self.vars.get(name).copied())
    }

    // ----- statements -----

    fn block(&mut self, stmts: &'p [Stmt], loop_slot: &mut u32) {
        for (i, s) in stmts.iter().enumerate() {
            let mark = self.next;
            self.stmt(s, &stmts[i + 1..], loop_slot);
            self.next = mark;
        }
    }

    fn ask(&mut self, a: &'p AskStmt, rest: &'p [Stmt]) -> u32 {
        let about = match &a.about {
            Some(list) => {
                let names: Vec<String> = list
                    .iter()
                    .map(|e| {
                        e.as_path()
                            .and_then(|p| p.last().map(|s| s.to_string()))
                            .unwrap_or_else(|| "value".into())
                    })
                    .collect();
                let ops = self.operands(&list.iter().collect::<Vec<_>>());
                AskAbout::Given(names.into_iter().zip(ops).collect())
            }
            None => AskAbout::Inputs(
                self.flow
                    .inputs
                    .iter()
                    .map(|i| (i.name.name.clone(), self.lookup(&i.name.name)))
                    .collect(),
            ),
        };
        self.asks.push(AskInfo {
            name: a.name.name.clone(),
            prompt: a.prompt.clone(),
            answer: a.answer.clone(),
            using: a.using.as_ref().map(|u| u.name.clone()),
            with: a.with.clone(),
            fallback: has_fallback(&a.name.name, rest),
            about,
        });
        (self.asks.len() - 1) as u32
    }

    /// Lowers `e` so that its value ends up in register `dst`.
    fn expr_to(&mut self, e: &'p Expr, dst: Reg) {
        let before = self.code.len();
        let a = self.expr(e);
        // The instruction that made the temporary writes `dst` directly,
        // when it is the last one and nothing jumps past it.
        if let Op::Tmp(r) = a
            && self.code.len() > before
            && self.last_place != self.code.len() as u32
            && let Some(last) = self.code.last_mut()
            && let Some(d) = dst_of(last)
            && *d == r
        {
            *d = dst;
            return;
        }
        self.emit(Ins::Mov { dst, a });
    }

    fn stmt(&mut self, s: &'p Stmt, rest: &'p [Stmt], loop_slot: &mut u32) {
        match s {
            Stmt::Ask(a) => {
                let dst = self.var(&a.name.name);
                let ask = self.ask(a, rest);
                self.emit(Ins::Ask { dst, ask });
            }
            Stmt::Set { name, value } => {
                let slot = self.var(&name.name);
                if let ExprKind::Binary(BinOp::Add, l, r) = &value.kind
                    && matches!(&l.kind, ExprKind::Var(n) if *n == name.name)
                    && !self.loops.iter().any(|(n, ..)| *n == name.name)
                {
                    // `set x to x + more`: appends in place when `x` has a
                    // value, otherwise works out `x + more` as written.
                    let (has, none, end) = (self.label(), self.label(), self.label());
                    self.emit(Ins::BrSet {
                        slot,
                        t: has,
                        f: none,
                    });
                    self.place(has);
                    let more = self.expr(r);
                    let both_int = self.ty(l) == Ty::Int && self.ty(r) == Ty::Int;
                    if both_int {
                        let label = self.label_of(&name.name);
                        self.emit(Ins::AddInt {
                            dst: slot,
                            a: Op::Var(slot, label),
                            b: more,
                        });
                    } else {
                        self.emit(Ins::Append { slot, a: more });
                    }
                    self.emit(Ins::Jmp { to: end });
                    self.place(none);
                    self.expr_to(value, slot);
                    self.place(end);
                    return;
                }
                self.expr_to(value, slot);
            }
            Stmt::Add { value, list, .. } => {
                let a = self.expr(value);
                let name = self.text(&list.name);
                let list = self.vars.get(list.name.as_str()).copied();
                self.emit(Ins::Push { list, name, a });
            }
            Stmt::SetEntry {
                table, key, value, ..
            } => {
                let key = self.expr(key);
                let what = self.text("set ...[...] to");
                // The key is checked before the value is worked out.
                let key = if self.emits(value) {
                    let k = self.in_tmp(key);
                    self.emit(Ins::NeedText {
                        a: Op::Reg(k),
                        what,
                    });
                    Op::Tmp(k)
                } else {
                    key
                };
                let a = self.expr(value);
                let name = self.text(&table.name);
                let table = self.vars.get(table.name.as_str()).copied();
                self.emit(Ins::SetEntry {
                    table,
                    name,
                    key,
                    a,
                });
            }
            Stmt::Remove { key, table, .. } => {
                let key = self.expr(key);
                let name = self.text(&table.name);
                let table = self.vars.get(table.name.as_str()).copied();
                self.emit(Ins::Remove { table, name, key });
            }
            Stmt::If {
                cond,
                then,
                otherwise,
                ..
            } => {
                let (t, f, end) = (self.label(), self.label(), self.label());
                self.cond(cond, t, f);
                self.place(t);
                self.block(then, loop_slot);
                self.emit(Ins::Jmp { to: end });
                self.place(f);
                if let Some(b) = otherwise {
                    self.block(b, loop_slot);
                }
                self.place(end);
            }
            Stmt::When(g) => self.when(g, loop_slot),
            Stmt::ForEach {
                var, iter, body, ..
            } => {
                let a = self.expr(iter);
                let (list, at) = (self.tmp(), self.tmp());
                self.emit(Ins::IterStart { list, at, a });
                let item = *loop_slot;
                *loop_slot += 1;
                let (head, exit) = (self.label(), self.label());
                self.place(head);
                self.emit(Ins::IterNext {
                    list,
                    at,
                    item,
                    exit,
                });
                // The item's type is the checker's where it is read; the
                // one inferred only serves [`Lower::cross`].
                let t = if self.cross {
                    self.item_ty(self.legacy_ty(iter))
                } else {
                    Ty::Any
                };
                self.loops.push((&var.name, item, t));
                self.block(body, loop_slot);
                self.loops.pop();
                self.emit(Ins::Jmp { to: head });
                self.place(exit);
                self.emit(Ins::Clear { dst: list });
                self.emit(Ins::Clear { dst: item });
            }
            Stmt::ForRange {
                var,
                from,
                to,
                body,
                ..
            } => {
                let cur = self.tmp();
                // `from` is checked before `to` is worked out.
                self.expr_to(from, cur);
                let what = self.text("for each ... from");
                self.emit(Ins::NeedInt {
                    a: Op::Reg(cur),
                    what,
                });
                let end = self.tmp();
                self.expr_to(to, end);
                let what = self.text("for each ... to");
                self.emit(Ins::NeedInt {
                    a: Op::Reg(end),
                    what,
                });
                let item = *loop_slot;
                *loop_slot += 1;
                let (head, exit) = (self.label(), self.label());
                self.place(head);
                self.emit(Ins::RangeNext {
                    cur,
                    end,
                    item,
                    exit,
                });
                self.loops.push((&var.name, item, Ty::Int));
                self.block(body, loop_slot);
                self.loops.pop();
                self.emit(Ins::Jmp { to: head });
                self.place(exit);
                self.emit(Ins::Clear { dst: item });
            }
            Stmt::RepeatWhile {
                cond, body, span, ..
            } => {
                let rt = self.rt;
                let limit = rt.p.config.max_repeat;
                let file = rt.p.sources.get(span.file);
                let (line, _) = file.line_col(span.start as usize);
                let msg = self.text(&format!(
                    "the `repeat while` loop on line {line} of {} ran {limit} times and was stopped; \
                     check that its condition becomes `no`, or raise `max_repeat` under `[run]` in prom.toml",
                    file.path.display()
                ));
                let counter = self.tmp();
                let zero = self.konst(Value::Int(0));
                self.emit(Ins::Mov {
                    dst: counter,
                    a: Op::Const(zero),
                });
                let (head, round, exit) = (self.label(), self.label(), self.label());
                self.place(head);
                self.cond(cond, round, exit);
                self.place(round);
                self.emit(Ins::Tick {
                    counter,
                    limit,
                    msg,
                });
                self.block(body, loop_slot);
                self.emit(Ins::Jmp { to: head });
                self.place(exit);
            }
            Stmt::Finish { value, .. } => {
                let a = match value {
                    Some(e) => self.expr(e),
                    None => Op::Const(self.konst(Value::Missing)),
                };
                self.emit(Ins::Ret { a });
            }
            Stmt::Stop { message, .. } => {
                let a = self.expr(message);
                self.emit(Ins::Stop { a });
            }
            Stmt::HandOver { run, .. } => {
                let a = self.run(run);
                self.emit(Ins::Ret { a });
            }
            Stmt::Together { branches, .. } => {
                // Each branch is a block after the instruction, ending with
                // its value; the instruction runs them and jumps past them.
                let labels: Vec<Label> = branches.iter().map(|_| self.label()).collect();
                let end = self.label();
                let mut list = vec![];
                for (b, &label) in branches.iter().zip(&labels) {
                    let dst = match b {
                        Stmt::Ask(a) => self.var(&a.name.name),
                        Stmt::Set { name, .. } => self.var(&name.name),
                        _ => 0,
                    };
                    list.push((dst, label));
                }
                self.togethers.push(list.into());
                let t = (self.togethers.len() - 1) as u32;
                self.emit(Ins::Together { t });
                self.emit(Ins::Jmp { to: end });
                for (b, &label) in branches.iter().zip(&labels) {
                    self.place(label);
                    let mark = self.next;
                    match b {
                        Stmt::Ask(a) => {
                            let t = self.tmp();
                            let ask = self.ask(a, rest);
                            self.emit(Ins::Ask { dst: t, ask });
                            self.emit(Ins::Ret { a: Op::Tmp(t) });
                        }
                        Stmt::Set { value, .. } => {
                            let a = self.expr(value);
                            self.emit(Ins::Ret { a });
                        }
                        _ => {
                            let msg =
                                self.text("each line inside `together` is an `ask` or a `set`");
                            self.emit(Ins::Fail { msg });
                        }
                    }
                    self.next = mark;
                }
                self.place(end);
            }
            Stmt::Expr(e) => {
                let a = self.expr(e);
                self.emit(Ins::Drop { a });
            }
        }
    }

    /// The constant a name gives when it is not a value: an answer.
    fn label_of(&mut self, n: &str) -> u32 {
        if let Some(&c) = self.label_at.get(n) {
            return c;
        }
        let c = self.konst(Value::Choice(n.into()));
        self.label_at.insert(n.to_string(), c);
        c
    }

    fn when(&mut self, g: &'p WhenGroup, loop_slot: &mut u32) {
        let s = self.expr(&g.subject);
        // A subject read several times is worked out once.
        let (s, held) = match s {
            Op::Var(..) | Op::Const(_) => (s, None),
            other => {
                let r = self.in_tmp(other);
                (Op::Reg(r), Some(r))
            }
        };
        let arms: Vec<Label> = g.arms.iter().map(|_| self.label()).collect();
        let (other, end) = (self.label(), self.label());
        let texts: Option<Vec<Vec<String>>> = g
            .arms
            .iter()
            .map(|arm| arm.values.iter().map(|v| self.written_text(v)).collect())
            .collect();
        match texts {
            Some(texts) => {
                let mut cases = vec![];
                for (texts, &arm) in texts.into_iter().zip(&arms) {
                    for t in texts {
                        cases.push((t, arm));
                    }
                }
                let table = self.switch(cases, other);
                self.emit(Ins::Switch { a: s, table });
            }
            None => {
                for (arm, &label) in g.arms.iter().zip(&arms) {
                    for v in &arm.values {
                        let next = self.label();
                        self.equals(v, s, label, next);
                        self.place(next);
                    }
                }
                self.emit(Ins::Jmp { to: other });
            }
        }
        for (arm, &label) in g.arms.iter().zip(&arms) {
            self.place(label);
            if let Some(r) = held {
                self.emit(Ins::Clear { dst: r });
            }
            self.block(&arm.body, loop_slot);
            self.emit(Ins::Jmp { to: end });
        }
        self.place(other);
        match &g.otherwise {
            Some(b) => {
                if let Some(r) = held {
                    self.emit(Ins::Clear { dst: r });
                }
                self.block(b, loop_slot);
            }
            None => self.emit(Ins::NoMatch { a: s }),
        }
        self.place(end);
    }

    /// The text `e` stands for when it is text written in the program or an
    /// answer of a choice (a name that is not a value): a match on it is a
    /// match on that text.
    fn written_text(&self, e: &Expr) -> Option<String> {
        match &e.kind {
            ExprKind::Str(s) => Some(s.clone()),
            ExprKind::Var(n) if self.lookup(n).is_none() => Some(n.clone()),
            _ => None,
        }
    }

    fn switch(&mut self, cases: Vec<(String, Label)>, default: Label) -> u32 {
        let mut small: Vec<(Text, Label)> = vec![];
        let mut map = HashMap::with_hasher(BuildFnv);
        for (t, l) in cases {
            if !map.contains_key(t.as_str()) {
                map.insert(t.clone().into_boxed_str(), l);
                small.push((Text::from(t), l));
            }
        }
        if small.len() > SMALL_SWITCH {
            small.clear();
        } else {
            map.clear();
        }
        // Made once the labels are where they end up (`finish`).
        let words = Box::new([]);
        self.switches.push(SwitchInfo {
            small: small.into(),
            map,
            words,
            default,
        });
        (self.switches.len() - 1) as u32
    }

    /// Jumps to `t` when the value of `e` equals `s` (`s` read as it is
    /// now), to `f` otherwise. Text written in the program matches text,
    /// an answer or a choice with fields with that spelling.
    fn equals(&mut self, e: &'p Expr, s: Op, t: Label, f: Label) {
        if let ExprKind::Str(text) = &e.kind {
            let text = self.text(text);
            self.emit(Ins::BrText {
                a: s,
                text,
                eq: true,
                t,
                f,
            });
            return;
        }
        let a = self.expr(e);
        self.emit(Ins::BrEq { a, b: s, t, f });
    }

    // ----- conditions -----

    /// Jumps to `t` when `e` is yes, to `f` when it is no.
    fn cond(&mut self, e: &'p Expr, t: Label, f: Label) {
        match &e.kind {
            ExprKind::Unary(UnOp::Not, inner) => self.cond(inner, f, t),
            ExprKind::Binary(BinOp::And, l, r) => {
                let mid = self.label();
                self.cond(l, mid, f);
                self.place(mid);
                self.cond(r, t, f);
            }
            ExprKind::Binary(BinOp::Or, l, r) => {
                let mid = self.label();
                self.cond(l, t, mid);
                self.place(mid);
                self.cond(r, t, f);
            }
            ExprKind::Binary(op @ (BinOp::Eq | BinOp::Ne), l, r)
                if matches!(r.kind, ExprKind::Str(_)) =>
            {
                let ExprKind::Str(s) = &r.kind else {
                    unreachable!()
                };
                let a = self.expr(l);
                let text = self.text(s);
                self.emit(Ins::BrText {
                    a,
                    text,
                    eq: *op == BinOp::Eq,
                    t,
                    f,
                });
            }
            ExprKind::Binary(
                op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge),
                l,
                r,
            ) => {
                let ints = self.ty(l) == Ty::Int && self.ty(r) == Ty::Int;
                let [a, b] = self.pair(l, r);
                let op = *op;
                self.emit(if ints {
                    Ins::BrCmpInt { op, a, b, t, f }
                } else {
                    Ins::BrCmp { op, a, b, t, f }
                });
            }
            ExprKind::OneOf {
                value,
                items,
                negated,
            } => {
                let (t, f) = if *negated { (f, t) } else { (t, f) };
                match items.as_slice() {
                    [only] if !matches!(only.kind, ExprKind::Str(_)) => {
                        let [a, b] = self.pair(value, only);
                        self.emit(Ins::BrIn { a, b, t, f });
                    }
                    _ => {
                        let v = self.expr(value);
                        let texts: Option<Vec<String>> =
                            items.iter().map(|i| self.written_text(i)).collect();
                        if let Some(texts) = texts {
                            let cases = texts.into_iter().map(|s| (s, t)).collect();
                            let table = self.switch(cases, f);
                            self.emit(Ins::Switch { a: v, table });
                            return;
                        }
                        let (v, held) = match v {
                            Op::Var(..) | Op::Const(_) => (v, None),
                            other => {
                                let r = self.in_tmp(other);
                                (Op::Reg(r), Some(r))
                            }
                        };
                        let (yes, no) = match held {
                            Some(_) => (self.label(), self.label()),
                            None => (t, f),
                        };
                        for it in items {
                            let next = self.label();
                            self.equals(it, v, yes, next);
                            self.place(next);
                        }
                        self.emit(Ins::Jmp { to: no });
                        if let Some(r) = held {
                            self.place(yes);
                            self.emit(Ins::Clear { dst: r });
                            self.emit(Ins::Jmp { to: t });
                            self.place(no);
                            self.emit(Ins::Clear { dst: r });
                            self.emit(Ins::Jmp { to: f });
                        }
                    }
                }
            }
            _ => {
                let a = self.expr(e);
                self.emit(Ins::Br { a, t, f });
            }
        }
    }

    // ----- values -----

    /// The operands of `a` and `b`, worked out in that order.
    fn pair(&mut self, a: &'p Expr, b: &'p Expr) -> [Op; 2] {
        let ops = self.operands(&[a, b]);
        [ops[0], ops[1]]
    }

    /// The operands of `exprs`, worked out in order. A path is read where
    /// the instruction that uses it runs, unless a later value has code of
    /// its own (which may fail or do something): then it is read first.
    fn operands(&mut self, exprs: &[&'p Expr]) -> Vec<Op> {
        let last = exprs.iter().rposition(|e| self.emits(e));
        let mut out = Vec::with_capacity(exprs.len());
        for (i, e) in exprs.iter().enumerate() {
            let op = self.expr(e);
            let op = match op {
                Op::Path(_) if last.is_some_and(|l| i < l) => Op::Tmp(self.in_tmp(op)),
                op => op,
            };
            out.push(op);
        }
        out
    }

    fn expr(&mut self, e: &'p Expr) -> Op {
        #[cfg(debug_assertions)]
        let before = self.code.len();
        let op = self.expr_inner(e);
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            self.code.len() > before,
            self.emits(e),
            "emits_code is wrong for {e:?}"
        );
        op
    }

    fn expr_inner(&mut self, e: &'p Expr) -> Op {
        match &e.kind {
            ExprKind::Int(n) => Op::Const(self.konst(Value::Int(*n))),
            ExprKind::Float(f) => Op::Const(self.konst(Value::Num(*f))),
            // Quoted text spelled like an answer, where a value of a choice
            // is wanted: that answer (core.md §4.2).
            ExprKind::Str(s) if self.rt.quoted_answer(e) => {
                Op::Const(self.konst(Value::Choice(s.as_str().into())))
            }
            ExprKind::Str(s) => Op::Const(self.konst(Value::text(s.as_str()))),
            ExprKind::Bool(b) => Op::Const(self.konst(Value::Bool(*b))),
            ExprKind::Missing => Op::Const(self.konst(Value::Missing)),
            ExprKind::NewTable(_) => Op::Const(self.konst(Value::table(BTreeMap::new()))),
            ExprKind::Var(n) => {
                let label = self.label_of(n);
                match self.lookup(n) {
                    Some(slot) => Op::Var(slot, label),
                    None => Op::Const(label),
                }
            }
            ExprKind::Field(base, f) => match path_of(e) {
                Some((root, names)) => {
                    // `node.done`: an option of a choice with fields,
                    // written without fields, when the first name is not a
                    // value.
                    let unset = match e.as_qual().and_then(|q| self.rt.variant_kind(self.m, &q)) {
                        Some(kind) => Ok(Value::record(BTreeMap::from([(
                            "kind".to_string(),
                            Value::Choice(kind.into()),
                        )]))),
                        None => Err(says::field_of_answer(&f.name)),
                    };
                    match self.lookup(root) {
                        Some(slot) => {
                            let unset = match unset {
                                Ok(v) => Ok(self.konst(v)),
                                Err(m) => Err(self.text(&m)),
                            };
                            self.paths.push(PathInfo {
                                slot,
                                names: names.iter().map(|n| (name(n), AtomicU32::new(0))).collect(),
                                unset,
                            });
                            Op::Path((self.paths.len() - 1) as u32)
                        }
                        None => match unset {
                            Ok(v) => Op::Const(self.konst(v)),
                            Err(m) => self.fail(&m),
                        },
                    }
                }
                None => {
                    let a = self.expr(base);
                    let dst = self.tmp();
                    let name = self.name(&f.name);
                    self.emit(Ins::Field { dst, a, name });
                    Op::Tmp(dst)
                }
            },
            ExprKind::Index(base, idx) => {
                let [a, b] = self.pair(base, idx);
                let dst = self.tmp();
                self.emit(Ins::Index { dst, a, b });
                Op::Tmp(dst)
            }
            ExprKind::Has(table, key) => {
                let [a, b] = self.pair(table, key);
                let dst = self.tmp();
                self.emit(Ins::Has { dst, a, b });
                Op::Tmp(dst)
            }
            ExprKind::Call(callee, args) => self.call(callee, args),
            ExprKind::Run(run) => self.run(run),
            ExprKind::Unary(UnOp::Neg, inner) => {
                let a = self.expr(inner);
                let dst = self.tmp();
                self.emit(Ins::Neg { dst, a });
                Op::Tmp(dst)
            }
            ExprKind::Binary(op @ (BinOp::Eq | BinOp::Ne), l, r)
                if matches!(r.kind, ExprKind::Str(_)) =>
            {
                let ExprKind::Str(s) = &r.kind else {
                    unreachable!()
                };
                let a = self.expr(l);
                let text = self.text(s);
                let dst = self.tmp();
                self.emit(Ins::IsText {
                    dst,
                    a,
                    text,
                    eq: *op == BinOp::Eq,
                });
                Op::Tmp(dst)
            }
            ExprKind::Unary(UnOp::Not, _)
            | ExprKind::Binary(BinOp::And | BinOp::Or, ..)
            | ExprKind::OneOf { .. } => {
                // Yes or no, worked out as a condition.
                let (t, f, end) = (self.label(), self.label(), self.label());
                self.cond(e, t, f);
                let dst = self.tmp();
                let (yes, no) = (
                    self.konst(Value::Bool(true)),
                    self.konst(Value::Bool(false)),
                );
                self.place(t);
                self.emit(Ins::Mov {
                    dst,
                    a: Op::Const(yes),
                });
                self.emit(Ins::Jmp { to: end });
                self.place(f);
                self.emit(Ins::Mov {
                    dst,
                    a: Op::Const(no),
                });
                self.place(end);
                Op::Tmp(dst)
            }
            ExprKind::Binary(BinOp::Add, l, r) => {
                let ints = self.ty(l) == Ty::Int && self.ty(r) == Ty::Int;
                let [a, b] = self.pair(l, r);
                let dst = self.tmp();
                self.emit(if ints {
                    Ins::AddInt { dst, a, b }
                } else {
                    Ins::Add { dst, a, b }
                });
                Op::Tmp(dst)
            }
            ExprKind::Binary(op, l, r) => {
                let ints = self.ty(l) == Ty::Int && self.ty(r) == Ty::Int;
                let [a, b] = self.pair(l, r);
                let dst = self.tmp();
                let op = *op;
                self.emit(match op {
                    BinOp::Sub if ints => Ins::SubInt { dst, a, b },
                    BinOp::Mul if ints => Ins::MulInt { dst, a, b },
                    _ => Ins::Bin { op, dst, a, b },
                });
                Op::Tmp(dst)
            }
            ExprKind::List(items) => {
                // A list of values written in the program is made once.
                if let Some(values) = items.iter().map(const_of).collect::<Option<Vec<_>>>() {
                    return Op::Const(self.konst(Value::list(values)));
                }
                let ops = self.operands(&items.iter().collect::<Vec<_>>());
                self.lists.push(ops.into());
                let dst = self.tmp();
                self.emit(Ins::List {
                    dst,
                    items: (self.lists.len() - 1) as u32,
                });
                Op::Tmp(dst)
            }
            ExprKind::Record { ty, fields } => {
                let values = self.operands(&fields.iter().map(|(_, v)| v).collect::<Vec<_>>());
                // `node.ask { ... }`: a value of a choice with fields says
                // which option it is.
                let kind = ty
                    .as_ref()
                    .filter(|q| q.parts.len() > 1)
                    .and_then(|q| self.rt.variant_kind(self.m, q))
                    .map(|k| Value::Choice(k.into()));
                let mut layout: BTreeMap<&str, Option<usize>> = BTreeMap::new();
                for (i, (k, _)) in fields.iter().enumerate() {
                    layout.insert(&k.name, Some(i));
                }
                if kind.is_some() {
                    layout.insert("kind", None);
                }
                let direct = values.iter().all(|v| !matches!(v, Op::Path(_)))
                    && layout.len() - usize::from(kind.is_some()) == values.len();
                let layout: Box<[(Name, Option<usize>)]> =
                    layout.into_iter().map(|(k, i)| (name(k), i)).collect();
                let place = places(values.len(), &layout);
                self.records.push(RecordInfo {
                    direct,
                    values: values.into(),
                    layout,
                    kind,
                    place,
                });
                let dst = self.tmp();
                self.emit(Ins::Record {
                    dst,
                    rec: (self.records.len() - 1) as u32,
                });
                Op::Tmp(dst)
            }
            ExprKind::Update(base, fields) => {
                // `x with f: ... x ...`: `x` is checked first, but read
                // after the fields are worked out, so that `x` read for
                // the last time is moved ([`live`]) and its record changed
                // in place.
                if let ExprKind::Var(n) = &base.kind
                    && let Some(slot) = self.lookup(n)
                    && fields.iter().any(|(_, v)| may_read(v, n))
                {
                    let a = Op::Var(slot, self.label_of(n));
                    self.emit(Ins::NeedRecord { a });
                    let values: Vec<Reg> = fields
                        .iter()
                        .map(|(_, v)| {
                            let op = self.expr(v);
                            self.in_tmp(op)
                        })
                        .collect();
                    let dst = self.tmp();
                    let t = self.ty(base);
                    self.emit(Ins::UpdateStart { dst, a });
                    for ((k, _), r) in fields.iter().zip(values) {
                        let upd = self.update(t, &k.name);
                        self.emit(Ins::UpdateField {
                            dst,
                            upd,
                            a: Op::Tmp(r),
                        });
                    }
                    return Op::Tmp(dst);
                }
                let t = self.ty(base);
                let a = self.expr(base);
                let dst = self.tmp();
                self.emit(Ins::UpdateStart { dst, a });
                for (k, v) in fields {
                    let a = self.expr(v);
                    let upd = self.update(t, &k.name);
                    self.emit(Ins::UpdateField { dst, upd, a });
                }
                Op::Tmp(dst)
            }
        }
    }

    /// Fails with `msg` when worked out; the value is never used.
    fn fail(&mut self, msg: &str) -> Op {
        let msg = self.text(msg);
        self.emit(Ins::Fail { msg });
        Op::Const(self.konst(Value::Missing))
    }

    fn run(&mut self, run: &'p Run) -> Op {
        let rt = self.rt;
        let target = match run.target.parts.as_slice() {
            [f] => rt.flow_at(self.m, &f.name).map(|d| (self.m, d)),
            [module, f] => rt
                .module(self.m, &module.name)
                .and_then(|t| rt.flow_at(t, &f.name).map(|d| (t, d))),
            _ => None,
        };
        let Some((module, decl)) = target else {
            // The flow is looked for before anything is worked out.
            return self.fail(&format!("no flow `{}`", run.target.text()));
        };
        let Decl::Flow(flow) = &rt.p.modules[module].ast.decls[decl] else {
            unreachable!("flow_at gives a flow")
        };
        let id = rt.p.shapes.ir.id(module, decl);
        if let Some(callee) = self.inlinable(module, decl, id, flow) {
            return self.inline(run, flow, &callee);
        }
        let args = self.operands(&run.args.iter().map(|(_, e)| e).collect::<Vec<_>>());
        let inputs = flow
            .inputs
            .iter()
            .map(|i| {
                let name = i.name.name.as_str();
                // When an input is given twice, the last one counts.
                match run.args.iter().rposition(|(n, _)| n.name == name) {
                    Some(k) => From::Arg(k),
                    None => From::Name(self.lookup(name)),
                }
            })
            .collect::<Box<[From]>>();
        let arg_input = (0..args.len())
            .map(|k| {
                let i = inputs
                    .iter()
                    .position(|f| matches!(f, From::Arg(j) if *j == k));
                i.map(|i| i as u32)
            })
            .collect();
        self.calls.push(CallInfo {
            module,
            decl,
            id,
            args: args.into(),
            inputs,
            arg_input,
        });
        let dst = self.tmp();
        self.emit(Ins::Run {
            dst,
            call: (self.calls.len() - 1) as u32,
        });
        Op::Tmp(dst)
    }

    /// The IR of `flow` when a `run` of it is run in place: a small flow
    /// that runs no other flow, asks nothing and has no `together`.
    fn inlinable(
        &self,
        module: usize,
        decl: usize,
        id: u32,
        flow: &FlowDecl,
    ) -> Option<std::sync::Arc<Ir>> {
        if !leaf(&flow.body) {
            return None;
        }
        let cache = &self.rt.p.shapes.ir;
        let ir = match cache.get(id) {
            Some(ir) => ir,
            None => cache.put(id, std::sync::Arc::new(self.rt.lower(module, decl, flow))),
        };
        (ir.distinct_inputs && ir.code.len() <= INLINE_MAX).then_some(ir)
    }

    /// `run` of a leaf flow, in place: the flow's registers become fresh
    /// registers of this frame, and its instructions are copied here.
    /// What it does is what a `run` does: the values given are worked out,
    /// then flows that run too deep, missing inputs and inputs of the wrong
    /// shape fail, then the body runs, and `finish` gives the value.
    fn inline(&mut self, run: &'p Run, flow: &FlowDecl, callee: &Ir) -> Op {
        let off = self.next;
        self.next += callee.regs;
        self.top = self.top.max(self.next);
        let dst = self.tmp();
        // Its variables start with no value (its inputs are set below; its
        // loop items and temporaries are always set before they are read).
        let first = flow.inputs.len() as u32;
        if callee.vars > first {
            self.emit(Ins::ClearRange {
                from: off + first,
                to: off + callee.vars,
            });
        }
        let args = self.operands(&run.args.iter().map(|(_, e)| e).collect::<Vec<_>>());
        let mut from_name = vec![];
        for (k, op) in args.into_iter().enumerate() {
            // When an input is given twice, the last one counts; the others
            // are still worked out.
            let input = flow
                .inputs
                .iter()
                .position(|i| run.args.iter().rposition(|(n, _)| n.name == i.name.name) == Some(k));
            match input {
                Some(i) => self.emit(Ins::Mov {
                    dst: off + callee.inputs[i],
                    a: op,
                }),
                None => self.emit(Ins::Drop { a: op }),
            }
        }
        for (i, input) in flow.inputs.iter().enumerate() {
            let name = input.name.name.as_str();
            if !run.args.iter().any(|(n, _)| n.name == name) {
                let dst = off + callee.inputs[i];
                from_name.push(match self.lookup(name) {
                    Some(src) => Ins::Copy { dst, src },
                    None => Ins::Clear { dst },
                });
            }
        }
        for i in from_name {
            self.emit(i);
        }
        let inputs: Box<[InlineInput]> = flow
            .inputs
            .iter()
            .enumerate()
            .map(|(k, i)| {
                let (schema, key) = callee.schemas[k].clone();
                (
                    off + callee.inputs[k],
                    i.name.name.clone(),
                    schema,
                    key,
                    callee.fits[k],
                )
            })
            .collect();
        let fast = inputs
            .iter()
            .map(|(reg, _, _, key, fits)| (*reg, *key, *fits))
            .collect();
        self.inlines.push(InlineInfo {
            flow: flow.name.name.clone(),
            inputs,
            fast,
        });
        let info = (self.inlines.len() - 1) as u32;
        self.emit(Ins::Inputs { info });
        // The tables of the flow, after this flow's.
        let ub = self.updates.len() as u32;
        let (cb, tb, nb, pb, lb, rb, sb) = (
            self.consts.len() as u32,
            self.texts.len() as u32,
            self.names.len() as u32,
            self.paths.len() as u32,
            self.lists.len() as u32,
            self.records.len() as u32,
            self.switches.len() as u32,
        );
        let at: Vec<Label> = (0..callee.code.len()).map(|_| self.label()).collect();
        let end = self.label();
        let reg = |r: Reg| r + off;
        let op = |o: Op| match o {
            Op::Tmp(r) => Op::Tmp(r + off),
            Op::Reg(r) => Op::Reg(r + off),
            Op::Var(r, c) => Op::Var(r + off, c + cb),
            Op::Move(r, c) => Op::Move(r + off, c + cb),
            Op::Const(c) => Op::Const(c + cb),
            Op::Path(p) => Op::Path(p + pb),
        };
        self.consts.extend(callee.consts.iter().cloned());
        self.texts.extend(callee.texts.iter().cloned());
        self.names.extend(callee.names.iter().cloned());
        for u in callee.updates.iter() {
            self.updates.push(UpdateInfo {
                name: u.name.clone(),
                keep: u.keep.clone(),
            });
        }
        for p in callee.paths.iter() {
            self.paths.push(PathInfo {
                slot: reg(p.slot),
                names: p
                    .names
                    .iter()
                    .map(|(n, _)| (n.clone(), AtomicU32::new(0)))
                    .collect(),
                unset: match p.unset {
                    Ok(c) => Ok(c + cb),
                    Err(t) => Err(t + tb),
                },
            });
        }
        for l in callee.lists.iter() {
            self.lists.push(l.iter().map(|&o| op(o)).collect());
        }
        for r in callee.records.iter() {
            self.records.push(RecordInfo {
                direct: r.direct,
                values: r.values.iter().map(|&o| op(o)).collect(),
                layout: r.layout.clone(),
                kind: r.kind.clone(),
                place: r.place.clone(),
            });
        }
        for s in callee.switches.iter() {
            let map = s
                .map
                .iter()
                .map(|(t, l)| (t.clone(), at[*l as usize]))
                .collect();
            let words = Box::new([]);
            self.switches.push(SwitchInfo {
                small: s
                    .small
                    .iter()
                    .map(|(t, l)| (t.clone(), at[*l as usize]))
                    .collect(),
                map,
                words,
                default: at[s.default as usize],
            });
        }
        let l = |x: Label| at[x as usize];
        // The instructions some jump goes to.
        let mut targeted = vec![false; callee.code.len() + 1];
        for ins in callee.code.iter() {
            let mut ins = *ins;
            each_target(&mut ins, &mut |t| targeted[*t as usize] = true);
        }
        for s in callee.switches.iter() {
            for l in s.small.iter().map(|(_, l)| l).chain(s.map.values()) {
                targeted[*l as usize] = true;
            }
            targeted[s.default as usize] = true;
        }
        for (i, ins) in callee.code.iter().enumerate() {
            self.place(at[i]);
            let new = match *ins {
                Ins::Ret { a } => {
                    // The instruction that makes the value writes it where
                    // the `run` gives it, when nothing jumps in between.
                    let made_here = match (a, i.checked_sub(1)) {
                        (Op::Tmp(t), Some(prev)) if !targeted[i] => {
                            matches!(callee.code[prev], ref p if dst_of(&mut p.clone()).is_some_and(|d| *d == t))
                        }
                        _ => false,
                    };
                    if made_here
                        && let Some(last) = self.code.last_mut()
                        && let Some(d) = dst_of(last)
                    {
                        *d = dst;
                    } else {
                        self.emit(Ins::Mov { dst, a: op(a) });
                    }
                    Ins::Jmp { to: end }
                }
                Ins::Mov { dst, a } => Ins::Mov {
                    dst: reg(dst),
                    a: op(a),
                },
                Ins::Clear { dst } => Ins::Clear { dst: reg(dst) },
                Ins::ClearRange { from, to } => Ins::ClearRange {
                    from: reg(from),
                    to: reg(to),
                },
                Ins::Copy { dst, src } => Ins::Copy {
                    dst: reg(dst),
                    src: reg(src),
                },
                Ins::Drop { a } => Ins::Drop { a: op(a) },
                Ins::Fail { msg } => Ins::Fail { msg: msg + tb },
                Ins::Field { dst, a, name } => Ins::Field {
                    dst: reg(dst),
                    a: op(a),
                    name: name + nb,
                },
                Ins::Index { dst, a, b } => Ins::Index {
                    dst: reg(dst),
                    a: op(a),
                    b: op(b),
                },
                Ins::Has { dst, a, b } => Ins::Has {
                    dst: reg(dst),
                    a: op(a),
                    b: op(b),
                },
                Ins::Neg { dst, a } => Ins::Neg {
                    dst: reg(dst),
                    a: op(a),
                },
                Ins::IsText { dst, a, text, eq } => Ins::IsText {
                    dst: reg(dst),
                    a: op(a),
                    text: text + tb,
                    eq,
                },
                Ins::Bin { op: o, dst, a, b } => Ins::Bin {
                    op: o,
                    dst: reg(dst),
                    a: op(a),
                    b: op(b),
                },
                Ins::Add { dst, a, b } => Ins::Add {
                    dst: reg(dst),
                    a: op(a),
                    b: op(b),
                },
                Ins::AddInt { dst, a, b } => Ins::AddInt {
                    dst: reg(dst),
                    a: op(a),
                    b: op(b),
                },
                Ins::SubInt { dst, a, b } => Ins::SubInt {
                    dst: reg(dst),
                    a: op(a),
                    b: op(b),
                },
                Ins::MulInt { dst, a, b } => Ins::MulInt {
                    dst: reg(dst),
                    a: op(a),
                    b: op(b),
                },
                Ins::Append { slot, a } => Ins::Append {
                    slot: reg(slot),
                    a: op(a),
                },
                Ins::Call { f, dst, args } => Ins::Call {
                    f: match f {
                        Builtin::Sum(t) => Builtin::Sum(t + tb),
                        Builtin::Sort(t) => Builtin::Sort(t.map(|t| t + tb)),
                        Builtin::Text(f, t) => Builtin::Text(f, t + tb),
                        other => other,
                    },
                    dst: reg(dst),
                    args: args.map(op),
                },
                Ins::CallN { f, name, dst, args } => Ins::CallN {
                    f,
                    name: name + tb,
                    dst: reg(dst),
                    args: args + lb,
                },
                Ins::NeedInt { a, what } => Ins::NeedInt {
                    a: op(a),
                    what: what + tb,
                },
                Ins::NeedText { a, what } => Ins::NeedText {
                    a: op(a),
                    what: what + tb,
                },
                Ins::List { dst, items } => Ins::List {
                    dst: reg(dst),
                    items: items + lb,
                },
                Ins::Record { dst, rec } => Ins::Record {
                    dst: reg(dst),
                    rec: rec + rb,
                },
                Ins::NeedRecord { a } => Ins::NeedRecord { a: op(a) },
                Ins::UpdateStart { dst, a } => Ins::UpdateStart {
                    dst: reg(dst),
                    a: op(a),
                },
                Ins::UpdateField { dst, upd, a } => Ins::UpdateField {
                    dst: reg(dst),
                    upd: upd + ub,
                    a: op(a),
                },
                Ins::Push { list, name, a } => Ins::Push {
                    list: list.map(reg),
                    name: name + tb,
                    a: op(a),
                },
                Ins::SetEntry {
                    table,
                    name,
                    key,
                    a,
                } => Ins::SetEntry {
                    table: table.map(reg),
                    name: name + tb,
                    key: op(key),
                    a: op(a),
                },
                Ins::Remove { table, name, key } => Ins::Remove {
                    table: table.map(reg),
                    name: name + tb,
                    key: op(key),
                },
                Ins::Jmp { to } => Ins::Jmp { to: l(to) },
                Ins::Br { a, t, f } => Ins::Br {
                    a: op(a),
                    t: l(t),
                    f: l(f),
                },
                Ins::BrCmp { op: o, a, b, t, f } => Ins::BrCmp {
                    op: o,
                    a: op(a),
                    b: op(b),
                    t: l(t),
                    f: l(f),
                },
                Ins::BrCmpInt { op: o, a, b, t, f } => Ins::BrCmpInt {
                    op: o,
                    a: op(a),
                    b: op(b),
                    t: l(t),
                    f: l(f),
                },
                Ins::BrText { a, text, eq, t, f } => Ins::BrText {
                    a: op(a),
                    text: text + tb,
                    eq,
                    t: l(t),
                    f: l(f),
                },
                Ins::BrEq { a, b, t, f } => Ins::BrEq {
                    a: op(a),
                    b: op(b),
                    t: l(t),
                    f: l(f),
                },
                Ins::BrIn { a, b, t, f } => Ins::BrIn {
                    a: op(a),
                    b: op(b),
                    t: l(t),
                    f: l(f),
                },
                Ins::BrMissing { a, t, f } => Ins::BrMissing {
                    a: op(a),
                    t: l(t),
                    f: l(f),
                },
                Ins::BrSet { slot, t, f } => Ins::BrSet {
                    slot: reg(slot),
                    t: l(t),
                    f: l(f),
                },
                Ins::Switch { a, table } => Ins::Switch {
                    a: op(a),
                    table: table + sb,
                },
                Ins::NoMatch { a } => Ins::NoMatch { a: op(a) },
                Ins::IterStart { list, at, a } => Ins::IterStart {
                    list: reg(list),
                    at: reg(at),
                    a: op(a),
                },
                Ins::IterNext {
                    list,
                    at,
                    item,
                    exit,
                } => Ins::IterNext {
                    list: reg(list),
                    at: reg(at),
                    item: reg(item),
                    exit: l(exit),
                },
                Ins::RangeNext {
                    cur,
                    end,
                    item,
                    exit,
                } => Ins::RangeNext {
                    cur: reg(cur),
                    end: reg(end),
                    item: reg(item),
                    exit: l(exit),
                },
                Ins::Tick {
                    counter,
                    limit,
                    msg,
                } => Ins::Tick {
                    counter: reg(counter),
                    limit,
                    msg: msg + tb,
                },
                Ins::Stop { a } => Ins::Stop { a: op(a) },
                Ins::Run { .. } | Ins::Ask { .. } | Ins::Together { .. } | Ins::Inputs { .. } => {
                    unreachable!("a leaf flow runs nothing")
                }
            };
            self.emit(new);
        }
        self.place(end);
        // The values of the flow are let go, so that nothing else holds them.
        self.emit(Ins::ClearRange {
            from: off,
            to: off + callee.regs,
        });
        Op::Tmp(dst)
    }

    /// Tidies the instructions, labels resolved: a jump to a jump goes to
    /// its target, instructions never reached are left out, and so are
    /// jumps to the next instruction.
    fn tidy(&mut self) {
        let target = |code: &[Ins], mut to: u32| {
            for _ in 0..8 {
                match code.get(to as usize) {
                    Some(Ins::Jmp { to: next }) if *next != to => to = *next,
                    _ => break,
                }
            }
            to
        };
        for i in 0..self.code.len() {
            let mut ins = self.code[i];
            each_target(&mut ins, &mut |l| *l = target(&self.code, *l));
            self.code[i] = ins;
        }
        for s in &mut self.switches {
            for (_, l) in s.small.iter_mut() {
                *l = target(&self.code, *l);
            }
            for l in s.map.values_mut() {
                *l = target(&self.code, *l);
            }
            s.default = target(&self.code, s.default);
        }
        // What can be reached: from the start and from each branch of
        // `together`.
        let mut seen = vec![false; self.code.len()];
        let mut todo: Vec<u32> = vec![0];
        for t in &self.togethers {
            todo.extend(t.iter().map(|(_, l)| *l));
        }
        while let Some(i) = todo.pop() {
            let i = i as usize;
            if i >= seen.len() || seen[i] {
                continue;
            }
            seen[i] = true;
            let mut ins = self.code[i];
            match ins {
                Ins::Jmp { to } => todo.push(to),
                Ins::Ret { .. } | Ins::Stop { .. } | Ins::Fail { .. } | Ins::NoMatch { .. } => {}
                Ins::Switch { table, .. } => {
                    let s = &self.switches[table as usize];
                    todo.extend(s.small.iter().map(|(_, l)| *l));
                    todo.extend(s.map.values().copied());
                    todo.push(s.default);
                }
                _ => {
                    todo.push(i as u32 + 1);
                    each_target(&mut ins, &mut |l| todo.push(*l));
                }
            }
        }
        self.keep_only(&seen);
        let next: Vec<bool> = (0..self.code.len())
            .map(|i| !matches!(self.code[i], Ins::Jmp { to } if to as usize == i + 1))
            .collect();
        self.keep_only(&next);
    }

    /// Leaves out the instructions not marked in `keep`; every target moves
    /// to where its instruction now is (or the next one kept).
    fn keep_only(&mut self, keep: &[bool]) {
        let mut new_at = Vec::with_capacity(self.code.len() + 1);
        let mut n = 0u32;
        for &k in keep {
            new_at.push(n);
            n += u32::from(k);
        }
        new_at.push(n);
        let mv = |l: &mut u32| *l = new_at[(*l as usize).min(new_at.len() - 1)];
        let mut out = Vec::with_capacity(n as usize);
        for (ins, &k) in self.code.iter().zip(keep) {
            if k {
                let mut ins = *ins;
                each_target(&mut ins, &mut |l| mv(l));
                out.push(ins);
            }
        }
        self.code = out;
        for s in &mut self.switches {
            for (_, l) in s.small.iter_mut() {
                mv(l);
            }
            for l in s.map.values_mut() {
                mv(l);
            }
            mv(&mut s.default);
        }
        for t in &mut self.togethers {
            for (_, l) in t.iter_mut() {
                mv(l);
            }
        }
    }

    fn call(&mut self, callee: &'p Expr, args: &'p [Expr]) -> Op {
        let fname = match &callee.kind {
            ExprKind::Var(n) => n.as_str(),
            _ => return self.fail("unknown function"),
        };
        let field = |f: &'p Expr| match &f.kind {
            ExprKind::Var(f) | ExprKind::Str(f) => Some(f.as_str()),
            _ => None,
        };
        let one = |l: &mut Self, f: Builtin, x: &'p Expr| {
            let a = l.expr(x);
            let dst = l.tmp();
            let none = Op::Const(0);
            l.emit(Ins::Call {
                f,
                dst,
                args: [a, none, none],
            });
            Op::Tmp(dst)
        };
        let two = |l: &mut Self, f: Builtin, x: &'p Expr, y: &'p Expr| {
            let [a, b] = l.pair(x, y);
            let dst = l.tmp();
            l.emit(Ins::Call {
                f,
                dst,
                args: [a, b, Op::Const(0)],
            });
            Op::Tmp(dst)
        };
        match (fname, args) {
            ("count", [x]) => one(self, Builtin::Count, x),
            ("keys", [x]) => one(self, Builtin::Keys, x),
            ("sum", [list, f]) => match field(f) {
                Some(f) => {
                    let f = self.text(f);
                    one(self, Builtin::Sum(f), list)
                }
                None => self.fail(says::needs_field_name("sum")),
            },
            ("read_file", [path]) => one(self, Builtin::ReadFile, path),
            ("first", [list]) => one(self, Builtin::First, list),
            ("last", [list]) => one(self, Builtin::Last, list),
            ("part", [list, from, to]) => {
                // `from` is checked before `to` is worked out.
                let ops = if self.emits(to) {
                    let [a, b] = self.pair(list, from);
                    let b = self.in_tmp(b);
                    let what = self.text("part");
                    self.emit(Ins::NeedInt {
                        a: Op::Reg(b),
                        what,
                    });
                    let c = self.expr(to);
                    [a, Op::Tmp(b), c]
                } else {
                    let ops = self.operands(&[list, from, to]);
                    [ops[0], ops[1], ops[2]]
                };
                let dst = self.tmp();
                self.emit(Ins::Call {
                    f: Builtin::Part,
                    dst,
                    args: ops,
                });
                Op::Tmp(dst)
            }
            ("item", [list, i]) => two(self, Builtin::Item, list, i),
            ("value_or", [x, default]) => {
                // The default is worked out only when it is needed.
                let a = self.expr(x);
                let r = self.in_tmp(a);
                let (yes, no, end) = (self.label(), self.label(), self.label());
                let dst = self.tmp();
                self.emit(Ins::BrMissing {
                    a: Op::Reg(r),
                    t: no,
                    f: yes,
                });
                self.place(yes);
                self.emit(Ins::Mov { dst, a: Op::Tmp(r) });
                self.emit(Ins::Jmp { to: end });
                self.place(no);
                self.expr_to(default, dst);
                self.place(end);
                Op::Tmp(dst)
            }
            ("sort", [list, rest @ ..]) => {
                let f = match rest {
                    [] => None,
                    [f] => match field(f) {
                        Some(f) => Some(self.text(f)),
                        None => return self.fail(says::needs_field_name("sort")),
                    },
                    _ => return self.fail(says::SORT_VALUES),
                };
                one(self, Builtin::Sort(f), list)
            }
            ("div" | "rem", [a, b]) => {
                let f = if fname == "div" {
                    Builtin::Div
                } else {
                    Builtin::Rem
                };
                if self.emits(b) {
                    // `a` is checked before `b` is worked out.
                    let x = self.expr(a);
                    let x = self.in_tmp(x);
                    let what = self.text(fname);
                    self.emit(Ins::NeedInt {
                        a: Op::Reg(x),
                        what,
                    });
                    let y = self.expr(b);
                    let dst = self.tmp();
                    self.emit(Ins::Call {
                        f,
                        dst,
                        args: [Op::Tmp(x), y, Op::Const(0)],
                    });
                    Op::Tmp(dst)
                } else {
                    two(self, f, a, b)
                }
            }
            _ => {
                let f = TextFn::of(fname);
                let name = self.text(fname);
                let ops = self.operands(&args.iter().collect::<Vec<_>>());
                let dst = self.tmp();
                match ops.as_slice() {
                    [a] => self.emit(Ins::Call {
                        f: Builtin::Text(f, name),
                        dst,
                        args: [*a, Op::Const(0), Op::Const(0)],
                    }),
                    [a, b] => self.emit(Ins::Call {
                        f: Builtin::Text(f, name),
                        dst,
                        args: [*a, *b, Op::Const(0)],
                    }),
                    _ => {
                        self.lists.push(ops.into());
                        let args = (self.lists.len() - 1) as u32;
                        self.emit(Ins::CallN { f, name, dst, args });
                    }
                }
                Op::Tmp(dst)
            }
        }
    }
}

/// Calls `f` on each label an instruction may jump to (not the next
/// instruction, nor the labels of a switch table).
fn each_target(ins: &mut Ins, f: &mut impl FnMut(&mut u32)) {
    match ins {
        Ins::Jmp { to } => f(to),
        Ins::Br { t, f: e, .. }
        | Ins::BrCmp { t, f: e, .. }
        | Ins::BrCmpInt { t, f: e, .. }
        | Ins::BrText { t, f: e, .. }
        | Ins::BrEq { t, f: e, .. }
        | Ins::BrIn { t, f: e, .. }
        | Ins::BrMissing { t, f: e, .. }
        | Ins::BrSet { t, f: e, .. } => {
            f(t);
            f(e);
        }
        Ins::IterNext { exit, .. } | Ins::RangeNext { exit, .. } => f(exit),
        _ => {}
    }
}

/// The register an instruction writes its value to, for those that write
/// one value and nothing else.
fn dst_of(i: &mut Ins) -> Option<&mut Reg> {
    match i {
        Ins::Field { dst, .. }
        | Ins::Index { dst, .. }
        | Ins::Has { dst, .. }
        | Ins::Neg { dst, .. }
        | Ins::IsText { dst, .. }
        | Ins::Bin { dst, .. }
        | Ins::Add { dst, .. }
        | Ins::AddInt { dst, .. }
        | Ins::SubInt { dst, .. }
        | Ins::MulInt { dst, .. }
        | Ins::Call { dst, .. }
        | Ins::CallN { dst, .. }
        | Ins::List { dst, .. }
        | Ins::Record { dst, .. }
        | Ins::Run { dst, .. } => Some(dst),
        _ => None,
    }
}

/// `x.a.b` as its first name and the names of the fields, when it is only
/// a name and fields.
fn path_of(e: &Expr) -> Option<(&str, Vec<&str>)> {
    match &e.kind {
        ExprKind::Var(n) => Some((n, vec![])),
        ExprKind::Field(base, f) => {
            let (root, mut names) = path_of(base)?;
            names.push(&f.name);
            Some((root, names))
        }
        _ => None,
    }
}

/// The value of `e` when it is a value written in the program.
fn const_of(e: &Expr) -> Option<Value> {
    Some(match &e.kind {
        ExprKind::Int(n) => Value::Int(*n),
        ExprKind::Float(f) => Value::Num(*f),
        ExprKind::Str(s) => Value::text(s.as_str()),
        ExprKind::Bool(b) => Value::Bool(*b),
        ExprKind::Missing => Value::Missing,
        ExprKind::NewTable(_) => Value::table(BTreeMap::new()),
        ExprKind::List(items) => Value::list(items.iter().map(const_of).collect::<Option<_>>()?),
        _ => return None,
    })
}

/// Whether lowering `e` emits instructions (which may fail or do
/// something), rather than giving an operand alone. Must agree with
/// [`Lower::expr`] (checked in debug builds).
fn emits_code_in(l: &Lower, e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::Missing
        | ExprKind::NewTable(_)
        | ExprKind::Var(_) => false,
        ExprKind::List(_) => const_of(e).is_none(),
        // A path, or an option of a choice with fields written without
        // fields: an operand. A field of an answer fails, which is code.
        ExprKind::Field(..) => match path_of(e) {
            Some((root, _)) => {
                l.lookup(root).is_none()
                    && e.as_qual()
                        .and_then(|q| l.rt.variant_kind(l.m, &q))
                        .is_none()
            }
            None => true,
        },
        _ => true,
    }
}

/// Whether working out `e` may read the variable `n`: it names it, or runs
/// a flow (which may be given `n` by name).
fn may_read(e: &Expr, n: &str) -> bool {
    match &e.kind {
        ExprKind::Var(v) => v == n,
        ExprKind::Run(_) => true,
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::Missing
        | ExprKind::NewTable(_) => false,
        ExprKind::Field(b, _) | ExprKind::Unary(_, b) => may_read(b, n),
        ExprKind::Index(a, b) | ExprKind::Has(a, b) | ExprKind::Binary(_, a, b) => {
            may_read(a, n) || may_read(b, n)
        }
        ExprKind::Call(f, args) => may_read(f, n) || args.iter().any(|a| may_read(a, n)),
        ExprKind::OneOf { value, items, .. } => {
            may_read(value, n) || items.iter().any(|i| may_read(i, n))
        }
        ExprKind::List(items) => items.iter().any(|i| may_read(i, n)),
        ExprKind::Record { fields, .. } => fields.iter().any(|(_, v)| may_read(v, n)),
        ExprKind::Update(b, fields) => may_read(b, n) || fields.iter().any(|(_, v)| may_read(v, n)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An IR of `regs` registers running `code`, with no tables but one
    /// constant (`missing`) and the paths given.
    fn ir(regs: u32, code: Vec<Ins>, paths: Vec<PathInfo>) -> Ir {
        Ir {
            module: 0,
            decl: 0,
            regs,
            vars: 0,
            inputs: Box::new([]),
            distinct_inputs: true,
            fits: Box::new([]),
            schemas: Box::new([]),
            code: code.into(),
            consts: Box::new([Value::Missing]),
            texts: Box::new([]),
            names: Box::new([]),
            updates: Box::new([]),
            paths: paths.into(),
            lists: Box::new([]),
            records: Box::new([]),
            calls: Box::new([]),
            asks: Box::new([]),
            switches: Box::new([]),
            togethers: Box::new([]),
            inlines: Box::new([]),
            native: Default::default(),
        }
    }

    #[test]
    fn the_verifier_rejects_a_register_out_of_the_frame() {
        let ret = Ins::Ret { a: Op::Tmp(1) };
        let mov = |dst| Ins::Mov {
            dst,
            a: Op::Const(0),
        };
        assert!(ir(2, vec![mov(1), ret], vec![]).verify().is_ok());
        let e = ir(2, vec![mov(2), ret], vec![]).verify().unwrap_err();
        assert!(
            e.contains("instruction 0") && e.contains("register 2, of 2"),
            "{e}"
        );
        // An operand read, a range cleared, a jump, and a path's slot.
        let read = Ins::Ret { a: Op::Var(7, 0) };
        assert!(ir(2, vec![read], vec![]).verify().is_err());
        let clear = Ins::ClearRange { from: 0, to: 3 };
        assert!(ir(2, vec![clear, ret], vec![]).verify().is_err());
        assert!(ir(2, vec![Ins::Jmp { to: 5 }], vec![]).verify().is_err());
        let path = PathInfo {
            slot: 9,
            names: Box::new([]),
            unset: Ok(0),
        };
        let e = ir(2, vec![ret], vec![path]).verify().unwrap_err();
        assert!(e.contains("a path"), "{e}");
    }
}
