//! The typed IR (TIR) of a flow (spec/typed.md §2.2, §2.7; M9 T4).
//!
//! A flow becomes a list of **blocks** over typed **registers**:
//!
//! - **Registers.** Each register has a type of the project's type table
//!   ([`Types`]) and so a layout ([`Layouts`]): a frame is a block of bytes
//!   with each register at a fixed offset ([`RegInfo::at`], 8-aligned).
//!   Inputs come first, then variables, the presence flags of variables
//!   that may be read before they are set; loop items and temporaries
//!   follow in the order lowering makes them.
//!   A temporary is written by one instruction (or, for a value worked out
//!   by branches, one per branch) and has a register of its own: lowering
//!   never reuses registers, a later pass may.
//! - **Blocks.** A block is a list of instructions ([`Inst`]) that may
//!   fail but never jump, then one terminator ([`Term`]) that jumps,
//!   returns or fails. Block 0 is where the flow starts; the branches of
//!   `together` are blocks entered by [`Inst::Together`].
//! - **Instructions** are flat and `Copy`: registers, small numbers, and
//!   indices into the flow's tables (constants, texts, lists of
//!   registers, records, calls, questions, switches). Each is specialized
//!   for the types of its operands; the verifier ([`Tir::verify`]) checks
//!   that every operand has the type its instruction needs.
//! - **`dyn`.** A register of type `dyn` holds today's `Value`; what is
//!   not typed is done on such registers by [`Inst::Dyn`] (today's runtime
//!   operations), and [`Inst::ToDyn`] and [`Inst::FromDyn`] are the only
//!   places where a typed value meets a `Value` (§3.9).
//!
//! TIR is made only when asked (`PROM_TIR_DUMP`, tests); no engine runs it
//! yet. Internal: nothing here is part of the language.

mod balance;
mod bridge;
mod closed;
mod exact;
mod inline;
pub(crate) mod keep;
mod lift;
// Lowering in Rust: not in the browser playground, which lowers with
// `selfhost/lower.prom` alone (spec/typed.md §6.93).
#[cfg(not(target_arch = "wasm32"))]
mod lower;
mod lower_decls;
pub(crate) mod lowered;
mod regs;
mod walk;
/// A conversion that fails whatever the value: the flow runs with every
/// value `dyn` (`tvm::NEVER_FITS`).
pub(crate) const R_NEVER: &str = "a value that is never of the type the checker gives its place";
pub(crate) use lower_decls::lower_decls;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use lower_decls::parts as name_parts;
pub use lower_decls::type_name;
pub(crate) use walk::walk_stmts;
mod own;
#[cfg(test)]
mod own_tests;
#[cfg(test)]
mod reference;

pub use own::{OwnCounts, Signatures};

pub use bridge::Bridge;

use super::Runtime;
use crate::ast::Decl as TreeDecl;
use crate::decls::Decl;
use crate::ops::BinOp;
use crate::project::Project;
use crate::typed::{Kind, Layouts};
use crate::types::{Keys, Type, TypeId, Types};
use crate::value::{Text, Value};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// A register of a frame.
pub type Reg = u32;
/// A block of a flow.
pub type BlockId = u32;

/// What a register holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Input,
    Var,
    /// Whether a variable has a value yet (yes/no): only for variables some
    /// read may find without one (spec/typed.md §2.1).
    Present,
    /// The item of a loop.
    Item,
    Temp,
}

#[derive(Clone, Debug)]
pub struct RegInfo {
    pub ty: TypeId,
    /// The offset of the register in the frame, in bytes (8-aligned).
    pub at: u32,
    pub role: Role,
    /// The variable, input or loop item it holds.
    pub name: Option<Box<str>>,
    /// Whether the flow owns what the register holds (spec/typed.md §4.2),
    /// once the ownership pass has run.
    pub own: Own,
}

/// What a register's value is to the flow (spec/typed.md §4.2), decided by
/// the ownership pass ([`Tir::owned`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Own {
    /// A value without pointers (or the pass has not run): copied as bytes,
    /// never counted.
    Bytes,
    /// The flow holds one count of the value while the register is live:
    /// it moves it, gives it or drops it.
    Owned,
    /// Someone else keeps the value alive while the register is read (the
    /// caller, the constants, a list or record the flow holds): never
    /// dropped, copied with a [`Inst::Dup`] where it must become owned.
    Borrowed,
}

/// A part of a register that ownership follows on its own: the whole
/// value ([`WHOLE`]), or, in a record kept in place, one field with
/// pointers (its number) or the `extra` word ([`EXTRA`]) (spec/typed.md
/// §4.3, field paths).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Part {
    pub reg: Reg,
    pub field: u32,
}

/// [`Part::field`]: the whole register.
pub const WHOLE: u32 = u32::MAX;
/// [`Part::field`]: the `extra` word of a record kept in place.
pub const EXTRA: u32 = u32::MAX - 1;

/// A constant ([`Inst::Const`]); its type is the register it is put in.
#[derive(Clone, Debug)]
pub enum Konst {
    /// An `integer`, or a whole `number`.
    Int(i64),
    /// A `number` with a fraction, as written (`2.0` stays one).
    Num(f64),
    Bool(bool),
    Text(Text),
    /// `missing`, as a value of `missing` or of `T, optional`.
    Missing,
    /// What a flow without `gives` gives.
    Nothing,
    /// An option of a choice without fields, by its number.
    Option(u32),
    /// `[]` of the register's list type.
    EmptyList,
    /// `table of ...`, empty.
    EmptyTable,
    /// A `dyn` constant.
    Dyn(Value),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntOp {
    /// Checked for overflow, as today.
    Add,
    Sub,
    Mul,
    /// `div` and `rem`: rounded down; dividing by zero fails.
    Div,
    Rem,
    /// `a + b` that cannot overflow, so is not checked: the step of a
    /// loop's counter, which lowering makes only where the counter was
    /// found below a bound just before (spec/typed.md §6.26).
    Step,
    /// The integers as 64 bits (spec/system.md §4): `bit and`, `bit or`,
    /// `bit xor`, never failing.
    And,
    Or,
    Xor,
    /// `shifted left by`, `shifted right by` (zeros brought in) and
    /// `rotated left by`, `rotated right by`: by 0 to 63 bits, else the run
    /// fails.
    Shl,
    Shr,
    Rotl,
    Rotr,
    /// `wrapping plus`, `wrapping minus`, `wrapping times`: modulo 2^64,
    /// never failing.
    WrapAdd,
    WrapSub,
    WrapMul,
}

impl IntOp {
    /// Whether the operation is one of the bit operations of
    /// spec/system.md §4 ([`IntOp::bits`]).
    pub fn is_bits(self) -> bool {
        !matches!(
            self,
            IntOp::Add | IntOp::Sub | IntOp::Mul | IntOp::Div | IntOp::Rem | IntOp::Step
        )
    }

    /// Whether it moves bits by a number of places, which must be 0 to 63.
    pub fn is_shift(self) -> bool {
        matches!(self, IntOp::Shl | IntOp::Shr | IntOp::Rotl | IntOp::Rotr)
    }

    /// A bit operation ([`IntOp::is_bits`]) of `x` and `y`: what every
    /// engine gives, or `None` for a shift or rotation by a number outside
    /// 0 to 63 (the run fails, `says::shifted_by`).
    #[inline]
    pub fn bits(self, x: i64, y: i64) -> Option<i64> {
        let by = || u32::try_from(y).ok().filter(|&n| n < 64);
        Some(match self {
            IntOp::And => x & y,
            IntOp::Or => x | y,
            IntOp::Xor => x ^ y,
            IntOp::Shl => ((x as u64) << by()?) as i64,
            IntOp::Shr => ((x as u64) >> by()?) as i64,
            IntOp::Rotl => x.rotate_left(by()?),
            IntOp::Rotr => x.rotate_right(by()?),
            IntOp::WrapAdd => x.wrapping_add(y),
            IntOp::WrapSub => x.wrapping_sub(y),
            IntOp::WrapMul => x.wrapping_mul(y),
            IntOp::Add | IntOp::Sub | IntOp::Mul | IntOp::Div | IntOp::Rem | IntOp::Step => {
                unreachable!("not a bit operation")
            }
        })
    }

    /// The bit operation a built-in's name (its phrase words, as the parser
    /// names it) stands for.
    pub fn of_bits(name: &str) -> Option<IntOp> {
        Some(match name {
            "bit and" => IntOp::And,
            "bit or" => IntOp::Or,
            "bit xor" => IntOp::Xor,
            "shifted left by" => IntOp::Shl,
            "shifted right by" => IntOp::Shr,
            "rotated left by" => IntOp::Rotl,
            "rotated right by" => IntOp::Rotr,
            "wrapping plus" => IntOp::WrapAdd,
            "wrapping minus" => IntOp::WrapSub,
            "wrapping times" => IntOp::WrapMul,
            _ => return None,
        })
    }

    /// The phrase words of a bit operation (the inverse of
    /// [`IntOp::of_bits`]).
    pub fn bits_name(self) -> &'static str {
        match self {
            IntOp::And => "bit and",
            IntOp::Or => "bit or",
            IntOp::Xor => "bit xor",
            IntOp::Shl => "shifted left by",
            IntOp::Shr => "shifted right by",
            IntOp::Rotl => "rotated left by",
            IntOp::Rotr => "rotated right by",
            IntOp::WrapAdd => "wrapping plus",
            IntOp::WrapSub => "wrapping minus",
            IntOp::WrapMul => "wrapping times",
            _ => "",
        }
    }
}

/// The most bytes of items an [`Inst::Reserve`] makes room for: a loop
/// that adds more grows its list as any `add` does, and one that stops
/// early has not taken more than this.
pub const RESERVE_BYTES: usize = 16 << 20;

/// How many items an [`Inst::Reserve`] from `lo` to `hi`, `times` items a
/// round, makes room for, of items of `size` bytes.
pub fn reserve_count(lo: i64, hi: i64, times: u32, size: usize) -> usize {
    let n = (i128::from(hi) - i128::from(lo) + 1).max(0) * i128::from(times);
    let most = RESERVE_BYTES / size.max(1);
    n.clamp(0, most as i128) as usize
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NumOp {
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    pub fn of(op: BinOp) -> Option<CmpOp> {
        Some(match op {
            BinOp::Eq => CmpOp::Eq,
            BinOp::Ne => CmpOp::Ne,
            BinOp::Lt => CmpOp::Lt,
            BinOp::Le => CmpOp::Le,
            BinOp::Gt => CmpOp::Gt,
            BinOp::Ge => CmpOp::Ge,
            _ => return None,
        })
    }
}

/// [`Inst::Convert`]: a value of one type given where a wider one is
/// expected (`Types::fits`). Never fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Conv {
    /// `integer` to `number` (whole).
    IntToNum,
    /// `T` to `T, optional`.
    Some,
    /// Anything else that fits: a structural record to a declared one
    /// (fields moved into place, the others into `extra`, §3.5), a list
    /// or table of those, a choice to one with the same options.
    Widen,
}

/// Why a `dyn` value is checked to have a type ([`Inst::FromDyn`]): what
/// a failure says (today's message for the same check, made by the
/// engine from the value).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Why {
    /// The checker's type of a value whose operation was not typed (a
    /// checked widening, §2.4). A value of another type fails, naming both.
    Value,
    /// The answer of an `ask`, already checked by `vm_ask`: adopted.
    Answer,
    /// A condition: "a condition must be yes/no, got ...".
    Condition,
    /// A value a built-in or a statement checks first (`NeedInt`,
    /// `NeedText` today); the text names what checks it (`part`,
    /// `for each ... from`, `set ...[...] to`), or `for each` (a list).
    Need(u32),
    /// A value given to input named by the text: today's check of the
    /// values given to a flow (`vm_start`), with its message.
    Input(u32),
    /// What a flow with every value `dyn` gave (a bridge, §5.3).
    Result,
}

/// The built-ins and operations too large to inline, as functions of the
/// runtime kernel (spec/typed.md §6.1), each at fixed types
/// ([`kernel_result`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KFn {
    /// `text + text`.
    Concat,
    /// `list + list`.
    ListConcat,
    Keys,
    /// `sum(list, field)`: the number of the field in the item's body.
    Sum(u32),
    ReadFile,
    First,
    Last,
    PartText,
    PartList,
    Sort,
    /// `sort(list, field)`.
    SortBy(u32),
    Characters,
    Trim,
    Lower,
    Upper,
    Lines,
    StartsWith,
    EndsWith,
    Contains,
    Split,
    Join,
    TextOf,
    NumberOf,
    IntegerOf,
    IsLetter,
    IsNumeric,
    IsMark,
    Normalize,
    Decompose,
    CharacterOf,
    /// `a is one of list`: whether an item of the list is `a`.
    ListHas,
    /// `character code of c` (spec/system.md §3).
    CharacterCode,
    /// `character codes of t`.
    CharacterCodes,
    /// `position of p in t from i` (`i` is 1 when it is not written).
    Position,
    /// `a as unsigned text` (spec/system.md §4).
    UnsignedText,
    /// `a as hex`.
    Hex,
    /// `t as bytes` (spec/system.md §5.2): the same memory.
    BytesOfText,
    /// `l as bytes`, `l` a list of integers.
    BytesOfList,
    /// `b as text`: the text, or `missing` when the bytes are not UTF-8.
    BytesText,
    /// `b as hex`.
    BytesHex,
    /// `digest of b`: BLAKE3, 32 bytes.
    Digest,
    /// `byte i of b`, on (bytes, integer).
    ByteAt,
    /// `bytes a to b of data`, on (bytes, integer, integer).
    BytesPart,
    /// `a + b` on bytes.
    BytesConcat,
    /// `b starts with p`, `b ends with p`, `b contains p` on bytes.
    BytesStartsWith,
    BytesEndsWith,
    BytesContains,
    /// `position of p in b from i` on bytes, on (bytes, bytes, integer).
    BytesPosition,
    /// `<kind> at i of b` (spec/system.md §5.4; the kind's
    /// `bytes::IntKind::code`), on (bytes, integer): an integer, or a
    /// number for `float`.
    IntAt(u32),
    /// The bytes `add <kind> n to buf` adds, on an integer (a number for
    /// `float`).
    IntBytes(u32),
    /// The byte `add byte n to buf` adds.
    Byte,
    /// `set <kind> at i of buf to n`, on (bytes, integer, integer or
    /// number): the bytes with `n` written over; in place when the first
    /// value is handed over (`Inst::Kernel` followed by its drop) and
    /// held once.
    SetIntAt(u32),
    /// An operation of the system layer (spec/system.md §8, §9;
    /// `system::Op::code`: the operation, and whether `try` is before it,
    /// which makes it give an outcome).
    System(u32),
    /// `x or stop` (spec/system.md §6.3), on an outcome: its value, or the
    /// run stops with its problem's message.
    OrStop,
    /// `set item i of xs to v` (spec/core.md §5.2), on (a list, integer, a
    /// value of its items' type): the list with item `i` replaced; in
    /// place when the list is handed over (`Inst::Kernel` followed by its
    /// drop) and held once.
    SetItem,
}

/// The operations on `dyn` values: today's runtime operations, with their
/// messages. Their values are `dyn`, except the comparisons, which give
/// yes/no.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DynOp {
    /// `a.name` (the text).
    Field(u32),
    /// `a[b]`.
    Index,
    /// `a has b`: yes/no.
    Has,
    /// `+`.
    Add,
    /// `-`, `*`, `/`.
    Arith(BinOp),
    /// `-a`.
    Neg,
    /// A comparison (`is`, `<`, ...): yes/no.
    Cmp(BinOp),
    /// `a is one of b`, `b` one value: yes/no.
    In,
    /// `a is "text"`: yes/no.
    IsText(u32),
    /// `a is missing`: yes/no.
    IsMissing,
    /// A built-in by its name (the text), on any values.
    Builtin(u32),
    /// A record written out: the names of its fields (a list of texts in
    /// [`Tir::lists`], as texts), the values in written order.
    Record(u32),
    /// A list of the values.
    List,
    /// `a with name: b`.
    With(u32),
    /// `add b to a` (`a` is the destination, changed in place); the text
    /// names the list.
    Push(u32),
    /// `set a[b] to c` (`a` the destination).
    SetEntry(u32),
    /// `remove b from a` (`a` the destination).
    Remove(u32),
    /// The value given to input `k` of the flow (`a`, changed in place)
    /// given the shape its declaration names, as a flow whose values are
    /// all `dyn` checks its inputs when it starts (`vm_start`, with its
    /// messages; spec/typed.md §6.74).
    Input(u32),
}

/// An instruction: does one thing, may fail (a failure ends the flow with
/// it), never jumps.
#[derive(Clone, Copy, Debug, Hash)]
pub enum Inst {
    /// `dst = consts[k]`.
    Const {
        dst: Reg,
        k: u32,
    },
    /// `dst = src`, of one type: the bytes copied, no count changed (a
    /// view of `src`'s value, or, with a [`Inst::Dup`] of `dst` after it,
    /// a copy).
    Copy {
        dst: Reg,
        src: Reg,
    },
    /// `dst = src`, the value handed over: `src` holds nothing after it
    /// (spec/typed.md §4.3). The same bytes as [`Inst::Copy`]; only the
    /// count balance (§4.4) tells the two apart.
    Move {
        dst: Reg,
        src: Reg,
    },
    /// With `mv`, `src`'s value is handed over (as [`Inst::Move`]); else
    /// `dst` is a view of it.
    Convert {
        dst: Reg,
        src: Reg,
        how: Conv,
        mv: bool,
    },
    /// `src`, of type `T, optional`, as a `T`; fails when it is `missing`
    /// with the message `why` (a text), or, with `why` 0, as a value the
    /// checker said is there that is not (spec/typed.md §2.7). With `mv`,
    /// `src`'s value is handed over; else `dst` is a view of it.
    Narrow {
        dst: Reg,
        src: Reg,
        why: u32,
        mv: bool,
    },
    /// `dst` (`dyn`) = `src` as today's runtime has it (`ToDyn`, §3.9).
    ToDyn {
        dst: Reg,
        src: Reg,
    },
    /// `dst` = `src` (`dyn`) as a value of `dst`'s type (`FromDyn`), checked.
    FromDyn {
        dst: Reg,
        src: Reg,
        why: Why,
    },
    /// On integers.
    Int {
        op: IntOp,
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    /// On numbers.
    Num {
        op: NumOp,
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    /// `-a`: an integer (checked) or a number.
    Neg {
        dst: Reg,
        a: Reg,
    },
    /// Integers compared: as the language compares them (as numbers,
    /// `f64`), or, with `exact`, as integers (the counters of loops, as
    /// today's loops compare them).
    ICmp {
        op: CmpOp,
        exact: bool,
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    NCmp {
        op: CmpOp,
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    /// `a is b` (`ne`: `is not`) on two values of one type: today's `==`
    /// for that type (texts as two words when kept in place, records field
    /// by field, ...).
    Eq {
        dst: Reg,
        a: Reg,
        b: Reg,
        ne: bool,
    },
    Not {
        dst: Reg,
        a: Reg,
    },
    /// Whether `src` (`T, optional`) is `missing`.
    IsMissing {
        dst: Reg,
        src: Reg,
    },
    /// Whether `src` (a choice, with fields or not) is option `option`.
    IsOption {
        dst: Reg,
        src: Reg,
        option: u32,
    },
    /// How many items a list or table has, or characters a text.
    Len {
        dst: Reg,
        src: Reg,
    },
    /// A kernel function on the registers of `lists[args]`.
    Kernel {
        f: KFn,
        dst: Reg,
        args: u32,
    },
    /// A record, or an option of a choice with fields ([`RecordInfo`]).
    Record {
        dst: Reg,
        rec: u32,
    },
    /// Field `field` (its number in the record's body) of a record: a view
    /// of it (a copy with a [`Inst::Dup`] of `dst` after it).
    Field {
        dst: Reg,
        src: Reg,
        field: u32,
    },
    /// Field `field` of a record kept in place, handed over: the record
    /// holds nothing there after it (a partial move, spec/typed.md §4.3).
    Take {
        dst: Reg,
        src: Reg,
        field: u32,
    },
    /// Field `field` of a boxed record, handed over when its block is held
    /// once (the field is left all zero bytes, which dropping frees
    /// nothing for, until a `With` sets it or the record is dropped), else
    /// copied (a [`Inst::Field`] then a [`Inst::Dup`]): what `dst` gets is
    /// owned either way. Made after ownership ([`lift`]) only where nothing
    /// reads the record but its other fields until it is given to a `With`
    /// of that field or dropped (spec/typed.md §4.8).
    Lift {
        dst: Reg,
        src: Reg,
        field: u32,
    },
    /// Field `field` of option `option` of a choice with fields; with
    /// `check`, fails unless `src` is that option (a field the options
    /// share is at one offset in each, and read without).
    OptionField {
        dst: Reg,
        src: Reg,
        option: u32,
        field: u32,
        check: bool,
    },
    /// `dst = src with field: val` (a record; `val` of the field's type).
    /// `src` and `val` are given to it: a boxed record held once is changed
    /// in place, else copied first (spec/typed.md §4.4); with `once`, it is
    /// known to be held once (a record kept in place always is), so no test
    /// is needed.
    With {
        dst: Reg,
        src: Reg,
        field: u32,
        val: Reg,
        once: bool,
    },
    /// A list of the registers of `lists[items]`.
    List {
        dst: Reg,
        items: u32,
    },
    /// `list[at]`, counted from 1; a number outside the list fails.
    Index {
        dst: Reg,
        list: Reg,
        at: Reg,
    },
    /// Item `at` of `list`, counted from 0, which lowering keeps inside
    /// the list (loops): not checked.
    ItemAt {
        dst: Reg,
        list: Reg,
        at: Reg,
    },
    /// `add val to list`: `list` changed in place when held once (with
    /// `once`, known to be), else copied first; `val` is given to it.
    Push {
        list: Reg,
        val: Reg,
        once: bool,
    },
    /// Room in `list` for `times` items for each round of a loop from `lo`
    /// to `hi` (none when it has no round; at most [`RESERVE_BYTES`] of
    /// them): the items such a loop adds to it (spec/typed.md §6.26,
    /// [`reserve_count`]). Nothing a
    /// program can see changes: a list held once is grown (moved if it
    /// must be), the empty list made a block of that room, a list held
    /// more than once left as it is (an `add` copies it). Never fails.
    Reserve {
        list: Reg,
        lo: Reg,
        hi: Reg,
        times: u32,
    },
    /// `table[key]`: `T, optional`.
    TableGet {
        dst: Reg,
        table: Reg,
        key: Reg,
    },
    TableHas {
        dst: Reg,
        table: Reg,
        key: Reg,
    },
    /// `set table[key] to val` (`val` of `T`, or of `T, optional`: then
    /// `missing` fails with today's message); `name` names the table.
    TableSet {
        table: Reg,
        key: Reg,
        val: Reg,
        name: u32,
        once: bool,
    },
    TableRemove {
        table: Reg,
        key: Reg,
        once: bool,
    },
    /// Runs another flow ([`CallInfo`]), with the calling convention of
    /// §5.1, or through its bridge when it runs with every value `dyn`.
    Call {
        dst: Reg,
        call: u32,
    },
    /// Asks ([`AskInfo`]): the answer, checked by `vm_ask`, as `dyn`.
    Ask {
        dst: Reg,
        ask: u32,
    },
    /// Runs the branches of `together` ([`Tir::togethers`]).
    Together {
        t: u32,
    },
    /// Where a flow is run in place ([`inline`]): fails as a `run` of it
    /// would when flows already run each other as deep as they may. In
    /// code put in place `more` levels below the flow's own (a flow put in
    /// place in itself, or in a flow put in place in turn), as a `run`
    /// from that deeper level would (spec/typed.md §6.24).
    Deep {
        more: u32,
    },
    /// One more round of `repeat while`: fails with the text `msg` past
    /// [`Tir::max_repeat`].
    Tick {
        counter: Reg,
        msg: u32,
    },
    /// An operation on `dyn` values, on the registers of `lists[args]`.
    Dyn {
        op: DynOp,
        dst: Reg,
        args: u32,
    },
    /// One more count of each pointer of `src`'s value (spec/typed.md
    /// §4.3): the register keeps its value, and one more holder may be given
    /// it.
    Dup {
        src: Reg,
    },
    /// Drops `src`'s value: one count less of each pointer, each block
    /// freed with its last count.
    Drop {
        src: Reg,
    },
    /// Drops field `field` of a record kept in place, or its `extra` word
    /// ([`EXTRA`]): the rest is moved out or dropped elsewhere.
    DropField {
        src: Reg,
        field: u32,
    },
}

/// How a block ends.
#[derive(Clone, Copy, Debug, Hash)]
pub enum Term {
    Jmp(BlockId),
    /// On `cond` (yes/no).
    Br {
        cond: Reg,
        t: BlockId,
        f: BlockId,
    },
    /// To the block of the case `src` is ([`SwitchInfo`]).
    Switch {
        src: Reg,
        table: u32,
    },
    /// `finish`: `src` has the flow's `gives` type.
    Ret {
        src: Reg,
    },
    /// The end of a branch of `together`: its value.
    Yield {
        src: Reg,
    },
    /// `stop with` (`src` a text or `dyn`).
    Stop {
        src: Reg,
    },
    /// Fails with the text `msg`.
    Fail {
        msg: u32,
    },
    /// No `when` matched `src`.
    NoMatch {
        src: Reg,
    },
}

#[derive(Clone, Debug)]
pub struct Block {
    pub code: Vec<Inst>,
    pub end: Term,
    /// Once ownership is explicit ([`Tir::owned`]): for each instruction,
    /// what the flow holds that must be dropped if it fails, as an index
    /// into [`Tir::unwinds`] (0: nothing). Its operands given to it are not
    /// in it: an instruction that fails drops what it was given.
    pub unwind: Vec<u32>,
}

/// [`Inst::Record`]: the value of each field of the type's body, in the
/// body's order (`None`: left out, an optional field), and for a choice
/// with fields, the option.
#[derive(Clone, Debug)]
pub struct RecordInfo {
    pub option: Option<u32>,
    pub values: Box<[Option<Reg>]>,
}

/// [`Inst::Call`].
#[derive(Clone, Debug)]
pub struct CallInfo {
    pub module: usize,
    pub decl: usize,
    pub flow: String,
    /// The value of each input, in the callee's order, at its type.
    pub args: Box<[Reg]>,
    /// Once ownership is explicit: whether the callee takes each input
    /// (owned, given away by the caller) or borrows it (spec/typed.md §4.2,
    /// §5.1). Empty before.
    pub owned: Box<[bool]>,
    /// The callee's input types and what it gives (its [`Bridge`]).
    pub inputs: Box<[TypeId]>,
    pub gives: TypeId,
    /// How many levels below the flow's own the call is made: 0, or more
    /// in a flow put in place in its caller's code where that caller is
    /// the flow itself ([`inline`], spec/typed.md §6.24). The callee runs
    /// `1 + more` levels deeper than the flow, and the call fails as one
    /// made from `more` levels deeper would where flows run too deep.
    pub more: u32,
}

/// [`Inst::Ask`]: everything a run needs of the question, worked out
/// from the tree when the flow is lowered, so that asking reads no tree
/// (spec/typed.md §6.76), and the values it is asked about (`dyn`).
#[derive(Clone, Debug)]
pub struct AskInfo {
    pub name: String,
    pub prompt: String,
    /// The shape of the answer, as the AI is told it and as the answer is
    /// read ([`Runtime::schema`] of the type written after `as`).
    pub answer: crate::value::Schema,
    /// The type written after `as`, which [`AskInfo::answer`] is made of:
    /// what the lowered program's bytes keep of the answer, its shape made
    /// again from it when they are read (spec/tir-codec.md §4.9).
    pub answer_ty: crate::decls::TypeName,
    /// The model named with `using`.
    pub using: Option<String>,
    /// The documents given with `with`, in order.
    pub with: Box<[AskDoc]>,
    pub fallback: bool,
    /// The values asked about, by name: given (`about ...`), or the
    /// flow's inputs.
    pub about: Box<[(String, Reg)]>,
    pub given: bool,
}

/// A document given with `with` ([`AskInfo::with`]): its name as written,
/// and the file it names, from the project's folder; `None` when it names
/// none, which fails the question when it is asked.
#[derive(Clone, Debug)]
pub struct AskDoc {
    pub name: String,
    pub path: Option<String>,
}

/// A case of a [`Term::Switch`].
#[derive(Clone, Debug, PartialEq)]
pub enum Case {
    /// An option of the choice switched on.
    Option(u32),
    /// A text: of a text switched on, the text of an answer outside the
    /// list of a choice, or (on `dyn`) what today's `Switch` matches.
    Text(Text),
}

#[derive(Clone, Debug)]
pub struct SwitchInfo {
    /// The first case written wins.
    pub cases: Box<[(Case, BlockId)]>,
    pub default: BlockId,
}

/// A flow lowered to TIR.
#[derive(Clone, Debug)]
pub struct Tir {
    pub module: usize,
    pub decl: usize,
    pub name: String,
    pub regs: Vec<RegInfo>,
    /// The size of a frame, in bytes.
    pub frame: u32,
    pub inputs: Vec<Reg>,
    /// What `Ret` gives.
    pub gives: TypeId,
    pub blocks: Vec<Block>,
    pub consts: Vec<Konst>,
    pub texts: Vec<Text>,
    /// Lists of registers (values of kernel calls, items, `dyn` values).
    pub lists: Vec<Box<[Reg]>>,
    pub records: Vec<RecordInfo>,
    pub calls: Vec<CallInfo>,
    pub asks: Vec<AskInfo>,
    pub switches: Vec<SwitchInfo>,
    /// Each branch of each `together`: the register its value goes to,
    /// and its block.
    pub togethers: Vec<Box<[(Reg, BlockId)]>>,
    /// For each `together`, the registers of the flow its branches read
    /// (made with ownership): what is marked shared between threads before
    /// the branches run at the same time (spec/typed.md §4.5).
    pub together_reads: Vec<Box<[Reg]>>,
    /// The most rounds a `repeat while` runs ([`Inst::Tick`]).
    pub max_repeat: u64,
    /// How the flow is called from a flow with every value `dyn` and calls it.
    pub bridge: Bridge,
    /// Why each instruction on `dyn` values, `ToDyn` and `FromDyn` was
    /// made: how many times each reason.
    pub reasons: BTreeMap<&'static str, usize>,
    /// The type `dyn`.
    pub dyn_ty: TypeId,
    /// Whether ownership is explicit (spec/typed.md §4): the registers'
    /// [`Own`], the moves, copies ([`Inst::Dup`]), drops and unwinds are
    /// made, and the verifier checks that counts balance.
    pub owned: bool,
    /// What to drop when an instruction fails ([`Block::unwind`]); the
    /// first is empty.
    pub unwinds: Vec<Box<[Part]>>,
    /// For counts ([`OwnCounts`]): the copies and drops of a naive scheme
    /// on the flow as lowered, and the blocks the pass added.
    pub naive: (usize, usize),
    pub edge_blocks: usize,
    /// The first register the ownership pass added (its temporaries).
    pub renamed_from: u32,
}

/// What a run on machine code needs of a flow's TIR, kept apart from it
/// for the flows linked into prom (spec/typed.md §6.52), so that a run
/// reads the TIR of no flow: the flow's inputs and what it gives, the
/// texts, lists, unwinds and switches its instructions name, the bytes of a new
/// frame to zero, and the instructions its machine code runs through the
/// kernel (`K::Slow`), by their place among the flow's instructions.
/// Every part is the TIR's own, so either may be read.
#[derive(Debug)]
pub struct Apart {
    pub inputs: Box<[Reg]>,
    /// The [`Own`] of each input, in order.
    pub owns: Box<[Own]>,
    pub gives: TypeId,
    pub texts: Box<[Text]>,
    pub lists: Box<[Box<[Reg]>]>,
    pub unwinds: Box<[Box<[Part]>]>,
    pub switches: Box<[SwitchInfo]>,
    /// [`Bridge::flow`] and [`Bridge::inputs`] (no shapes: `None`).
    pub flow: String,
    pub bridge: Box<[(String, TypeId, Option<crate::value::Schema>)]>,
    pub zero: Box<[(u32, u32)]>,
    /// Sorted by place.
    pub kernel: Box<[(u32, Inst)]>,
}

/// How a value of a type is given to a flow and given back (spec/typed.md
/// §5.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pass {
    /// In a machine register: `integer`, `yes/no`, a choice, the address
    /// of a block (lists, tables, boxed records, choices with fields).
    Word,
    /// Nothing (`missing`, `nothing`).
    Unit,
    /// By the address of the caller's slot: `number`, a text, `dyn`, a
    /// record in place, an optional value of more than a word.
    Addr,
}

/// [`Pass`] for a value of type `t`.
pub fn passing(layouts: &Layouts, t: TypeId) -> Pass {
    match layouts.get(t).size {
        0 => Pass::Unit,
        1..=8 => Pass::Word,
        _ => Pass::Addr,
    }
}

/// The type a kernel function gives on values of types `args`, or `None`
/// when it takes no such values.
pub fn kernel_result(types: &Types, layouts: &Layouts, f: KFn, args: &[TypeId]) -> Option<TypeId> {
    let ty = |t: TypeId| types.get(t);
    let find = |t: Type| types.find(&t);
    let text = find(Type::Text)?;
    let is = |i: usize, t: TypeId| args.get(i) == Some(&t);
    let list = |i: usize| match args.get(i).map(|&t| ty(t)) {
        Some(Type::List(item)) => Some(*item),
        _ => None,
    };
    let int = find(Type::Integer)?;
    let field_of = |item: TypeId, field: u32| match &layouts.get(item).kind {
        Kind::Record { body, .. } => body.fields.get(field as usize).map(|f| f.ty),
        _ => None,
    };
    let sortable = |t: TypeId| matches!(ty(t), Type::Text | Type::Integer | Type::Number);
    let n = args.len();
    match f {
        KFn::Concat => (n == 2 && is(0, text) && is(1, text)).then_some(text),
        KFn::ListConcat => (n == 2 && list(0).is_some() && args[0] == args[1]).then_some(args[0]),
        KFn::Keys => match args {
            [t] => match ty(*t) {
                Type::Table(_, Keys::Text) => find(Type::List(text)),
                Type::Table(_, Keys::Integer) => find(Type::List(int)),
                _ => None,
            },
            _ => None,
        },
        KFn::Sum(field) => {
            let item = list(0).filter(|_| n == 1)?;
            let t = field_of(item, field)?;
            matches!(ty(t), Type::Integer | Type::Number).then_some(t)
        }
        KFn::ReadFile | KFn::Trim | KFn::Lower | KFn::Upper | KFn::Normalize | KFn::Decompose => {
            (n == 1 && is(0, text)).then_some(text)
        }
        KFn::First | KFn::Last => list(0).filter(|_| n == 1),
        KFn::SetItem => {
            (n == 3 && is(1, int) && list(0).is_some_and(|item| is(2, item))).then_some(args[0])
        }
        KFn::PartText => (n == 3 && is(0, text) && is(1, int) && is(2, int)).then_some(text),
        KFn::PartList => {
            (n == 3 && list(0).is_some() && is(1, int) && is(2, int)).then_some(args[0])
        }
        KFn::Sort => (n == 1 && list(0).is_some_and(sortable)).then_some(args[0]),
        KFn::SortBy(field) => {
            let item = list(0).filter(|_| n == 1)?;
            sortable(field_of(item, field)?).then_some(args[0])
        }
        KFn::Characters | KFn::Lines => {
            if n == 1 && is(0, text) {
                find(Type::List(text))
            } else {
                None
            }
        }
        KFn::Split => {
            if n == 2 && is(0, text) && is(1, text) {
                find(Type::List(text))
            } else {
                None
            }
        }
        KFn::StartsWith | KFn::EndsWith | KFn::Contains => {
            if n == 2 && is(0, text) && is(1, text) {
                find(Type::YesNo)
            } else {
                None
            }
        }
        KFn::Join => (n == 2 && list(0) == Some(text) && is(1, text)).then_some(text),
        KFn::TextOf => match args {
            [t] => match ty(*t) {
                Type::Text | Type::Integer | Type::Number | Type::YesNo => Some(text),
                Type::Choice { .. } if types.variant(*t).is_none() => Some(text),
                _ => None,
            },
            _ => None,
        },
        KFn::NumberOf => {
            if n == 1 && is(0, text) {
                let num = find(Type::Number)?;
                find(Type::Optional(num))
            } else {
                None
            }
        }
        KFn::IntegerOf => {
            if n == 1 && is(0, text) {
                find(Type::Optional(int))
            } else {
                None
            }
        }
        KFn::IsLetter | KFn::IsNumeric | KFn::IsMark => {
            if n == 1 && is(0, text) {
                find(Type::YesNo)
            } else {
                None
            }
        }
        KFn::CharacterOf | KFn::UnsignedText | KFn::Hex => (n == 1 && is(0, int)).then_some(text),
        KFn::CharacterCode => (n == 1 && is(0, text)).then_some(int),
        KFn::CharacterCodes => {
            if n == 1 && is(0, text) {
                find(Type::List(int))
            } else {
                None
            }
        }
        KFn::Position => {
            if n == 3 && is(0, text) && is(1, text) && is(2, int) {
                find(Type::Optional(int))
            } else {
                None
            }
        }
        KFn::ListHas => {
            if n == 2 && list(0) == Some(args[1]) {
                find(Type::YesNo)
            } else {
                None
            }
        }
        KFn::OrStop => match args {
            [t] => match ty(*t) {
                Type::Outcome(v) => Some(*v),
                _ => None,
            },
            _ => None,
        },
        // The system layer (spec/system.md §6, §8): the value, or with
        // `try` the outcome of it, interned when the program has one.
        KFn::System(code) => {
            use crate::runtime::system::{Gives, Op};
            let (op, tried) = Op::of_code(code)?;
            if n != op.arity() || (0..n).any(|i| op.takes_text(i) && !is(i, text)) {
                return None;
            }
            let value = match op.gives() {
                Gives::Text => text,
                Gives::Bytes => find(Type::Bytes)?,
                Gives::YesNo => find(Type::YesNo)?,
                Gives::Integer => int,
                Gives::Texts => find(Type::List(text))?,
                Gives::Entries => find(Type::List(find(Type::Builtin(
                    crate::types::Builtin::Entry,
                ))?))?,
                Gives::Details => find(Type::Builtin(crate::types::Builtin::Details))?,
                Gives::MaybeText => find(Type::Optional(text))?,
                Gives::Stream | Gives::Process | Gives::Dyn => find(Type::Dyn)?,
                Gives::Finished => find(Type::Builtin(crate::types::Builtin::Finished))?,
                Gives::TextTable => find(Type::Table(text, crate::ast::Keys::Text))?,
                Gives::Nothing => find(Type::Nothing)?,
            };
            if tried {
                find(Type::Outcome(value))
            } else {
                Some(value)
            }
        }
        // `bytes` (spec/system.md §5): a type of its own, interned when
        // the program has a value of it.
        _ => {
            let bytes = find(Type::Bytes)?;
            let num = || find(Type::Number);
            let yes_no = || find(Type::YesNo);
            let int_kind = |k: u32| crate::runtime::bytes::IntKind::of_code(k);
            let fits = match f {
                KFn::BytesOfText => n == 1 && is(0, text),
                KFn::BytesOfList => n == 1 && list(0) == Some(int),
                KFn::BytesHex => return (n == 1 && is(0, bytes)).then_some(text),
                KFn::BytesText => {
                    return (n == 1 && is(0, bytes)).then(|| find(Type::Optional(text)))?;
                }
                KFn::Digest => n == 1 && is(0, bytes),
                KFn::ByteAt => return (n == 2 && is(0, bytes) && is(1, int)).then_some(int),
                KFn::BytesPart => n == 3 && is(0, bytes) && is(1, int) && is(2, int),
                KFn::BytesConcat => n == 2 && is(0, bytes) && is(1, bytes),
                KFn::BytesStartsWith | KFn::BytesEndsWith | KFn::BytesContains => {
                    return (n == 2 && is(0, bytes) && is(1, bytes)).then(yes_no)?;
                }
                KFn::BytesPosition => {
                    return (n == 3 && is(0, bytes) && is(1, bytes) && is(2, int))
                        .then(|| find(Type::Optional(int)))?;
                }
                KFn::IntAt(k) => {
                    let k = int_kind(k)?;
                    if n != 2 || !is(0, bytes) || !is(1, int) {
                        return None;
                    }
                    return if k.float { num() } else { Some(int) };
                }
                KFn::IntBytes(k) => {
                    let k = int_kind(k)?;
                    n == 1
                        && if k.float {
                            Some(args[0]) == num()
                        } else {
                            is(0, int)
                        }
                }
                KFn::Byte => n == 1 && is(0, int),
                KFn::SetIntAt(k) => {
                    let k = int_kind(k)?;
                    n == 3
                        && is(0, bytes)
                        && is(1, int)
                        && if k.float {
                            Some(args[2]) == num()
                        } else {
                            is(2, int)
                        }
                }
                _ => unreachable!("every other kernel function is above"),
            };
            fits.then_some(bytes)
        }
    }
}

/// Whether a value of type `a` can be given where `b` is expected without
/// a check ([`Conv::Widen`]): it fits (`Types::fits`), or it is a record
/// (declared or structural) with every field of the record type `b` (one
/// left out only when optional), each widening to the field's type, and
/// fields `b` does not declare (kept in `extra`, spec/typed.md §3.5); or
/// a list, table or optional value of such.
pub fn widens(types: &Types, a: TypeId, b: TypeId) -> bool {
    types.widens(a, b)
}

/// `T, optional` of `t` as the language makes it: `dyn` and optional
/// types are their own (`Types::join`).
pub fn optional_of(types: &Types, t: TypeId) -> Option<TypeId> {
    match types.get(t) {
        Type::Dyn | Type::Optional(_) | Type::Missing => Some(t),
        _ => types.find(&Type::Optional(t)),
    }
}

/// The registers of `t` placed in its frame again, one after another as
/// lowering places them, each the size `layouts` gives its type: after
/// layouts that make some types smaller (closed records, spec/typed.md
/// §6.35) than those `t` was lowered with.
fn refit_frame(t: &mut Tir, layouts: &Layouts) {
    let mut frame = 0u32;
    for r in &mut t.regs {
        r.at = frame;
        frame += (layouts.get(r.ty).size as u32).div_ceil(8) * 8;
    }
    t.frame = frame;
}

/// How many instructions of each kind, over flows ([`Tir::count`]).
#[derive(Clone, Debug, Default)]
pub struct Counts {
    pub flows: usize,
    /// Instructions and terminators.
    pub total: usize,
    /// On typed values.
    pub typed: usize,
    /// `ToDyn`, `FromDyn` and `Ask`: where typed values meet `Value`s.
    pub boundary: usize,
    /// On `dyn` values (today's operations).
    pub dyn_ops: usize,
    pub by_kind: BTreeMap<String, usize>,
    /// Why each `dyn` operation and conversion was made.
    pub reasons: BTreeMap<&'static str, usize>,
}

impl Counts {
    pub fn add(&mut self, other: &Counts) {
        self.flows += other.flows;
        self.total += other.total;
        self.typed += other.typed;
        self.boundary += other.boundary;
        self.dyn_ops += other.dyn_ops;
        for (k, n) in &other.by_kind {
            *self.by_kind.entry(k.clone()).or_default() += n;
        }
        for (k, n) in &other.reasons {
            *self.reasons.entry(k).or_default() += n;
        }
    }
}

/// The name of an instruction's kind, for counts.
fn kind_of(i: &Inst) -> String {
    match i {
        Inst::Const { .. } => "Const".into(),
        Inst::Copy { .. } => "Copy".into(),
        Inst::Move { .. } => "Move".into(),
        Inst::Convert { how, .. } => format!("Convert {how:?}"),
        Inst::Narrow { .. } => "Narrow".into(),
        Inst::ToDyn { .. } => "ToDyn".into(),
        Inst::FromDyn { .. } => "FromDyn".into(),
        Inst::Int { op, .. } => format!("Int {op:?}"),
        Inst::Num { op, .. } => format!("Num {op:?}"),
        Inst::Neg { .. } => "Neg".into(),
        Inst::ICmp { .. } => "ICmp".into(),
        Inst::NCmp { .. } => "NCmp".into(),
        Inst::Eq { .. } => "Eq".into(),
        Inst::Not { .. } => "Not".into(),
        Inst::IsMissing { .. } => "IsMissing".into(),
        Inst::IsOption { .. } => "IsOption".into(),
        Inst::Len { .. } => "Len".into(),
        Inst::Kernel { f, .. } => {
            let f = format!("{f:?}");
            format!("Kernel {}", f.split('(').next().unwrap_or(""))
        }
        Inst::Record { .. } => "Record".into(),
        Inst::Field { .. } => "Field".into(),
        Inst::Take { .. } => "Take".into(),
        Inst::Lift { .. } => "Lift".into(),
        Inst::OptionField { .. } => "OptionField".into(),
        Inst::With { .. } => "With".into(),
        Inst::List { .. } => "List".into(),
        Inst::Index { .. } => "Index".into(),
        Inst::ItemAt { .. } => "ItemAt".into(),
        Inst::Push { .. } => "Push".into(),
        Inst::Reserve { .. } => "Reserve".into(),
        Inst::TableGet { .. } => "TableGet".into(),
        Inst::TableHas { .. } => "TableHas".into(),
        Inst::TableSet { .. } => "TableSet".into(),
        Inst::TableRemove { .. } => "TableRemove".into(),
        Inst::Call { .. } => "Call".into(),
        Inst::Ask { .. } => "Ask".into(),
        Inst::Together { .. } => "Together".into(),
        Inst::Tick { .. } => "Tick".into(),
        Inst::Deep { .. } => "Deep".into(),
        Inst::Dyn { op, .. } => {
            let op = format!("{op:?}");
            format!("Dyn {}", op.split('(').next().unwrap_or(""))
        }
        Inst::Dup { .. } => "Dup".into(),
        Inst::Drop { .. } => "Drop".into(),
        Inst::DropField { .. } => "DropField".into(),
    }
}

impl Tir {
    pub fn ty(&self, r: Reg) -> TypeId {
        self.regs[r as usize].ty
    }

    /// How many instructions of each kind the flow has, typed or not.
    pub fn count(&self) -> Counts {
        let mut c = Counts {
            flows: 1,
            reasons: self.reasons.clone(),
            ..Counts::default()
        };
        let note = |c: &mut Counts, kind: String, class: u8| {
            c.total += 1;
            match class {
                0 => c.typed += 1,
                1 => c.boundary += 1,
                _ => c.dyn_ops += 1,
            }
            *c.by_kind.entry(kind).or_default() += 1;
        };
        for b in &self.blocks {
            for i in &b.code {
                let class = match i {
                    Inst::Dyn { .. } => 2,
                    Inst::ToDyn { .. } | Inst::FromDyn { .. } | Inst::Ask { .. } => 1,
                    _ => 0,
                };
                note(&mut c, kind_of(i), class);
            }
            let (kind, class) = match b.end {
                Term::Jmp(_) => ("Jmp", 0),
                Term::Br { .. } => ("Br", 0),
                Term::Switch { src, .. } => {
                    if self.dyn_reg(src) {
                        ("Switch (dyn)", 2)
                    } else {
                        ("Switch", 0)
                    }
                }
                Term::Ret { .. } => ("Ret", 0),
                Term::Yield { .. } => ("Yield", 0),
                Term::Stop { .. } => ("Stop", 0),
                Term::Fail { .. } => ("Fail", 0),
                Term::NoMatch { .. } => ("NoMatch", 0),
            };
            note(&mut c, kind.into(), class);
        }
        c
    }

    /// Calls `used` on every register instruction `i` reads (through the
    /// flow's tables too; the register an instruction changes in place,
    /// `add`'s list say, included), then `def` on the one it writes.
    pub(crate) fn defs_uses(
        &self,
        i: &Inst,
        used: &mut impl FnMut(Reg),
        def: &mut impl FnMut(Reg),
    ) {
        let dst = regs::dst_of(i);
        let in_place = matches!(
            i,
            Inst::With { .. }
                | Inst::Dyn {
                    op: DynOp::Push(_) | DynOp::SetEntry(_) | DynOp::Remove(_) | DynOp::Input(_),
                    ..
                }
        );
        let mut copy = *i;
        let mut seen_dst = false;
        regs::inst_regs(&mut copy, &mut |r| {
            // The destination is named first; it is read too when it is
            // changed in place.
            if Some(*r) == dst && !seen_dst && !in_place {
                seen_dst = true;
            } else {
                used(*r);
            }
        });
        match *i {
            Inst::Kernel { args: k, .. } | Inst::List { items: k, .. } => {
                self.lists[k as usize].iter().for_each(|&r| used(r))
            }
            Inst::Dyn { args, .. } => self.lists[args as usize].iter().for_each(|&r| used(r)),
            Inst::Record { rec, .. } => self.records[rec as usize]
                .values
                .iter()
                .flatten()
                .for_each(|&r| used(r)),
            Inst::Call { call, .. } => self.calls[call as usize].args.iter().for_each(|&r| used(r)),
            Inst::Ask { ask, .. } => self.asks[ask as usize]
                .about
                .iter()
                .for_each(|(_, r)| used(*r)),
            _ => {}
        }
        if let Some(d) = dst {
            def(d);
        }
    }

    /// Calls `f` on every register terminator `t` reads.
    pub(crate) fn term_uses(&self, t: &Term, f: &mut impl FnMut(Reg)) {
        regs::term_regs(t, f)
    }

    /// How many copies, drops and moves ownership made ([`OwnCounts`]).
    /// How much work the passes over this flow take, roughly: its
    /// instructions, and its registers for each block (what the analyses
    /// that keep a state per block go through).
    pub(crate) fn size(&self) -> usize {
        let code: usize = self.blocks.iter().map(|b| b.code.len() + 1).sum();
        code + self.blocks.len() * self.regs.len() / 8
    }

    pub fn own_counts(&self) -> OwnCounts {
        own::own_counts(self)
    }

    fn dyn_reg(&self, r: Reg) -> bool {
        self.regs
            .get(r as usize)
            .is_some_and(|i| i.ty == self.dyn_ty)
    }
}

// ----- verification (spec/typed.md §2.5) -----

/// Checks the TIR of a flow, as `Ir::verify` does the IR: every register
/// named is in the frame, every operand has the type its instruction
/// needs, every jump goes to a block. A failure names the first thing out
/// of place.
pub struct Verifier<'v> {
    pub tir: &'v Tir,
    pub types: &'v Types,
    pub layouts: &'v Layouts,
}

impl Verifier<'_> {
    pub fn verify(&self) -> Result<(), String> {
        let t = self.tir;
        for (k, r) in t.regs.iter().enumerate() {
            if r.ty.0 as usize >= self.types.len() {
                return Err(format!(
                    "register {k} has type {:?}, not in the table",
                    r.ty
                ));
            }
            let size = self.layouts.get(r.ty).size as u32;
            if r.at % 8 != 0 || r.at.checked_add(size).is_none_or(|end| end > t.frame) {
                return Err(format!(
                    "register {k} is at {} of a frame of {}",
                    r.at, t.frame
                ));
            }
        }
        for (k, &r) in t.inputs.iter().enumerate() {
            self.reg(r)?;
            if t.regs[r as usize].role != Role::Input {
                return Err(format!("input {k} is register {r}, not an input's"));
            }
        }
        if t.blocks.is_empty() {
            return Err("no block".into());
        }
        for (b, block) in t.blocks.iter().enumerate() {
            for (at, i) in block.code.iter().enumerate() {
                self.inst(i)
                    .map_err(|e| format!("block {b}, instruction {at} ({i:?}): {e}"))?;
            }
            self.term(&block.end)
                .map_err(|e| format!("block {b}, its end ({:?}): {e}", block.end))?;
        }
        for (k, s) in t.togethers.iter().enumerate() {
            for &(r, b) in s.iter() {
                self.reg(r)?;
                self.block(b).map_err(|e| format!("together {k}: {e}"))?;
                if !matches!(t.blocks[b as usize].end, Term::Yield { .. }) {
                    // A branch may end otherwise only by failing.
                    if !matches!(
                        t.blocks[b as usize].end,
                        Term::Fail { .. } | Term::Stop { .. }
                    ) {
                        return Err(format!("together {k}: branch block {b} does not yield"));
                    }
                }
            }
        }
        self.counts_balance()
    }

    /// That on every path each owned value is moved, given or dropped
    /// exactly once (§4.4), once the ownership pass has made moves, copies
    /// and drops explicit ([`Tir::owned`]; `balance`).
    fn counts_balance(&self) -> Result<(), String> {
        balance::check(self.tir, self.layouts)
    }

    fn reg(&self, r: Reg) -> Result<TypeId, String> {
        match self.tir.regs.get(r as usize) {
            Some(info) => Ok(info.ty),
            None => Err(format!("register {r}, of {}", self.tir.regs.len())),
        }
    }

    fn block(&self, b: BlockId) -> Result<(), String> {
        match (b as usize) < self.tir.blocks.len() {
            true => Ok(()),
            false => Err(format!("block {b}, of {}", self.tir.blocks.len())),
        }
    }

    fn get(&self, r: Reg) -> Result<&Type, String> {
        Ok(self.types.get(self.reg(r)?))
    }

    fn show(&self, t: TypeId) -> String {
        // A type not in the table (read from bytes) is named, not looked up.
        match (t.0 as usize) < self.types.len() {
            true => format!("{:?}", self.types.get(t)),
            false => format!("type {} (not in the table)", t.0),
        }
    }

    /// That register `r` has type `want`.
    fn is(&self, r: Reg, want: TypeId) -> Result<(), String> {
        let have = self.reg(r)?;
        match have == want {
            true => Ok(()),
            false => Err(format!(
                "register {r} is {}, not {}",
                self.show(have),
                self.show(want)
            )),
        }
    }

    fn scalar(&self, t: Type) -> Result<TypeId, String> {
        self.types
            .find(&t)
            .ok_or_else(|| format!("{t:?} is not in the table"))
    }

    /// That `table` is a table and `key` a key of it (a text, or an
    /// integer for a table keyed by integers): the type of its items.
    fn table_key(&self, table: Reg, key: Reg) -> Result<TypeId, String> {
        let Type::Table(item, keys) = *self.get(table)? else {
            return self.fail("a key of a value that is not a table");
        };
        let k = match keys {
            Keys::Text => Type::Text,
            Keys::Integer => Type::Integer,
        };
        self.is(key, self.scalar(k)?)?;
        Ok(item)
    }

    fn yes_no(&self, r: Reg) -> Result<(), String> {
        self.is(r, self.scalar(Type::YesNo)?)
    }

    fn is_dyn(&self, r: Reg) -> Result<(), String> {
        self.is(r, self.scalar(Type::Dyn)?)
    }

    fn list(&self, k: u32) -> Result<&[Reg], String> {
        match self.tir.lists.get(k as usize) {
            Some(l) => Ok(l),
            None => Err(format!("list {k}, of {}", self.tir.lists.len())),
        }
    }

    fn text(&self, k: u32) -> Result<(), String> {
        match (k as usize) < self.tir.texts.len() {
            true => Ok(()),
            false => Err(format!("text {k}, of {}", self.tir.texts.len())),
        }
    }

    fn fail<T>(&self, what: &str) -> Result<T, String> {
        Err(what.to_string())
    }

    /// [`Verifier::need`], the message made only when it fails.
    fn need_with(&self, ok: bool, what: impl FnOnce() -> String) -> Result<(), String> {
        match ok {
            true => Ok(()),
            false => Err(what()),
        }
    }

    fn need(&self, ok: bool, what: &str) -> Result<(), String> {
        match ok {
            true => Ok(()),
            false => self.fail(what),
        }
    }

    /// The body of record type `t`.
    fn body(&self, t: TypeId) -> Result<&crate::typed::layout::Body, String> {
        match &self.layouts.get(t).kind {
            Kind::Record { body, .. } => Ok(body),
            _ => Err(format!("{} is not a record", self.show(t))),
        }
    }

    fn inst(&self, i: &Inst) -> Result<(), String> {
        let t = self.tir;
        match *i {
            Inst::Const { dst, k } => {
                let ty = self.get(dst)?;
                let Some(c) = t.consts.get(k as usize) else {
                    return self.fail("a constant out of the table");
                };
                let ok = match (c, ty) {
                    (Konst::Int(_), Type::Integer | Type::Number) => true,
                    (Konst::Num(_), Type::Number) => true,
                    (Konst::Bool(_), Type::YesNo) => true,
                    (Konst::Text(_), Type::Text) => true,
                    // `empty bytes` (spec/system.md §5.2).
                    (Konst::Text(t), Type::Bytes) => t.is_empty(),
                    (Konst::Missing, Type::Missing | Type::Optional(_)) => true,
                    (Konst::Nothing, Type::Nothing) => true,
                    (Konst::Option(o), Type::Choice { options, .. }) => {
                        (*o as usize) < options.len()
                            && self.types.variant(self.reg(dst)?).is_none()
                    }
                    (Konst::EmptyList, Type::List(_)) => true,
                    (Konst::EmptyTable, Type::Table(..)) => true,
                    (Konst::Dyn(_), Type::Dyn) => true,
                    _ => false,
                };
                self.need_with(ok, || format!("constant {c:?} in a register of {ty:?}"))
            }
            Inst::Copy { dst, src } | Inst::Move { dst, src } => self.is(src, self.reg(dst)?),
            Inst::Dup { src } | Inst::Drop { src } => self.reg(src).map(|_| ()),
            Inst::DropField { src, field } => {
                let body = self.body(self.reg(src)?)?;
                self.need(
                    field == EXTRA || (field as usize) < body.fields.len(),
                    "no such field",
                )
            }
            Inst::Convert { dst, src, how, .. } => {
                let (a, b) = (self.reg(src)?, self.reg(dst)?);
                let ok = match how {
                    Conv::IntToNum => {
                        matches!(self.types.get(a), Type::Integer)
                            && matches!(self.types.get(b), Type::Number)
                    }
                    Conv::Some => matches!(self.types.get(b), Type::Optional(x) if *x == a),
                    Conv::Widen => a != b && widens(self.types, a, b),
                };
                self.need_with(ok, || {
                    format!("{how:?} of {} to {}", self.show(a), self.show(b))
                })
            }
            Inst::Narrow { dst, src, why, .. } => {
                if why != 0 {
                    self.text(why)?;
                }
                match self.get(src)? {
                    Type::Optional(x) => self.is(dst, *x),
                    other => Err(format!("narrowing {other:?}")),
                }
            }
            Inst::ToDyn { dst, src } => {
                self.reg(src)?;
                self.is_dyn(dst)
            }
            Inst::FromDyn { dst, src, why } => {
                self.reg(dst)?;
                if let Why::Need(k) | Why::Input(k) = why {
                    self.text(k)?;
                }
                self.is_dyn(src)
            }
            Inst::Int { dst, a, b, .. } => {
                let int = self.scalar(Type::Integer)?;
                self.is(dst, int)?;
                self.is(a, int)?;
                self.is(b, int)
            }
            Inst::Num { dst, a, b, .. } => {
                let num = self.scalar(Type::Number)?;
                self.is(dst, num)?;
                self.is(a, num)?;
                self.is(b, num)
            }
            Inst::Neg { dst, a } => {
                self.need(
                    matches!(self.get(a)?, Type::Integer | Type::Number),
                    "`-` of a value that is not a number",
                )?;
                self.is(dst, self.reg(a)?)
            }
            Inst::ICmp { dst, a, b, .. } => {
                let int = self.scalar(Type::Integer)?;
                self.yes_no(dst)?;
                self.is(a, int)?;
                self.is(b, int)
            }
            Inst::NCmp { dst, a, b, .. } => {
                let num = self.scalar(Type::Number)?;
                self.yes_no(dst)?;
                self.is(a, num)?;
                self.is(b, num)
            }
            Inst::Eq { dst, a, b, .. } => {
                self.yes_no(dst)?;
                self.is(b, self.reg(a)?)
            }
            Inst::Not { dst, a } => {
                self.yes_no(dst)?;
                self.yes_no(a)
            }
            Inst::IsMissing { dst, src } => {
                self.yes_no(dst)?;
                self.need(
                    matches!(self.get(src)?, Type::Optional(_)),
                    "`is missing` of a value that is not optional",
                )
            }
            Inst::IsOption { dst, src, option } => {
                self.yes_no(dst)?;
                match self.types.options(self.reg(src)?) {
                    Some(options) => self.need((option as usize) < options.len(), "no such option"),
                    None => Err(format!("an option of {:?}", self.get(src)?)),
                }
            }
            Inst::Len { dst, src } => {
                self.is(dst, self.scalar(Type::Integer)?)?;
                self.need(
                    matches!(
                        self.get(src)?,
                        Type::List(_) | Type::Table(..) | Type::Text | Type::Bytes
                    ),
                    "the length of a value that is not a list, table, text or bytes",
                )
            }
            Inst::Kernel { f, dst, args } => {
                let args: Vec<TypeId> = self
                    .list(args)?
                    .iter()
                    .map(|&r| self.reg(r))
                    .collect::<Result<_, _>>()?;
                match kernel_result(self.types, self.layouts, f, &args) {
                    Some(want) => self.is(dst, want),
                    None => Err(format!(
                        "{f:?} of {:?}",
                        args.iter().map(|a| self.show(*a)).collect::<Vec<_>>()
                    )),
                }
            }
            Inst::Record { dst, rec } => {
                let Some(info) = t.records.get(rec as usize) else {
                    return self.fail("a record out of the table");
                };
                let ty = self.reg(dst)?;
                let body = match (&self.layouts.get(ty).kind, info.option) {
                    (Kind::Record { body, .. }, None) => body,
                    (Kind::Variant(v), Some(o)) => match v.options.get(o as usize) {
                        Some(o) => &o.body,
                        None => return self.fail("no such option"),
                    },
                    _ => return Err(format!("a record in a register of {}", self.show(ty))),
                };
                self.need(
                    body.fields.len() == info.values.len(),
                    "a value for each field",
                )?;
                for (f, v) in body.fields.iter().zip(info.values.iter()) {
                    match v {
                        Some(v) => self.is(*v, f.ty)?,
                        None => {
                            self.need(f.bit.is_some(), "a field left out that is not optional")?
                        }
                    }
                }
                Ok(())
            }
            Inst::Field { dst, src, field }
            | Inst::Take { dst, src, field }
            | Inst::Lift { dst, src, field } => {
                let body = self.body(self.reg(src)?)?;
                match body.fields.get(field as usize) {
                    Some(f) => self.is(dst, f.ty),
                    None => self.fail("no such field"),
                }
            }
            Inst::OptionField {
                dst,
                src,
                option,
                field,
                check,
            } => {
                let ty = self.reg(src)?;
                let Kind::Variant(v) = &self.layouts.get(ty).kind else {
                    return Err(format!("an option's field of {}", self.show(ty)));
                };
                let Some(o) = v.options.get(option as usize) else {
                    return self.fail("no such option");
                };
                let Some(f) = o.body.fields.get(field as usize) else {
                    return self.fail("no such field");
                };
                if !check {
                    // Shared: at that offset, of that type, in every option.
                    let shared = v.options.iter().all(|p| {
                        p.body
                            .field(f.name.as_str())
                            .is_some_and(|g| g.offset == f.offset && g.ty == f.ty)
                    });
                    self.need(
                        shared,
                        "a field read unchecked that the options do not share",
                    )?;
                }
                self.is(dst, f.ty)
            }
            Inst::With {
                dst,
                src,
                field,
                val,
                ..
            } => {
                let ty = self.reg(src)?;
                self.is(dst, ty)?;
                let body = self.body(ty)?;
                match body.fields.get(field as usize) {
                    Some(f) => self.is(val, f.ty),
                    None => self.fail("no such field"),
                }
            }
            Inst::List { dst, items } => {
                let Type::List(item) = self.get(dst)? else {
                    return self.fail("a list in a register that is not a list");
                };
                let item = *item;
                for &r in self.list(items)? {
                    self.is(r, item)?;
                }
                Ok(())
            }
            Inst::Index { dst, list, at } | Inst::ItemAt { dst, list, at } => {
                self.is(at, self.scalar(Type::Integer)?)?;
                match self.get(list)? {
                    Type::List(item) => self.is(dst, *item),
                    other => Err(format!("an item of {other:?}")),
                }
            }
            Inst::Push { list, val, .. } => match self.get(list)? {
                Type::List(item) => self.is(val, *item),
                other => Err(format!("`add` to {other:?}")),
            },
            Inst::Reserve { list, lo, hi, .. } => {
                let int = self.scalar(Type::Integer)?;
                self.is(lo, int)?;
                self.is(hi, int)?;
                self.need(
                    matches!(self.get(list)?, Type::List(_)),
                    "room in a value that is not a list",
                )
            }
            Inst::TableGet { dst, table, key } => {
                let item = self.table_key(table, key)?;
                match optional_of(self.types, item) {
                    Some(want) => self.is(dst, want),
                    None => self.fail("`T, optional` is not in the table"),
                }
            }
            Inst::TableHas { dst, table, key } => {
                self.yes_no(dst)?;
                self.table_key(table, key).map(|_| ())
            }
            Inst::TableSet {
                table,
                key,
                val,
                name,
                ..
            } => {
                self.text(name)?;
                let item = self.table_key(table, key)?;
                let v = self.reg(val)?;
                let ok = v == item || matches!(self.types.get(v), Type::Optional(x) if *x == item);
                self.need(ok, "a value of another type than the table's")
            }
            Inst::TableRemove { table, key, .. } => self.table_key(table, key).map(|_| ()),
            Inst::Call { dst, call } => {
                let Some(c) = t.calls.get(call as usize) else {
                    return self.fail("a call out of the table");
                };
                self.need(c.args.len() == c.inputs.len(), "a value for each input")?;
                self.need(
                    (c.more as usize) < crate::runtime::MAX_DEPTH,
                    "a call past the depth limit",
                )?;
                for (&r, &want) in c.args.iter().zip(c.inputs.iter()) {
                    self.is(r, want)?;
                }
                self.is(dst, c.gives)
            }
            Inst::Ask { dst, ask } => {
                let Some(a) = t.asks.get(ask as usize) else {
                    return self.fail("a question out of the table");
                };
                for (_, r) in a.about.iter() {
                    self.is_dyn(*r)?;
                }
                self.is_dyn(dst)
            }
            Inst::Together { t: k } => self.need(
                (k as usize) < t.togethers.len(),
                "a `together` out of the table",
            ),
            Inst::Tick { counter, msg } => {
                self.text(msg)?;
                self.is(counter, self.scalar(Type::Integer)?)
            }
            Inst::Deep { more } => self.need(
                (more as usize) < crate::runtime::MAX_DEPTH,
                "a `deep` past the depth limit",
            ),
            Inst::Dyn { op, dst, args } => {
                for &r in self.list(args)? {
                    self.is_dyn(r)?;
                }
                match op {
                    DynOp::Field(k)
                    | DynOp::IsText(k)
                    | DynOp::Builtin(k)
                    | DynOp::With(k)
                    | DynOp::Push(k)
                    | DynOp::SetEntry(k)
                    | DynOp::Remove(k) => self.text(k)?,
                    DynOp::Record(k) => {
                        for &n in self.list(k)? {
                            self.text(n)?;
                        }
                    }
                    _ => {}
                }
                match op {
                    DynOp::Has
                    | DynOp::Cmp(_)
                    | DynOp::In
                    | DynOp::IsText(_)
                    | DynOp::IsMissing => self.yes_no(dst),
                    _ => self.is_dyn(dst),
                }
            }
        }
    }

    fn term(&self, end: &Term) -> Result<(), String> {
        let t = self.tir;
        match *end {
            Term::Jmp(b) => self.block(b),
            Term::Br { cond, t: a, f } => {
                self.yes_no(cond)?;
                self.block(a)?;
                self.block(f)
            }
            Term::Switch { src, table } => {
                let Some(s) = t.switches.get(table as usize) else {
                    return self.fail("a switch out of the table");
                };
                self.block(s.default)?;
                let ty = self.get(src)?;
                let options = self.types.options(self.reg(src)?);
                for (c, b) in s.cases.iter() {
                    self.block(*b)?;
                    let ok = match (c, ty) {
                        (Case::Option(o), Type::Choice { .. } | Type::Outcome(_)) => {
                            options.is_some_and(|options| (*o as usize) < options.len())
                        }
                        (Case::Text(_), Type::Text | Type::Choice { .. } | Type::Dyn) => true,
                        _ => false,
                    };
                    self.need_with(ok, || format!("case {c:?} on {ty:?}"))?;
                }
                Ok(())
            }
            Term::Ret { src } => self.is(src, t.gives),
            Term::Yield { src } => {
                // Its type is checked against its branch's register.
                let ty = self.reg(src)?;
                // Read from a kept program: a branch or register out of
                // range is refused, not a panic.
                let ok = t.togethers.iter().flatten().any(|&(r, b)| {
                    matches!(
                        t.blocks.get(b as usize).map(|b| &b.end),
                        Some(Term::Yield { src: s }) if *s == src
                    ) && t.regs.get(r as usize).is_some_and(|r| r.ty == ty)
                });
                self.need(ok, "a value of another type than its branch's")
            }
            Term::Stop { src } => self.need(
                matches!(self.get(src)?, Type::Text | Type::Dyn),
                "`stop with` a value that is not a text",
            ),
            Term::Fail { msg } => self.text(msg),
            Term::NoMatch { src } => self.reg(src).map(|_| ()),
        }
    }
}

// ----- dumps -----

impl Tir {
    /// The flow's TIR as `PROM_TIR_DUMP` prints it.
    pub fn dump(&self, types: &Types, layouts: &Layouts, p: &Project) -> String {
        let mut out = String::new();
        let show = |t: TypeId| types.show(t, p);
        let _ = writeln!(
            out,
            "tir flow {} ({} registers, {} bytes; gives {}):",
            self.name,
            self.regs.len(),
            self.frame,
            show(self.gives)
        );
        for (k, r) in self.regs.iter().enumerate() {
            let role = match r.role {
                Role::Input => "input",
                Role::Var => "var",
                Role::Present => "present",
                Role::Item => "item",
                Role::Temp => "temp",
            };
            let name = r.name.as_deref().unwrap_or("");
            let size = layouts.get(r.ty).size;
            let own = match (self.owned, r.own) {
                (true, Own::Owned) => " owned",
                (true, Own::Borrowed) => " borrowed",
                _ => "",
            };
            let _ = writeln!(
                out,
                "  r{k:<4} @{:<5} {role:<7} {name:<12} {} ({size}){own}",
                r.at,
                show(r.ty)
            );
        }
        for (b, block) in self.blocks.iter().enumerate() {
            let _ = writeln!(out, "  b{b}:");
            for (at, i) in block.code.iter().enumerate() {
                let inst = self.show_inst(i, types, layouts, p);
                match block.unwind.get(at) {
                    Some(&u) if u != 0 => {
                        let parts = self.show_parts(&self.unwinds[u as usize], layouts);
                        let _ = writeln!(out, "    {inst:<40} ; unwind {parts}");
                    }
                    _ => {
                        let _ = writeln!(out, "    {inst}");
                    }
                }
            }
            let _ = writeln!(out, "    {}", self.show_term(&block.end, types));
        }
        out
    }

    /// Parts of registers, as the dump shows them (`r3`, `r4.name@0`).
    pub fn show_parts(&self, parts: &[Part], layouts: &Layouts) -> String {
        parts
            .iter()
            .map(|p| match p.field {
                WHOLE => format!("r{}", p.reg),
                EXTRA => format!("r{}.extra", p.reg),
                f => format!("r{}.{}", p.reg, self.field_name(layouts, p.reg, None, f)),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn regs_of(&self, k: u32) -> String {
        self.lists[k as usize]
            .iter()
            .map(|r| format!("r{r}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn quoted(&self, k: u32) -> String {
        format!("{:?}", self.texts[k as usize].as_str())
    }

    fn field_name(&self, layouts: &Layouts, src: Reg, option: Option<u32>, field: u32) -> String {
        let body = match (&layouts.get(self.ty(src)).kind, option) {
            (Kind::Record { body, .. }, _) => body,
            (Kind::Variant(v), Some(o)) => &v.options[o as usize].body,
            _ => return format!("#{field}"),
        };
        let f = &body.fields[field as usize];
        format!("{}@{}", f.name.as_str(), f.offset)
    }

    fn option_name(&self, types: &Types, r: Reg, o: u32) -> String {
        match types.options(self.ty(r)) {
            Some(options) => options
                .get(o as usize)
                .cloned()
                .unwrap_or_else(|| format!("#{o}")),
            None => format!("#{o}"),
        }
    }

    fn show_inst(&self, i: &Inst, types: &Types, layouts: &Layouts, _p: &Project) -> String {
        let why = |w: Why| match w {
            Why::Value => "value".to_string(),
            Why::Answer => "answer".into(),
            Why::Condition => "condition".into(),
            Why::Need(k) => format!("need {}", self.quoted(k)),
            Why::Input(k) => format!("input {}", self.quoted(k)),
            Why::Result => "result".into(),
        };
        match *i {
            Inst::Const { dst, k } => {
                let c = match &self.consts[k as usize] {
                    Konst::Int(n) => n.to_string(),
                    Konst::Num(f) => format!("{f:?}"),
                    Konst::Bool(b) => if *b { "yes" } else { "no" }.into(),
                    Konst::Text(t) => format!("{:?}", t.as_str()),
                    Konst::Missing => "missing".into(),
                    Konst::Nothing => "nothing".into(),
                    Konst::Option(o) => format!("option {}", self.option_name(types, dst, *o)),
                    Konst::EmptyList => "[]".into(),
                    Konst::EmptyTable => "table".into(),
                    Konst::Dyn(v) => format!("dyn {v:?}"),
                };
                format!("r{dst} = const {c}")
            }
            Inst::Copy { dst, src } => format!("r{dst} = copy r{src}"),
            Inst::Move { dst, src } => format!("r{dst} = move r{src}"),
            Inst::Convert { dst, src, how, mv } => {
                let how = match how {
                    Conv::IntToNum => "int_to_num",
                    Conv::Some => "some",
                    Conv::Widen => "widen",
                };
                format!("r{dst} = {how}{} r{src}", if mv { " move" } else { "" })
            }
            Inst::Narrow { dst, src, why, mv } => {
                let mv = if mv { " move" } else { "" };
                match why {
                    0 => format!("r{dst} = narrow{mv} r{src}"),
                    k => format!("r{dst} = narrow{mv} r{src} else {}", self.quoted(k)),
                }
            }
            Inst::ToDyn { dst, src } => format!("r{dst} = to_dyn r{src}"),
            Inst::FromDyn { dst, src, why: w } => {
                format!("r{dst} = from_dyn r{src} ({})", why(w))
            }
            Inst::Int { op, dst, a, b } => {
                format!("r{dst} = i{} r{a}, r{b}", format!("{op:?}").to_lowercase())
            }
            Inst::Num { op, dst, a, b } => {
                format!("r{dst} = n{} r{a}, r{b}", format!("{op:?}").to_lowercase())
            }
            Inst::Neg { dst, a } => format!("r{dst} = neg r{a}"),
            Inst::ICmp {
                op,
                exact,
                dst,
                a,
                b,
            } => {
                format!(
                    "r{dst} = icmp{} {} r{a}, r{b}",
                    if exact { " exact" } else { "" },
                    format!("{op:?}").to_lowercase()
                )
            }
            Inst::NCmp { op, dst, a, b } => {
                format!(
                    "r{dst} = ncmp {} r{a}, r{b}",
                    format!("{op:?}").to_lowercase()
                )
            }
            Inst::Eq { dst, a, b, ne } => {
                format!("r{dst} = {} r{a}, r{b}", if ne { "ne" } else { "eq" })
            }
            Inst::Not { dst, a } => format!("r{dst} = not r{a}"),
            Inst::IsMissing { dst, src } => format!("r{dst} = is_missing r{src}"),
            Inst::IsOption { dst, src, option } => format!(
                "r{dst} = is_option r{src}, {}",
                self.option_name(types, src, option)
            ),
            Inst::Len { dst, src } => format!("r{dst} = len r{src}"),
            Inst::Kernel { f, dst, args } => {
                let f = match f {
                    KFn::Sum(k) | KFn::SortBy(k) => {
                        let list = self.lists[args as usize][0];
                        let item = match types.get(self.ty(list)) {
                            Type::List(i) => *i,
                            _ => self.ty(list),
                        };
                        let name = match &layouts.get(item).kind {
                            Kind::Record { body, .. } => body.fields[k as usize].name.to_string(),
                            _ => format!("#{k}"),
                        };
                        let what = if matches!(f, KFn::Sum(_)) {
                            "sum"
                        } else {
                            "sort_by"
                        };
                        format!("{what}.{name}")
                    }
                    f => {
                        let s = format!("{f:?}");
                        let mut out = String::new();
                        for (n, c) in s.chars().enumerate() {
                            if c.is_uppercase() && n > 0 {
                                out.push('_');
                            }
                            out.push(c.to_ascii_lowercase());
                        }
                        out
                    }
                };
                format!("r{dst} = kernel {f}({})", self.regs_of(args))
            }
            Inst::Record { dst, rec } => {
                let info = &self.records[rec as usize];
                let body = match (&layouts.get(self.ty(dst)).kind, info.option) {
                    (Kind::Record { body, .. }, _) => Some(body),
                    (Kind::Variant(v), Some(o)) => Some(&v.options[o as usize].body),
                    _ => None,
                };
                let fields: Vec<String> = info
                    .values
                    .iter()
                    .enumerate()
                    .map(|(k, v)| {
                        let name = body.map_or(format!("#{k}"), |b| b.fields[k].name.to_string());
                        match v {
                            Some(r) => format!("{name}: r{r}"),
                            None => format!("{name}: -"),
                        }
                    })
                    .collect();
                let option = match info.option {
                    Some(o) => format!(" {}", self.option_name(types, dst, o)),
                    None => String::new(),
                };
                format!("r{dst} = record{option} {{ {} }}", fields.join(", "))
            }
            Inst::Field { dst, src, field } => format!(
                "r{dst} = field r{src}.{}",
                self.field_name(layouts, src, None, field)
            ),
            Inst::Take { dst, src, field } => format!(
                "r{dst} = take r{src}.{}",
                self.field_name(layouts, src, None, field)
            ),
            Inst::Lift { dst, src, field } => format!(
                "r{dst} = lift r{src}.{}",
                self.field_name(layouts, src, None, field)
            ),
            Inst::OptionField {
                dst,
                src,
                option,
                field,
                check,
            } => format!(
                "r{dst} = {} r{src}.{}.{}",
                if check {
                    "option_field"
                } else {
                    "shared_field"
                },
                self.option_name(types, src, option),
                self.field_name(layouts, src, Some(option), field)
            ),
            Inst::With {
                dst,
                src,
                field,
                val,
                once,
            } => format!(
                "r{dst} = r{src} with{} {}: r{val}",
                if once { " once" } else { "" },
                self.field_name(layouts, src, None, field)
            ),
            Inst::List { dst, items } => format!("r{dst} = list [{}]", self.regs_of(items)),
            Inst::Index { dst, list, at } => format!("r{dst} = index r{list}[r{at}]"),
            Inst::ItemAt { dst, list, at } => format!("r{dst} = item_at r{list}, r{at}"),
            Inst::Push { list, val, once } => {
                format!("push{} r{list}, r{val}", if once { " once" } else { "" })
            }
            Inst::Reserve {
                list,
                lo,
                hi,
                times,
            } => format!("reserve r{list}, r{lo}, r{hi} x{times}"),
            Inst::TableGet { dst, table, key } => format!("r{dst} = table_get r{table}[r{key}]"),
            Inst::TableHas { dst, table, key } => format!("r{dst} = table_has r{table}, r{key}"),
            Inst::TableSet {
                table,
                key,
                val,
                once,
                ..
            } => format!(
                "table_set{} r{table}[r{key}], r{val}",
                if once { " once" } else { "" }
            ),
            Inst::TableRemove { table, key, once } => format!(
                "table_remove{} r{table}, r{key}",
                if once { " once" } else { "" }
            ),
            Inst::Call { dst, call } => {
                let c = &self.calls[call as usize];
                let args: Vec<String> = c.args.iter().map(|r| format!("r{r}")).collect();
                match c.more {
                    0 => format!("r{dst} = call {}({})", c.flow, args.join(", ")),
                    m => format!("r{dst} = call {}({}) +{m}", c.flow, args.join(", ")),
                }
            }
            Inst::Ask { dst, ask } => {
                let a = &self.asks[ask as usize];
                let about: Vec<String> =
                    a.about.iter().map(|(n, r)| format!("{n}: r{r}")).collect();
                format!("r{dst} = ask {} about {{ {} }}", a.name, about.join(", "))
            }
            Inst::Together { t } => {
                let b: Vec<String> = self.togethers[t as usize]
                    .iter()
                    .map(|(r, b)| format!("r{r} <- b{b}"))
                    .collect();
                format!("together {}", b.join(", "))
            }
            Inst::Tick { counter, .. } => format!("tick r{counter}"),
            Inst::Deep { more: 0 } => "deep".into(),
            Inst::Deep { more } => format!("deep +{more}"),
            Inst::Dyn { op, dst, args } => {
                let op = match op {
                    DynOp::Field(k) => format!("field .{}", self.texts[k as usize].as_str()),
                    DynOp::IsText(k) => format!("is_text {}", self.quoted(k)),
                    DynOp::Builtin(k) => format!("builtin {}", self.texts[k as usize].as_str()),
                    DynOp::With(k) => format!("with {}", self.texts[k as usize].as_str()),
                    DynOp::Push(k) => format!("push {}", self.texts[k as usize].as_str()),
                    DynOp::SetEntry(k) => format!("set_entry {}", self.texts[k as usize].as_str()),
                    DynOp::Remove(k) => format!("remove {}", self.texts[k as usize].as_str()),
                    DynOp::Input(k) => format!("input {k}"),
                    DynOp::Record(k) => {
                        let names: Vec<&str> = self.lists[k as usize]
                            .iter()
                            .map(|&n| self.texts[n as usize].as_str())
                            .collect();
                        format!("record {{{}}}", names.join(", "))
                    }
                    DynOp::Arith(b) => format!("arith {b:?}").to_lowercase(),
                    DynOp::Cmp(b) => format!("cmp {b:?}").to_lowercase(),
                    other => format!("{other:?}").to_lowercase(),
                };
                format!("r{dst} = dyn {op}({})", self.regs_of(args))
            }
            Inst::Dup { src } => format!("dup r{src}"),
            Inst::Drop { src } => format!("drop r{src}"),
            Inst::DropField { src, field } => match field {
                EXTRA => format!("drop r{src}.extra"),
                f => format!("drop r{src}.{}", self.field_name(layouts, src, None, f)),
            },
        }
    }

    fn show_term(&self, t: &Term, types: &Types) -> String {
        match *t {
            Term::Jmp(b) => format!("jmp b{b}"),
            Term::Br { cond, t, f } => format!("br r{cond}, b{t}, b{f}"),
            Term::Switch { src, table } => {
                let s = &self.switches[table as usize];
                let cases: Vec<String> = s
                    .cases
                    .iter()
                    .map(|(c, b)| match c {
                        Case::Option(o) => format!("{}: b{b}", self.option_name(types, src, *o)),
                        Case::Text(t) => format!("{:?}: b{b}", t.as_str()),
                    })
                    .collect();
                format!(
                    "switch r{src} {{ {} }} else b{}",
                    cases.join(", "),
                    s.default
                )
            }
            Term::Ret { src } => format!("ret r{src}"),
            Term::Yield { src } => format!("yield r{src}"),
            Term::Stop { src } => format!("stop r{src}"),
            Term::Fail { msg } => format!("fail {}", self.quoted(msg)),
            Term::NoMatch { src } => format!("no_match r{src}"),
        }
    }
}

// ----- making TIR -----

/// The layouts, lent to the threads that lower flows: they are only read
/// (the blocks of options without fields they hold are never changed).
pub(crate) struct SharedLayouts<'l>(pub(crate) &'l Layouts);

// SAFETY: see above.
unsafe impl Sync for SharedLayouts<'_> {}

impl<'l> SharedLayouts<'l> {
    pub(crate) fn get(&self) -> &'l Layouts {
        self.0
    }
}

/// [`par_each`], each thread taking the item of largest `cost` left when
/// it is done with one, so that the longest items are not left to the end
/// (where the other threads would wait for them).
pub(crate) fn par_each_costed<T: Send>(
    items: &mut [T],
    cost: &[usize],
    f: impl Fn(usize, &mut T) + Sync,
) {
    let threads = if cfg!(target_arch = "wasm32") {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8)
    };
    if threads <= 1 || items.len() < 16 {
        for (k, t) in items.iter_mut().enumerate() {
            f(k, t);
        }
        return;
    }
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&k| std::cmp::Reverse(cost.get(k).copied().unwrap_or(0)));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let cells: Vec<std::sync::Mutex<&mut T>> =
        items.iter_mut().map(std::sync::Mutex::new).collect();
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let c = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(&k) = order.get(c) else { break };
                    let mut item = cells[k].lock().unwrap_or_else(|e| e.into_inner());
                    f(k, &mut item);
                }
            });
        }
    });
}

/// Which record types of `types` the program of `tirs` closes, each flow
/// running as `modes` says ([`Runtime::closed_records`]).
pub(crate) fn closed_by(types: &Types, tirs: &[Tir], modes: &[super::tvm::Mode]) -> Vec<bool> {
    let dynamic: Vec<bool> = modes
        .iter()
        .map(|m| matches!(m, super::tvm::Mode::Dynamic(_)))
        .collect();
    closed::closed_records(types, tirs, &dynamic)
}

/// Calls `f` on each item of `items` (with its number), on as many threads
/// as the machine has cores (at most 8; one in WebAssembly), each on a run
/// of the items in turn.
pub(crate) fn par_each<T: Send>(items: &mut [T], f: impl Fn(usize, &mut T) + Sync) {
    let threads = if cfg!(target_arch = "wasm32") {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8)
    };
    if threads <= 1 || items.len() < 16 {
        for (k, t) in items.iter_mut().enumerate() {
            f(k, t);
        }
        return;
    }
    // Small runs handed out in turn, so that a few long flows do not keep
    // one thread busy while the others wait.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let chunk = 4;
    let cells: Vec<std::sync::Mutex<&mut [T]>> =
        items.chunks_mut(chunk).map(std::sync::Mutex::new).collect();
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let c = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(cell) = cells.get(c) else { break };
                    let mut run = cell.lock().unwrap_or_else(|e| e.into_inner());
                    for (k, t) in run.iter_mut().enumerate() {
                        f(c * chunk + k, t);
                    }
                }
            });
        }
    });
}

impl<'p> Runtime<'p, '_> {
    /// The TIR of flow `decl` of module `m`, verified (a failure panics,
    /// naming the flow). `layouts` are those of the project's types
    /// (`Runtime::checked_types`).
    pub(crate) fn tir(&self, m: usize, decl: usize, layouts: &Layouts) -> Tir {
        self.tir_lowered(m, decl, layouts, false)
    }

    /// [`Runtime::tir`], with every value `dyn` when `dynamic`
    /// (`lower::lower`).
    fn tir_lowered(&self, m: usize, decl: usize, layouts: &Layouts, dynamic: bool) -> Tir {
        let TreeDecl::Flow(flow) = &self.p.modules[m].ast.decls[decl] else {
            panic!("declaration {decl} of module {m} is not a flow");
        };
        let tir = match self.prom_lowered(m, decl, flow, layouts, dynamic) {
            Some(t) => t,
            #[cfg(not(target_arch = "wasm32"))]
            None => lower::lower(self, m, decl, flow, layouts, dynamic),
            #[cfg(target_arch = "wasm32")]
            None => panic!(
                "lower.prom did not lower flow `{}`, and the playground has no other lowering",
                flow.name.name
            ),
        };
        self.verified(tir, layouts)
    }

    /// `tir`, verified (a failure panics, naming the flow).
    fn verified(&self, tir: Tir, layouts: &Layouts) -> Tir {
        let v = Verifier {
            tir: &tir,
            types: self.checked_types(),
            layouts,
        };
        if let Err(e) = v.verify() {
            panic!(
                "the TIR of flow `{}` is not sound: {e}\n{}",
                tir.name,
                tir.dump(self.checked_types(), layouts, self.p)
            );
        }
        tir
    }

    /// The TIR `selfhost/lower.prom` made of flow `flow` (declaration
    /// `decl` of module `m`), with `PROM_LOWER` set to `prom` or
    /// `compare` (spec/typed.md §6.87): read, each register placed in the
    /// frame and the shape of each input made, as lowering in Rust does.
    /// With `compare`, the flow is lowered in Rust too and both TIRs are
    /// compared byte for byte; a difference stops the process. `None`
    /// when lower.prom left the flow to the Rust lowering, or was not run.
    fn prom_lowered(
        &self,
        m: usize,
        decl: usize,
        flow: &'p crate::ast::FlowDecl,
        layouts: &Layouts,
        dynamic: bool,
    ) -> Option<Tir> {
        use crate::prom_types::{LowerMode, lower_mode};
        if dynamic || lower_mode() == LowerMode::Rust {
            return None;
        }
        let types = self.checked_types();
        let Ok(bytes) = types.prom_tir(flow)? else {
            return None;
        };
        let tir = self.read_prom_tir(m, decl, &flow.name.name, bytes, layouts);
        // Not a project whose types are carried (prom's own programs): the
        // Rust lowering would take lower.prom's types, which do not mark
        // what is a channel, a task or a listener as the replay of the
        // checker's log does (`Types::handle`). They are compared as a
        // project of their own (spec/typed.md §6.96).
        #[cfg(not(target_arch = "wasm32"))]
        if lower_mode() == LowerMode::Compare && !self.p.shapes.carries_types() {
            let want = lower::lower(self, m, decl, flow, layouts, false);
            self.same_tir(&want, &tir, layouts, "");
            return Some(want);
        }
        Some(tir)
    }

    /// The TIR `selfhost/lower.prom` made of flow `name` (declaration
    /// `decl` of module `m`), read from `bytes`: each register placed in
    /// the frame, what each question is told and the shape of each input
    /// made, as lowering in Rust does. Bytes that cannot be read stop the
    /// process ([`crate::prom_types::lower_failed`]).
    fn read_prom_tir(
        &self,
        m: usize,
        decl: usize,
        name: &str,
        bytes: &[u8],
        layouts: &Layouts,
    ) -> Tir {
        let types = self.checked_types();
        let Some((mut tir, _)) = keep::read_any_tir(types.len(), m, decl, bytes) else {
            crate::prom_types::lower_failed(&format!(
                "lower.prom gave TIR of flow `{name}` that cannot be read"
            ))
        };
        refit_frame(&mut tir, layouts);
        // What a question is told, made from the project as lowering in
        // Rust makes it, as for a kept program (spec/tir-codec.md §9).
        keep::asks_of_project(self, &mut tir);
        let mut inputs = std::mem::take(&mut tir.bridge.inputs).into_vec();
        for (_, ty, shape) in inputs.iter_mut() {
            *shape = crate::typed::schema_of(self, self.p, types, *ty);
        }
        tir.bridge.inputs = inputs.into();
        tir
    }

    /// Stops the process ([`crate::prom_types::lower_failed`]) when `got`
    /// (lowered by `selfhost/lower.prom`) is not `want` (lowered in Rust),
    /// byte for byte, with `how` they were lowered.
    #[cfg(not(target_arch = "wasm32"))]
    fn same_tir(&self, want: &Tir, got: &Tir, layouts: &Layouts, how: &str) {
        let (a, b) = (keep::encode_any_tir(want), keep::encode_any_tir(got));
        if a == b && (want.module, want.decl) == (got.module, got.decl) {
            return;
        }
        let at = match (&a, &b) {
            (Some(a), Some(b)) => a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count(),
            _ => 0,
        };
        let types = self.checked_types();
        crate::prom_types::lower_failed(&format!(
            "the TIR of flow `{}` (module {}, declaration {}){how} differs between Rust (want) and lower.prom (got, `{}`), from byte {at}:\n--- want\n{}\n--- got\n{}",
            want.name,
            want.module,
            want.decl,
            got.name,
            want.dump(types, layouts, self.p),
            got.dump(types, layouts, self.p)
        ));
    }

    /// `PROM_TYPED_STATS`: how many of `flows` lower.prom lowered, and why
    /// it left each other one to the Rust lowering (spec/typed.md §6.87).
    #[cfg(not(target_arch = "wasm32"))]
    fn prom_lowered_stats(&self, flows: &[(usize, usize)], us: u128) {
        if std::env::var_os("PROM_TYPED_STATS").is_none() {
            return;
        }
        let types = self.checked_types();
        let (mut by_prom, mut not_asked) = (0, 0);
        let mut left: BTreeMap<&str, usize> = BTreeMap::new();
        for &(m, d) in flows {
            let TreeDecl::Flow(f) = &self.p.modules[m].ast.decls[d] else {
                continue;
            };
            match types.prom_tir(f) {
                Some(Ok(_)) => by_prom += 1,
                Some(Err(why)) => *left.entry(why).or_default() += 1,
                None => not_asked += 1,
            }
        }
        let mut line = format!("typed: {} flows lowered in {us} us", flows.len());
        if not_asked < flows.len() {
            let _ = write!(line, ": {by_prom} by lower.prom");
            for (why, n) in &left {
                let _ = write!(line, ", {n} in Rust for {why}");
            }
        }
        eprintln!("{line}");
    }

    /// The TIR of every flow of the project, in the order they are
    /// declared, with ownership explicit (spec/typed.md §4): whether each
    /// flow takes or borrows its inputs is worked out over all of them.
    /// Each is verified, its count balance too (a failure panics, naming
    /// the flow).
    pub(crate) fn tir_owned_all(&self, layouts: &Layouts) -> (Vec<Tir>, Signatures) {
        let mut tirs = self.tir_lowered_all(layouts);
        let sigs = self.tir_own_all(&mut tirs, layouts);
        (tirs, sigs)
    }

    /// [`Runtime::tir_owned_all`] with the record types the program never
    /// gives fields they do not declare closed (spec/typed.md §6.35): the
    /// flows lowered with every record type open (which types are closed
    /// is known from them), then their frames laid out again with the
    /// layouts of the closed types, then ownership made explicit. Gives
    /// those layouts too, and which flows' types may not hold (W0280).
    pub(crate) fn tir_closed_all(&self) -> (Layouts, Vec<Tir>, Signatures, Vec<bool>) {
        let types = self.checked_types();
        let open = Layouts::new(types);
        let mut tirs = self.tir_lowered_all(&open);
        let unsound: Vec<bool> = tirs.iter().map(|t| self.is_unsound(t)).collect();
        let closed = self.closed_records(types, &tirs, &unsound);
        let layouts = match closed.iter().any(|&c| c) {
            true => {
                let l = Layouts::with_closed(types, &closed);
                for t in &mut tirs {
                    refit_frame(t, &l);
                }
                l
            }
            false => open,
        };
        let sigs = self.tir_own_all(&mut tirs, &layouts);
        (layouts, tirs, sigs, unsound)
    }

    /// Whether the checker found that the types of the flow of `t` may
    /// not hold (W0280): the checker's types, found by the flow's tree.
    fn is_unsound(&self, t: &Tir) -> bool {
        match &self.p.modules[t.module].ast.decls[t.decl] {
            TreeDecl::Flow(f) => self.checked_types().is_unsound(f),
            _ => unreachable!("the TIR of a flow"),
        }
    }

    /// What `PROM_TYPES_DUMP` prints for the flow that is declaration
    /// `decl` of module `m`: the type of each input and variable, and how
    /// many reads may find a variable without a value. The checker's
    /// types, found by the flow's tree: lowering's, as they are.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn types_dump(&self, m: usize, decl: usize) -> String {
        let TreeDecl::Flow(flow) = &self.p.modules[m].ast.decls[decl] else {
            unreachable!("the TIR of a flow")
        };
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

    /// Which record types the program of `tirs` closes (`closed`), the
    /// flows with every value `dyn` as `unsound` and the flows make them.
    pub(crate) fn closed_records(
        &self,
        types: &Types,
        tirs: &[Tir],
        unsound: &[bool],
    ) -> Vec<bool> {
        let modes = super::tvm::modes(self.p, tirs, unsound);
        closed_by(types, tirs, &modes)
    }

    /// Every flow of the project lowered to TIR (of the modules it lowers,
    /// [`Project::lowers`]), small flows put in place
    /// where they run and integer comparisons made exact where they can be;
    /// ownership not yet explicit.
    fn tir_lowered_all(&self, layouts: &Layouts) -> Vec<Tir> {
        let mut tirs = self.tir_each(layouts);
        // Small flows run in place (spec/typed.md §4.8), where the typed
        // engines would run them: not a flow whose types may not hold
        // (W0280, a value never of its type) or with two inputs of a name.
        let fit: Vec<bool> = tirs
            .iter()
            .map(|t| match &self.p.modules[t.module].decls().decls[t.decl] {
                Decl::Flow(f) => {
                    let mut names: Vec<&str> = f.inputs.iter().map(|i| i.name.as_str()).collect();
                    names.sort_unstable();
                    !self.is_unsound(t) && names.windows(2).all(|w| w[0] != w[1])
                }
                _ => false,
            })
            .collect();
        if self.p.in_place {
            inline::inline_all(&mut tirs, &fit, layouts);
        }
        for t in &mut tirs {
            exact::exact(t);
        }
        tirs
    }

    /// The flows `roots` (by module and declaration), and every flow they
    /// run, in turn, lowered with every value `dyn`, ownership explicit and
    /// verified: the program a flow whose types may not hold runs on
    /// (spec/typed.md §6.74). No flow is put in place where it runs: each
    /// call checks the values given as the flow it runs starts
    /// (`DynOp::Input`).
    ///
    /// Why not, for a project that carries its lowered program, when what
    /// it carries is not such flows ([`Runtime::tir_dynamic_each`]); for
    /// one lowered here, a flow that is not sound is a bug, and panics.
    pub(crate) fn tir_dynamic_from(
        &self,
        layouts: &Layouts,
        roots: &[(usize, usize)],
    ) -> Result<(Vec<Tir>, Signatures), String> {
        let mut tirs = self.tir_dynamic_each(layouts, roots)?;
        for t in &mut tirs {
            own::drop_unread_consts(t);
            exact::exact(t);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.carried_dynamic().is_some() {
            let sigs = own::own_all(&mut tirs, layouts);
            Runtime::verify_owned(&tirs, &sigs, self.checked_types(), layouts, None)
                .map_err(|_| "its flows lowered with every value `dyn` are not sound")?;
            return Ok((tirs, sigs));
        }
        let sigs = self.tir_own_all(&mut tirs, layouts);
        Ok((tirs, sigs))
    }

    /// The flows `roots` and every flow they run, in turn, each lowered on
    /// its own with every value `dyn` (on threads, as `tir_each` does),
    /// ownership not explicit: the part of [`Runtime::tir_dynamic_from`]
    /// that reads the tree. A project that carries its lowered program
    /// (an executable made by `prom build`, spec/typed.md §6.79) has each
    /// flow so lowered when it was built: they are taken from there, in
    /// the same order, each verified as lowering verifies the flows it
    /// makes: why not, when they are not there or not sound.
    pub(crate) fn tir_dynamic_each(
        &self,
        layouts: &Layouts,
        roots: &[(usize, usize)],
    ) -> Result<Vec<Tir>, String> {
        #[cfg(not(target_arch = "wasm32"))]
        let carried = self.carried_dynamic().transpose()?;
        #[cfg(target_arch = "wasm32")]
        let carried: Option<&std::collections::HashMap<(usize, usize), Tir>> = None;
        // Lowered by `selfhost/lower.prom` (spec/typed.md §6.93); with
        // `PROM_LOWER=compare`, in Rust too, and compared. Not a project
        // whose types it carries (prom's own programs): no check gave them
        // here, and checking prom's own programs again would run the very
        // flows being lowered.
        if carried.is_none()
            && crate::prom_types::lower_mode() != crate::prom_types::LowerMode::Rust
            && self.checked_by_prom()
        {
            return Ok(self.prom_dynamic(layouts, roots));
        }
        self.rust_dynamic_each(layouts, roots, carried)
    }

    /// Whether the prom checker gives the project's types, for lower.prom
    /// to lower its flows with every value `dyn` with: not for a project
    /// whose types are carried (prom's own programs, an executable's), for
    /// which no check ran in the process, and checking prom's own programs
    /// again would run the very flows being lowered.
    fn checked_by_prom(&self) -> bool {
        !self.p.shapes.carries_types()
    }

    /// The flows `roots` and every flow they run, lowered with every value
    /// `dyn` by `selfhost/lower.prom`, in the order
    /// [`Runtime::tir_dynamic_each`] takes them, each verified. A flow it
    /// cannot lower, or with `PROM_LOWER=compare` one lowered otherwise in
    /// Rust, stops the process ([`crate::prom_types::lower_failed`]).
    fn prom_dynamic(&self, layouts: &Layouts, roots: &[(usize, usize)]) -> Vec<Tir> {
        use crate::prom_types::lower_failed;
        #[cfg(not(target_arch = "wasm32"))]
        let started = std::time::Instant::now();
        // Every flow of the project, lowered by lower.prom the first time
        // one runs with every value `dyn` (it reads the project's files and
        // works its types out again, so once), then read here for each.
        let all = self.p.shapes.dyn_tirs.get_or_init(|| {
            // The types first, as the Rust lowering takes them: when the
            // project's typed program came from its cache, they are worked
            // out now, and what the prom checker gave of them is kept for
            // lower.prom (`Shapes::keep_typing`).
            let _ = self.checked_types();
            let flows = crate::prom_types::dynamic_tirs(self.p, &[])?;
            Ok(flows.into_iter().map(|(m, d, t)| ((m, d), t)).collect())
        });
        let all = all.as_ref().unwrap_or_else(|e| lower_failed(e));
        // The roots, then the flows each runs not met before, in order, and
        // so on: the order of the Rust lowering (`rust_dynamic_each`).
        let mut seen: std::collections::HashSet<(usize, usize)> = roots.iter().copied().collect();
        let mut next = roots.to_vec();
        let mut tirs = Vec::new();
        while !next.is_empty() {
            let mut later = Vec::new();
            for &(m, d) in &next {
                let name = match self.p.modules.get(m).and_then(|md| md.decls().decls.get(d)) {
                    Some(Decl::Flow(f)) => f.name.clone(),
                    _ => lower_failed(&format!(
                        "declaration {d} of module {m}, run with every value `dyn`, is not a flow"
                    )),
                };
                let bytes = match all.get(&(m, d)) {
                    Some(Ok(bytes)) => bytes,
                    Some(Err(why)) => lower_failed(&format!(
                        "lower.prom did not lower flow `{name}` with every value `dyn`: {why}"
                    )),
                    None => lower_failed(&format!(
                        "lower.prom did not lower flow `{name}` with every value `dyn`"
                    )),
                };
                let tir = self.verified(self.read_prom_tir(m, d, &name, bytes, layouts), layouts);
                for c in &tir.calls {
                    if seen.insert((c.module, c.decl)) {
                        later.push((c.module, c.decl));
                    }
                }
                tirs.push(tir);
            }
            next = later;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if std::env::var_os("PROM_TYPED_STATS").is_some() {
            eprintln!(
                "typed: {} flow(s) lowered with every value `dyn` by lower.prom in {} us",
                tirs.len(),
                started.elapsed().as_micros()
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        if crate::prom_types::lower_mode() == crate::prom_types::LowerMode::Compare {
            let want = self
                .rust_dynamic_each(layouts, roots, None)
                .unwrap_or_else(|e| lower_failed(&e));
            if want.len() != tirs.len() {
                lower_failed(&format!(
                    "lower.prom lowered {} flows with every value `dyn`, Rust {}",
                    tirs.len(),
                    want.len()
                ));
            }
            for (w, g) in want.iter().zip(&tirs) {
                self.same_tir(w, g, layouts, " lowered with every value `dyn`");
            }
            return want;
        }
        tirs
    }

    /// [`Runtime::tir_dynamic_each`] in Rust, or from what the project
    /// carries.
    fn rust_dynamic_each(
        &self,
        layouts: &Layouts,
        roots: &[(usize, usize)],
        carried: Option<&std::collections::HashMap<(usize, usize), Tir>>,
    ) -> Result<Vec<Tir>, String> {
        let mut seen: std::collections::HashSet<(usize, usize)> = roots.iter().copied().collect();
        let mut next = roots.to_vec();
        let mut tirs = vec![];
        let (p, ai) = (self.p, self.ai);
        let shared = SharedLayouts(layouts);
        // The flows found in turn, each lowered on its own (on threads, as
        // `tir_each` does), then the flows they run.
        while !next.is_empty() {
            let mut made: Vec<Option<Tir>> = next.iter().map(|_| None).collect();
            match carried {
                Some(c) => {
                    let types = self.checked_types();
                    for (out, at) in made.iter_mut().zip(&next) {
                        let t = c
                            .get(at)
                            .ok_or("a flow lowered with every value `dyn` is not there")?;
                        // Verified before the passes after it read it.
                        let v = Verifier {
                            tir: t,
                            types,
                            layouts,
                        };
                        v.verify().map_err(
                            |_| "its flows lowered with every value `dyn` are not sound",
                        )?;
                        *out = Some(t.clone());
                    }
                }
                None => par_each(&mut made, |k, out| {
                    let rt = Runtime::new(p, ai);
                    let (m, d) = next[k];
                    *out = Some(rt.tir_lowered(m, d, shared.get(), true));
                }),
            }
            next.clear();
            for t in made.into_iter().map(|t| t.expect("lowered")) {
                for c in &t.calls {
                    if seen.insert((c.module, c.decl)) {
                        next.push((c.module, c.decl));
                    }
                }
                tirs.push(t);
            }
        }
        Ok(tirs)
    }

    /// Each flow of the project lowered on its own ([`Runtime::tir_lowered`]).
    fn tir_each(&self, layouts: &Layouts) -> Vec<Tir> {
        let mut flows = vec![];
        // Not the flows of a module a run never reaches, which may have
        // errors (spec/typed.md §6.64).
        for (m, module) in self.p.modules.iter().enumerate() {
            if !self.p.lowers(m) {
                continue;
            }
            for decl in &module.decls().decls {
                if let Decl::Flow(f) = decl {
                    flows.push((m, f.decl));
                }
            }
        }
        // Each flow is lowered on its own: on threads, each with a runtime
        // of its own (lowering only reads the project).
        let (p, ai) = (self.p, self.ai);
        let shared = SharedLayouts(layouts);
        #[cfg(not(target_arch = "wasm32"))]
        let started = std::time::Instant::now();
        let mut made: Vec<Option<Tir>> = flows.iter().map(|_| None).collect();
        par_each(&mut made, |k, out| {
            let rt = Runtime::new(p, ai);
            let (m, d) = flows[k];
            *out = Some(rt.tir_lowered(m, d, shared.get(), false));
        });
        #[cfg(not(target_arch = "wasm32"))]
        self.prom_lowered_stats(&flows, started.elapsed().as_micros());
        made.into_iter().map(|t| t.expect("lowered")).collect()
    }

    /// Ownership made explicit in `tirs` ([`Runtime::tir_lowered_all`]),
    /// and every flow verified.
    fn tir_own_all(&self, tirs: &mut [Tir], layouts: &Layouts) -> Signatures {
        let sigs = own::own_all(tirs, layouts);
        let types = self.checked_types();
        if let Err(e) = Runtime::verify_owned(tirs, &sigs, types, layouts, Some(self.p)) {
            panic!("{e}");
        }
        sigs
    }

    /// Verifies the TIR of every flow of a project, ownership explicit
    /// ([`Runtime::tir_owned_all`]): each flow on its own, its count
    /// balance too, and each call gives its inputs as the flow it runs
    /// takes them (`sigs`). The first failure, naming the flow (and with
    /// `dump`, the project, its TIR).
    pub(crate) fn verify_owned(
        tirs: &[Tir],
        sigs: &Signatures,
        types: &Types,
        layouts: &Layouts,
        dump: Option<&Project>,
    ) -> Result<(), String> {
        let shared = SharedLayouts(layouts);
        let failed = std::sync::Mutex::new(None);
        let mut each: Vec<&Tir> = tirs.iter().collect();
        let cost: Vec<usize> = tirs.iter().map(Tir::size).collect();
        par_each_costed(&mut each, &cost, |_, tir| {
            let tir: &Tir = tir;
            let layouts = shared.get();
            if let Err(e) = Self::verify_one(tir, sigs, types, layouts) {
                let mut f = failed.lock().unwrap_or_else(|e| e.into_inner());
                if f.is_none() {
                    let mut msg = format!(
                        "the TIR of flow `{}`, ownership made explicit, is not sound: {e}",
                        tir.name,
                    );
                    if let Some(p) = dump {
                        msg = format!("{msg}\n{}", tir.dump(types, layouts, p));
                    }
                    *f = Some(msg);
                }
            }
        });
        match failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Verifies the TIR of one flow, ownership explicit, as
    /// [`Runtime::verify_owned`] does each.
    pub(crate) fn verify_one(
        tir: &Tir,
        sigs: &Signatures,
        types: &Types,
        layouts: &Layouts,
    ) -> Result<(), String> {
        let v = Verifier {
            tir,
            types,
            layouts,
        };
        let calls = tir
            .calls
            .iter()
            .try_for_each(|c| match sigs.owned.get(&(c.module, c.decl)) {
                Some(o) if **o != *c.owned => Err(format!(
                    "the call of `{}` gives its inputs as {:?}, which it takes as {o:?}",
                    c.flow, c.owned
                )),
                _ => Ok(()),
            });
        v.verify().and(calls)
    }

    /// Makes and verifies the TIR of every flow of the project, ownership
    /// made explicit and its count balance verified too, and gives how many
    /// instructions (as lowered) are typed and how many are not. For tests
    /// (`tests/tir.rs`).
    #[doc(hidden)]
    pub fn tir_every_flow(&self) -> Counts {
        let layouts = Layouts::new(self.checked_types());
        let mut c = Counts::default();
        for (m, module) in self.p.modules.iter().enumerate() {
            for decl in &module.decls().decls {
                if let Decl::Flow(f) = decl {
                    c.add(&self.tir(m, f.decl, &layouts).count());
                }
            }
        }
        self.tir_owned_all(&layouts);
        c
    }

    /// The copies, drops and moves of each flow's TIR once ownership is
    /// explicit, by flow name (tests, `tests/tir.rs`).
    #[doc(hidden)]
    pub fn tir_ownership(&self) -> Vec<(String, OwnCounts)> {
        let layouts = Layouts::new(self.checked_types());
        let (tirs, _) = self.tir_owned_all(&layouts);
        tirs.iter()
            .map(|t| (t.name.clone(), t.own_counts()))
            .collect()
    }

    /// The TIR dump of each flow of the project named in `names`, in the
    /// order they are declared (`PROM_TIR_DUMP`), with ownership explicit.
    pub fn tir_dump(&self, names: &[&str]) -> String {
        let types = self.checked_types();
        let layouts = Layouts::new(types);
        let (tirs, _) = self.tir_owned_all(&layouts);
        let mut out = String::new();
        for t in &tirs {
            if names.contains(&t.name.as_str()) {
                out.push_str(&t.dump(types, &layouts, self.p));
            }
        }
        out
    }

    /// The [`Bridge`] of each flow of the project, by module and
    /// declaration (tests).
    #[doc(hidden)]
    pub fn bridges(&self) -> Vec<(usize, usize, Bridge)> {
        let mut out = vec![];
        for (m, module) in self.p.modules.iter().enumerate() {
            for (d, decl) in module.ast.decls.iter().enumerate() {
                if let TreeDecl::Flow(f) = decl {
                    out.push((m, d, Bridge::new(self, f, false)));
                }
            }
        }
        out
    }
}

impl<'p> Runtime<'p, '_> {
    /// The types of the project as lowering takes them
    /// ([`Runtime::checked_types`]), for tests of TIR and its bridges.
    #[doc(hidden)]
    pub fn types_for_tests(&self) -> &'p Types {
        self.checked_types()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{Ai, Answer, AskRequest, Halt};

    struct NoAi;

    impl Ai for NoAi {
        fn ask(&self, _: &AskRequest) -> Result<Answer, Halt> {
            unreachable!("nothing is asked")
        }
    }

    /// The bit operations every engine runs (spec/system.md §4), at the
    /// edges of the 64 bits, and the places a shift or rotation refuses.
    #[test]
    fn bit_operations_wrap_and_refuse_far_shifts() {
        let (min, max) = (i64::MIN, i64::MAX);
        assert_eq!(IntOp::And.bits(12, 10), Some(8));
        assert_eq!(IntOp::Or.bits(12, 10), Some(14));
        assert_eq!(IntOp::Xor.bits(12, -1), Some(-13));
        assert_eq!(IntOp::Shl.bits(1, 63), Some(min));
        assert_eq!(IntOp::Shr.bits(-1, 60), Some(15));
        assert_eq!(IntOp::Shr.bits(min, 63), Some(1));
        assert_eq!(IntOp::Rotl.bits(min, 1), Some(1));
        assert_eq!(IntOp::Rotr.bits(3, 1), Some(min + 1));
        assert_eq!(IntOp::Shl.bits(5, 0), Some(5));
        for op in [IntOp::Shl, IntOp::Shr, IntOp::Rotl, IntOp::Rotr] {
            for n in [64, -1, min, max] {
                assert_eq!(op.bits(1, n), None, "{op:?} by {n}");
            }
        }
        assert_eq!(IntOp::WrapAdd.bits(max, 1), Some(min));
        assert_eq!(IntOp::WrapSub.bits(min, 1), Some(max));
        assert_eq!(IntOp::WrapMul.bits(max, 2), Some(-2));
        for name in [
            "bit and",
            "bit or",
            "bit xor",
            "shifted left by",
            "shifted right by",
            "rotated left by",
            "rotated right by",
            "wrapping plus",
            "wrapping minus",
            "wrapping times",
        ] {
            let op = IntOp::of_bits(name).expect("a bit operation");
            assert!(op.is_bits());
            assert_eq!(op.bits_name(), name);
        }
        assert!(!IntOp::Add.is_bits() && !IntOp::Step.is_bits());
    }

    /// `position of`, `character code of`, `as unsigned text` and `as
    /// hex` as the kernel works them out.
    #[test]
    fn positions_codes_and_hex() {
        use crate::runtime::{character_code, hex, position, unsigned_text};
        assert_eq!(position("ca", "abcab", 1), Some(3));
        assert_eq!(position("ab", "abcab", 2), Some(4));
        assert_eq!(position("x", "abc", 1), None);
        assert_eq!(position("", "abc", 1), Some(1));
        assert_eq!(position("", "abc", 4), Some(4));
        assert_eq!(position("", "abc", 5), None);
        assert_eq!(position("a", "abc", i64::MIN), Some(1));
        assert_eq!(position("a", "abc", i64::MAX), None);
        assert_eq!(position("ế", "thế thế", 4), Some(7));
        assert_eq!(position("", "thế", 4), Some(4));
        assert_eq!(position("", "thế", 5), None);
        assert_eq!(character_code("A"), Some(65));
        assert_eq!(character_code("\u{10FFFF}"), Some(0x10FFFF));
        assert_eq!(character_code("\0"), Some(0));
        assert_eq!(character_code(""), None);
        assert_eq!(character_code("ab"), None);
        assert_eq!(unsigned_text(-1), "18446744073709551615");
        assert_eq!(unsigned_text(i64::MIN), "9223372036854775808");
        assert_eq!(hex(255), "00000000000000ff");
        assert_eq!(hex(-1), "ffffffffffffffff");
    }

    const SRC: &str = "\
point has:
    x: integer
    label: text

flow shift p as point and n as integer, gives point:
    set q to p with x: p.x + n
    if q.label is \"far\":
        finish with q
    finish with q with label: \"near\"
";

    /// The TIR of `shift`, and whether the verifier accepts it once `f`
    /// has changed it.
    fn verified(f: impl Fn(&mut Tir)) -> Result<(), String> {
        let (p, _) = crate::project::from_memory(&[("main.prom", SRC)]);
        let rt = Runtime::new(&p, &NoAi);
        let layouts = Layouts::new(rt.checked_types());
        let decl = p.modules[0]
            .decls()
            .decls
            .iter()
            .position(|d| matches!(d, Decl::Flow(_)))
            .unwrap();
        let mut tir = rt.tir(0, decl, &layouts);
        f(&mut tir);
        Verifier {
            tir: &tir,
            types: rt.checked_types(),
            layouts: &layouts,
        }
        .verify()
    }

    /// The first instruction of `tir` that `pick` matches.
    fn first(tir: &mut Tir, pick: impl Fn(&Inst) -> bool) -> &mut Inst {
        tir.blocks
            .iter_mut()
            .flat_map(|b| b.code.iter_mut())
            .find(|i| pick(i))
            .expect("an instruction of that kind")
    }

    /// The register of input `k`.
    fn input(tir: &Tir, k: usize) -> Reg {
        tir.inputs[k]
    }

    #[test]
    fn instructions_are_small() {
        assert!(
            std::mem::size_of::<Inst>() <= 24,
            "{}",
            std::mem::size_of::<Inst>()
        );
        assert!(
            std::mem::size_of::<Term>() <= 16,
            "{}",
            std::mem::size_of::<Term>()
        );
    }

    #[test]
    fn a_lowered_flow_verifies() {
        verified(|_| {}).unwrap();
    }

    #[test]
    fn the_verifier_rejects_a_register_out_of_the_frame() {
        let e = verified(|t| {
            if let Inst::Int { a, .. } = first(t, |i| matches!(i, Inst::Int { .. })) {
                *a = 999;
            }
        })
        .unwrap_err();
        assert!(e.contains("register 999"), "{e}");
    }

    #[test]
    fn the_verifier_rejects_an_operand_of_another_type() {
        let e = verified(|t| {
            // The record added as an integer.
            let p = input(t, 0);
            if let Inst::Int { b, .. } = first(t, |i| matches!(i, Inst::Int { .. })) {
                *b = p;
            }
        })
        .unwrap_err();
        assert!(e.contains("not Integer"), "{e}");
    }

    #[test]
    fn the_verifier_rejects_a_jump_out_of_the_flow() {
        let e = verified(|t| t.blocks[0].end = Term::Jmp(77)).unwrap_err();
        assert!(e.contains("block 77"), "{e}");
    }

    #[test]
    fn the_verifier_rejects_a_result_of_another_type() {
        let e = verified(|t| {
            let n = input(t, 1);
            t.blocks[0].end = Term::Ret { src: n };
        })
        .unwrap_err();
        assert!(e.contains("not Record"), "{e}");
    }

    #[test]
    fn the_verifier_rejects_a_field_of_another_type() {
        let e = verified(|t| {
            if let Inst::Field { field, .. } = first(t, |i| matches!(i, Inst::Field { .. })) {
                // `label` (a text) for `x`.
                *field = 1 - *field;
            }
        })
        .unwrap_err();
        assert!(
            e.contains("is Text, not Integer") || e.contains("is Integer, not Text"),
            "{e}"
        );
    }
}
