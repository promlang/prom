//! The code the typed engine runs: each flow's TIR made into one flat list
//! of operations ([`Op`]) whose operands are offsets in the frame, with the
//! types' layouts worked out once (sizes, the offset of each field read,
//! how `missing` is told, which values hold one block or one text). The
//! instructions that need more than that keep their TIR form and run in
//! [`super::Runtime::t_inst`] ([`Op::Slow`]).

use super::*;
use crate::runtime::tir::KFn;
use crate::typed::Ptr;

/// A word kept as it is, pointers with their provenance.
type W = std::mem::MaybeUninit<u64>;

/// One operation. Offsets (`dst`, `src`, ...) are bytes in the frame; jump
/// targets are places in [`Code::ops`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Op {
    /// Copies 8, 16 or 24 bytes, or `size`.
    Copy8 {
        dst: u32,
        src: u32,
    },
    Copy16 {
        dst: u32,
        src: u32,
    },
    Copy24 {
        dst: u32,
        src: u32,
    },
    CopyN {
        dst: u32,
        src: u32,
        size: u32,
    },
    /// A field of a boxed record: `size` bytes at `off` in the block whose
    /// address is at `src`.
    Boxed8 {
        dst: u32,
        src: u32,
        off: u32,
    },
    Boxed24 {
        dst: u32,
        src: u32,
        off: u32,
    },
    BoxedN {
        dst: u32,
        src: u32,
        off: u32,
        size: u32,
    },
    /// A word (an integer, yes/no, an option, the empty list).
    Word {
        dst: u32,
        w: u64,
    },
    /// The empty list.
    EmptyList {
        dst: u32,
    },
    /// `n` words of [`Code::pool`] from `k` (a number, a text or a `dyn`
    /// constant, as a view; `missing`).
    Words {
        dst: u32,
        k: u32,
        n: u32,
    },
    IAdd {
        dst: u32,
        a: u32,
        b: u32,
    },
    /// Two `IAdd`s of the words after each other: `dst` of `a` and `b`,
    /// then `dst + 8` of `a + 8` and `b + 8` (`x + dx`, `y + dy` of fields
    /// next to each other), with one unwind.
    IAdd2 {
        dst: u32,
        a: u32,
        b: u32,
    },
    ISub {
        dst: u32,
        a: u32,
        b: u32,
    },
    IMul {
        dst: u32,
        a: u32,
        b: u32,
    },
    /// Compared as numbers (`f64`), as the language compares them.
    ICmp {
        op: CmpOp,
        dst: u32,
        a: u32,
        b: u32,
    },
    /// Compared as integers (a loop's counter).
    ICmpX {
        op: CmpOp,
        dst: u32,
        a: u32,
        b: u32,
    },
    /// `ICmp` (or, with `exact`, `ICmpX`) then `Br` on it, its yes/no
    /// read by the branch only (so not written).
    BrICmp {
        op: CmpOp,
        exact: bool,
        a: u32,
        b: u32,
        t: u32,
        f: u32,
    },
    /// [`Op::Copy8`] of the integer at `a` to `dst`, then [`Op::BrICmp`]
    /// of it (read at `a`) and `b`.
    CopyBrICmp {
        op: CmpOp,
        exact: bool,
        dst: u32,
        a: u32,
        b: u32,
        t: u32,
        f: u32,
    },
    /// The step of `for each i from .. to n` (by `k`): `BrICmp` of `i` and
    /// `n` (exact, equal: to `exit`), else `IAddK` of `i` by `k` and
    /// `BrICmp` of `i` and `n` (exact, at most: to `body`, else `exit`).
    ForStep {
        i: u32,
        n: u32,
        k: i32,
        body: u32,
        exit: u32,
    },
    /// `IAdd`, `ISub` of a constant (a register given only that constant).
    IAddK {
        dst: u32,
        a: u32,
        k: i32,
    },
    ISubK {
        dst: u32,
        a: u32,
        k: i32,
    },
    /// `IMul` by a constant.
    IMulK {
        dst: u32,
        a: u32,
        k: i64,
    },
    /// `rem` by a constant `k` above zero of `a + b` (or, with `mul`, of
    /// `a * b`), checked (`rem(x + y, m)`): the sum not written.
    IArithRemK {
        mul: bool,
        dst: u32,
        a: u32,
        b: u32,
        k: i64,
    },
    /// [`Op::IAddK`] then [`Op::Copy8`] (or, with `dup`,
    /// [`Op::CopyDupBlock`]) of another word: `{ at: s.at + 1, errors:
    /// s.errors }`, the place after this one and what it holds.
    IAddKCopy {
        dup: bool,
        dst: u32,
        a: u32,
        k: i32,
        d2: u32,
        s2: u32,
    },
    /// Two [`Op::Word`]s of words that fit 32 bits.
    Word2 {
        d1: u32,
        d2: u32,
        w1: u32,
        w2: u32,
    },
    /// [`Op::Jmp`] to a block that starts with a [`Op::Tick`]: the tick
    /// made here, then on to the place after it.
    JmpTick {
        to: u32,
        counter: u32,
    },
    /// `div` and `rem`, rounding down: by a register (checked: not zero,
    /// not the least integer by -1), by a constant `k` above zero, by
    /// `1 << s` (a shift) and by `m + 1`, a power of two (a mask).
    IDiv {
        dst: u32,
        a: u32,
        b: u32,
    },
    IRem {
        dst: u32,
        a: u32,
        b: u32,
    },
    IDivK {
        dst: u32,
        a: u32,
        k: i64,
    },
    IRemK {
        dst: u32,
        a: u32,
        k: i64,
    },
    IShrK {
        dst: u32,
        a: u32,
        s: u32,
    },
    IAndK {
        dst: u32,
        a: u32,
        m: i64,
    },
    /// The integers as bits (spec/system.md §4, [`IntOp::bits`]): a shift
    /// or rotation by a number outside 0 to 63 fails.
    IBits {
        dst: u32,
        a: u32,
        b: u32,
        op: IntOp,
    },
    /// `BrICmp` of `a` and a constant `k`, its yes/no read by the branch
    /// only (so not written). Compared as integers: as numbers the order
    /// is the same (`k` and every integer of 53 bits or fewer is a number
    /// exactly, and one of more rounds to a number of 53 bits or more,
    /// never to `k`).
    BrICmpK {
        op: CmpOp,
        a: u32,
        k: i32,
        t: u32,
        f: u32,
    },
    /// [`Op::BrICmpK`] whose place `t` is a [`Op::Tick`] of the counter at
    /// `counter` (the round of a `repeat while` starting): the tick made
    /// here, then on to the place after it.
    BrICmpKTick {
        op: CmpOp,
        a: u32,
        k: i32,
        t: u32,
        f: u32,
        counter: u32,
    },
    /// [`Op::Br`] whose place `t` is a [`Op::Tick`] of the counter at
    /// `counter`: as [`Op::BrICmpKTick`].
    BrTick {
        cond: u32,
        t: u32,
        f: u32,
        counter: u32,
    },
    /// [`Op::Index`] of a list of texts then [`Op::BrTextEq`] of the item
    /// (read nowhere else) and the text constant at `k` in [`Code::pool`]:
    /// the item compared where it is in the list.
    BrIndexTextEqK {
        list: u32,
        at: u32,
        k: u32,
        ne: bool,
        t: u32,
        f: u32,
    },
    /// `IAndK` then [`Op::BrICmpK`] `==` (`eq`) or `!=` on what it gave
    /// (read nowhere else): `a & m` compared with `k` (`rem(x, 2^n) is
    /// k`).
    BrAndK {
        a: u32,
        m: u32,
        k: i32,
        eq: bool,
        t: u32,
        f: u32,
    },
    /// Two [`Op::BrICmpK`] of one integer, one testing a bound below and
    /// one a bound above, the second the whole block the first goes to
    /// (`x < lo or x > hi`, `x >= lo and x <= hi`): to `t` when `lo <= a
    /// <= hi`, else to `f`.
    BrIRangeK {
        a: u32,
        lo: i32,
        hi: i32,
        t: u32,
        f: u32,
    },
    /// The test of a loop over a list's items (`BrICmp` `i < n`, exact),
    /// with the two operations its place `t` starts with: [`Op::ItemAt`]
    /// of item `i` (its operands read there) and `IAddK` of `i` by 1. When
    /// `i < n` the item is copied, `i` counted and the loop goes on at `t +
    /// 2`; else to `f`.
    BrItemAt {
        i: u32,
        n: u32,
        t: u32,
        f: u32,
    },
    /// `IMulK` then `IAddK` of what it gave (read nowhere else): `a * m +
    /// c`, checked.
    IMulAddK {
        dst: u32,
        a: u32,
        m: i32,
        c: i32,
    },
    Not {
        dst: u32,
        a: u32,
    },
    TextEq {
        dst: u32,
        a: u32,
        b: u32,
        ne: bool,
    },
    /// `TextEq` of `a` and the text constant at `k` in [`Code::pool`].
    TextEqK {
        dst: u32,
        a: u32,
        k: u32,
        ne: bool,
    },
    /// `TextEq` (of a register, or with `konst` of the text at `b` in
    /// [`Code::pool`]) then `Br` on it, its yes/no read by the branch only.
    BrTextEq {
        a: u32,
        b: u32,
        ne: bool,
        konst: bool,
        t: u32,
        f: u32,
    },
    /// `IsNull`, `IsNoText` or `IsWord` (the word at `src` is `w`), `IsByte`
    /// (the byte at `src` is `b`), `IsVariant` (the option word of the
    /// block at `src` is `o`), then `Br` on it, its yes/no read by the
    /// branch only.
    BrWord {
        src: u32,
        w: u64,
        t: u32,
        f: u32,
    },
    BrByte {
        src: u32,
        b: u8,
        t: u32,
        f: u32,
    },
    BrVariant {
        src: u32,
        o: u32,
        t: u32,
        f: u32,
    },
    /// `CharTest` then `Br` on it, its yes/no read by the branch only.
    BrCharTest {
        x: u32,
        f: u8,
        t: u32,
        no: u32,
    },
    /// Item `at` (from 0) of the list at `list`, of `size` bytes.
    ItemAt {
        dst: u32,
        list: u32,
        at: u32,
        size: u32,
    },
    ListLen {
        dst: u32,
        src: u32,
    },
    TextLen {
        dst: u32,
        src: u32,
    },
    /// Whether the word at `src` is null.
    IsNull {
        dst: u32,
        src: u32,
    },
    /// Whether the byte at `src` is `b`.
    IsByte {
        dst: u32,
        src: u32,
        b: u8,
    },
    /// Whether a text's data word (at `src`) is 1.
    IsNoText {
        dst: u32,
        src: u32,
    },
    /// Whether the word at `src` is `w` (a choice's option).
    IsWord {
        dst: u32,
        src: u32,
        w: u64,
    },
    /// Whether the option word of the block at `src` is `o`.
    IsVariant {
        dst: u32,
        src: u32,
        o: u32,
    },
    /// One count more, or less, of the block whose address is at `src`, or
    /// of the text at `src`; of a value of type `ty` (any layout).
    DupBlock {
        src: u32,
    },
    /// [`Op::Copy8`] of a block's address, then [`Op::DupBlock`] of the
    /// copy.
    CopyDupBlock {
        dst: u32,
        src: u32,
    },
    DupText {
        src: u32,
    },
    Dup {
        src: u32,
        ty: TypeId,
    },
    DropBlock {
        src: u32,
        ty: TypeId,
    },
    DropText {
        src: u32,
    },
    /// Counts once more the `dyn` value at `src` (a clone kept in place).
    DupDyn {
        src: u32,
    },
    /// Drops the `dyn` value at `src`.
    DropDyn {
        src: u32,
    },
    /// [`Op::DropText`] of the text at `a`, then of the one at `b`.
    DropText2 {
        a: u32,
        b: u32,
    },
    /// The `extra` word at `src` dropped (null but for a record given
    /// fields its type does not declare).
    DropExtra {
        src: u32,
    },
    Drop {
        src: u32,
        ty: TypeId,
    },
    /// `Call` number `call` of the flow ([`Code::calls`]).
    Call {
        call: u32,
    },
    /// A `Call` of the flow itself: its operations, frame size and bytes
    /// to zero are those of the caller, held already.
    CallOwn {
        call: u32,
    },
    /// Fails when flows run each other as deep as they may, `more` levels
    /// below the flow's own (`Inst::Deep`).
    Deep {
        more: u32,
    },
    /// One more round of `repeat while` (the counter at `counter`):
    /// fails with text `msg` past the limit.
    Tick {
        counter: u32,
        msg: u32,
    },
    /// `list[at]` (from 1, checked), an item of `size` bytes.
    Index {
        dst: u32,
        list: u32,
        at: u32,
        size: u32,
    },
    /// `part(t, from, to)` of a text.
    PartText {
        dst: u32,
        t: u32,
        from: u32,
        to: u32,
    },
    /// `part(t, at, at)`: one character of a text (read in place when the
    /// text is all ASCII).
    CharAt {
        dst: u32,
        t: u32,
        at: u32,
    },
    /// `is_letter`, `is_numeric` (`f` 1) or `is_mark` (2) of a text.
    CharTest {
        dst: u32,
        t: u32,
        f: u8,
    },
    /// `starts_with`, `ends_with` (`f` 1) or `contains` (2) of two texts.
    TextTest {
        dst: u32,
        a: u32,
        b: u32,
        f: u8,
    },
    /// `a + b` of two texts.
    Concat {
        dst: u32,
        a: u32,
        b: u32,
    },
    /// `a + b` of two texts, `a` handed over (its drop just after taken
    /// in): appended to in place when its string is held once
    /// (`Text::concat_taken`).
    ConcatTake {
        dst: u32,
        a: u32,
        b: u32,
    },
    /// A branch whose two ways each start with one integer operation that
    /// writes the same register, then go on alike: both operations worked
    /// out, the one of the way taken kept, and on after it in place `t`
    /// (`f` when it is the other way: where a failure of its operation
    /// unwinds). [`Code::selects`] `sel` holds the test and the two.
    Select {
        sel: u32,
        t: u32,
        f: u32,
    },
    /// `Inst::Record` by plan `plan` of [`Code::records`].
    Record {
        plan: u32,
    },
    /// Instruction `i` of [`Code::insts`], run by `t_inst`.
    Slow {
        i: u32,
    },
    /// Instruction `i` of [`Code::insts`], a `Dyn`, run by `t_dyn`.
    Dyn {
        i: u32,
    },
    /// `ToDyn` of the integer at `src`.
    ToDynInt {
        dst: u32,
        src: u32,
    },
    /// `ToDyn` of the yes/no at `src`.
    ToDynBool {
        dst: u32,
        src: u32,
    },
    /// `FromDyn` to an integer: the `dyn` value at `src` written at
    /// `dst` when it is one; instruction `i` otherwise, with its check
    /// and message.
    FromDynInt {
        dst: u32,
        src: u32,
        i: u32,
    },
    /// [`Op::FromDynInt`] to a yes/no.
    FromDynBool {
        dst: u32,
        src: u32,
        i: u32,
    },
    /// `Convert` (`Conv::Widen`) of the register at `src`, of type `a`, to
    /// `dst`, of type `b`, on typed memory ([`super::widen`]).
    Widen {
        dst: u32,
        src: u32,
        a: TypeId,
        b: TypeId,
    },
    Jmp {
        to: u32,
    },
    Br {
        cond: u32,
        t: u32,
        f: u32,
    },
    /// `Switch` on a choice (its word, `(o << 1) | 1`) or, with `variant`,
    /// a choice with fields (the option word of its block) whose cases
    /// are all options: the place of each option in [`Code::jumps`] `tab`,
    /// its last the default's.
    SwitchOption {
        src: u32,
        tab: u32,
        variant: bool,
    },
    /// `Inst::With` (one or several in a row on one record) by plan `plan`
    /// of [`Code::withs`].
    With {
        plan: u32,
    },
    /// [`Op::With`] by plan `plan` of a record kept in place, then
    /// [`Op::Push`] of it (read nowhere else) to the list at `list` (of
    /// type `ty`): made in the list's room when there is some.
    WithPush {
        plan: u32,
        list: u32,
        ty: TypeId,
    },
    /// Two [`Op::Record`]s in a row (a record, then the one it is given
    /// to).
    Record2 {
        a: u32,
        b: u32,
    },
    /// [`Op::DropBlock`] then [`Op::Br`] (a value given to a call let go
    /// of, then what the call gave tested).
    DropBlockBr {
        src: u32,
        ty: TypeId,
        cond: u32,
        t: u32,
        f: u32,
    },
    /// [`Op::Record`] by plan `plan` of a record kept in place, then
    /// [`Op::Push`] of it as [`Op::WithPush`].
    RecordPush {
        plan: u32,
        list: u32,
        ty: TypeId,
    },
    /// `Inst::Push` of a value of `size` bytes at `val` to the list at
    /// `list` (of type `ty`); `once` when nothing else reads the value's
    /// register (for [`Op::WithPush`]).
    Push {
        list: u32,
        val: u32,
        size: u32,
        ty: TypeId,
        once: bool,
    },
    /// [`Op::Push`] of a constant: the `size` bytes at `k` in
    /// [`Code::pool`] (a number, a text as a view: nothing to count).
    PushK {
        list: u32,
        k: u32,
        size: u32,
        ty: TypeId,
    },
    /// [`Op::PushK`]s in a row: those of [`Code::pushes`] from `at`, `n`
    /// of them, in turn.
    PushKs {
        at: u32,
        n: u32,
    },
    /// `Inst::Narrow` of a value whose `missing` is told by one word or
    /// byte at `off` in it (`kind` 0: a null word, 1: a word 1, 2: byte
    /// `b`), copied (`size` bytes) when there; else instruction `i` of
    /// [`Code::insts`] fails as it does.
    Narrow {
        kind: u8,
        b: u8,
        dst: u32,
        src: u32,
        size: u32,
        i: u32,
        off: u32,
    },
    /// `Inst::OptionField` checked, of a field of 8 bytes at `off` in the
    /// block at `src`, of option `o`; of another option, instruction `i`
    /// of [`Code::insts`] fails as it does.
    OptField8 {
        dst: u32,
        src: u32,
        off: u32,
        o: u32,
        i: u32,
    },
    /// [`Op::OptField8`] of a choice with fields kept in place at `src`:
    /// its option word `w`, the field at `src + off`.
    OptFieldIn8 {
        dst: u32,
        src: u32,
        off: u32,
        w: u32,
        i: u32,
    },
    /// `table[key]` of a table of type `tty` into `dst` (of type `dty`).
    TableGet {
        dst: u32,
        table: u32,
        key: u32,
        tty: TypeId,
        dty: TypeId,
    },
    /// Whether the table at `table` (items of type `item`) has `key`.
    TableHas {
        dst: u32,
        table: u32,
        key: u32,
        item: TypeId,
    },
    /// `Switch` on register `src` with table `table`; the block it goes
    /// to starts at [`Code::starts`] `base` + its number (`base` is not 0
    /// in the lane without `Deep`, [`Code::deep`]).
    Switch {
        src: Reg,
        table: u32,
        base: u32,
    },
    /// `Switch` on the text at `src` by [`Code::texts`] `sw` (`base` as
    /// [`Op::Switch`]'s).
    SwitchText {
        src: u32,
        sw: u32,
        base: u32,
    },
    /// `Ret` or (`yields`) `Yield` of register `src`, at `at`, of `size`
    /// bytes. After a `Ret`, nothing reads the frame (a `Yield` ends a
    /// branch of `together`, whose frame may be the flow's).
    Ret {
        src: Reg,
        at: u32,
        size: u32,
        yields: bool,
    },
    /// `Stop`, `Fail` and `NoMatch`: the TIR terminator of block `b`.
    End {
        b: u32,
    },
}

/// A flow of the program a call runs ([`CallPlan::flow`]).
#[derive(Clone, Copy)]
pub(super) struct FlowRef(pub *const super::Flow);

// SAFETY: a flow of the program the plan's code is part of: the program
// holds both, never adds to its flows once made (so none moves), and
// shares them (`Flow` is `Send` and `Sync`).
unsafe impl Send for FlowRef {}
// SAFETY: as above.
unsafe impl Sync for FlowRef {}

/// What [`decode`] is told of the flow a call runs.
pub(super) struct Callee {
    pub flow: FlowRef,
    /// Where it keeps each input.
    pub inputs: Vec<Slot>,
    /// Whether it is the flow being decoded ([`Op::CallOwn`]).
    pub own: bool,
}

/// A `Call` made ready: the flow run, and where each value given goes.
pub(super) struct CallPlan {
    /// The flow run (of the program, found without its number).
    pub flow: FlowRef,
    /// The offset in the frame of the register the result goes to.
    pub out: u32,
    /// For each value given: its offset in the caller's frame, its offset
    /// in the callee's, its size.
    pub args: Box<[(u32, u32, u32)]>,
    /// How many levels below the flow's own the call is made
    /// ([`super::super::tir::CallInfo::more`]).
    pub more: u32,
}

/// A flow's operations.
#[derive(Default)]
pub(super) struct Code {
    pub ops: Box<[Op]>,
    /// For each operation that may fail, its unwind ([`Tir::unwinds`]).
    pub unwind: Box<[u32]>,
    /// Where each block starts in `ops`; with `deep`, then where each
    /// starts in the second lane.
    pub starts: Box<[u32]>,
    /// The number of blocks.
    pub blocks: u32,
    /// Of a flow with `Deep`s, the most levels one looks below the flow's
    /// own: `ops` then holds every block twice, the second time (the
    /// second lane) without them, for a frame none of them can fail in.
    pub deep: Option<u32>,
    /// With `deep`: where the first block starts in the second lane.
    pub lane: u32,
    /// The bytes of a new frame of the flow to zero ([`zeroed`]).
    pub zero: Box<[(u32, u32)]>,
    /// The instructions [`Op::Slow`] runs.
    pub insts: Box<[Inst]>,
    pub pool: Box<[W]>,
    /// Each `Call`'s plan, by its number in the TIR.
    pub plans: Box<[CallPlan]>,
    /// The plans [`Op::Record`] runs.
    pub records: Box<[RecordPlan]>,
    /// The switches on texts [`Op::SwitchText`] runs.
    pub texts: Box<[TextSwitch]>,
    /// The plans [`Op::With`] runs.
    pub withs: Box<[WithPlan]>,
    /// The places [`Op::SwitchOption`] goes to.
    pub jumps: Box<[Box<[u32]>]>,
    /// What each [`Op::Select`] works out.
    pub selects: Box<[Select]>,
    /// The constants [`Op::PushKs`] adds to lists.
    pub pushes: Box<[ConstPush]>,
}

/// One [`Op::PushK`] of an [`Op::PushKs`].
#[derive(Clone, Copy, Debug)]
pub(super) struct ConstPush {
    pub list: u32,
    pub k: u32,
    pub size: u32,
    pub ty: TypeId,
}

/// The test and the two operations of an [`Op::Select`].
#[derive(Clone, Copy, Debug)]
pub(super) struct Select {
    pub test: Test,
    pub dst: u32,
    /// The operation of the way taken when the test holds, then of the
    /// other.
    pub arms: [Arith; 2],
}

/// The test of an [`Op::Select`]: that of [`Op::BrAndK`], [`Op::BrICmpK`]
/// or [`Op::Br`].
#[derive(Clone, Copy, Debug)]
pub(super) enum Test {
    AndK { a: u32, m: i64, k: i64, eq: bool },
    CmpK { op: CmpOp, a: u32, k: i64 },
    Byte { cond: u32 },
}

/// An integer operation of one register and constants that writes one
/// word: what an arm of an [`Op::Select`] does (`ISubK` as an `AddK` of
/// `-k`).
#[derive(Clone, Copy, Debug)]
pub(super) enum Arith {
    Copy {
        src: u32,
    },
    Word {
        w: i64,
    },
    AddK {
        a: u32,
        k: i64,
    },
    MulK {
        a: u32,
        k: i64,
    },
    MulAddK {
        a: u32,
        m: i64,
        c: i64,
    },
    /// By `k` above zero.
    DivK {
        a: u32,
        k: i64,
    },
    RemK {
        a: u32,
        k: i64,
    },
    ShrK {
        a: u32,
        s: u32,
    },
    AndK {
        a: u32,
        m: i64,
    },
}

/// `op` as an [`Arith`], and the register it writes.
fn arith(op: &Op) -> Option<(u32, Arith)> {
    Some(match *op {
        Op::Copy8 { dst, src } => (dst, Arith::Copy { src }),
        Op::Word { dst, w } => (dst, Arith::Word { w: w as i64 }),
        Op::IAddK { dst, a, k } => (dst, Arith::AddK { a, k: i64::from(k) }),
        Op::ISubK { dst, a, k } => (
            dst,
            Arith::AddK {
                a,
                k: -i64::from(k),
            },
        ),
        Op::IMulK { dst, a, k } => (dst, Arith::MulK { a, k }),
        Op::IMulAddK { dst, a, m, c } => (
            dst,
            Arith::MulAddK {
                a,
                m: i64::from(m),
                c: i64::from(c),
            },
        ),
        Op::IDivK { dst, a, k } if k > 0 => (dst, Arith::DivK { a, k }),
        Op::IRemK { dst, a, k } if k > 0 => (dst, Arith::RemK { a, k }),
        Op::IShrK { dst, a, s } if s < 64 => (dst, Arith::ShrK { a, s }),
        Op::IAndK { dst, a, m } => (dst, Arith::AndK { a, m }),
        _ => return None,
    })
}

impl Code {
    /// Where a frame at depth `depth` starts running block `b`: in the
    /// second lane when no `Deep` can fail at that depth, flows going at
    /// most `limit` levels deep ([`crate::runtime::Runtime::max_depth`]).
    #[inline(always)]
    pub fn start(&self, b: BlockId, depth: usize, limit: usize) -> usize {
        let lane = match self.deep {
            Some(more) if depth + (more as usize) < limit => self.blocks as usize,
            _ => 0,
        };
        // SAFETY: `starts` holds a place for each block in each lane.
        debug_assert!(lane + (b as usize) < self.starts.len());
        unsafe { *self.starts.get_unchecked(lane + b as usize) as usize }
    }

    /// [`Code::start`] of the first block, told by branches (so that the
    /// processor reads the first operation without waiting for the test)
    /// and without reading `starts`.
    #[inline(always)]
    pub fn entry(&self, depth: usize, limit: usize) -> usize {
        match self.deep {
            None => 0,
            Some(more) if depth + (more as usize) < limit => self.lane as usize,
            Some(_) => {
                std::hint::cold_path();
                0
            }
        }
    }
}

/// One or several `Inst::With` in a row on one record (each but the last
/// read only by the next) made ready: the record moved from `src` to
/// `dst`, then each field given its value.
pub(super) struct WithPlan {
    pub dst: u32,
    pub src: u32,
    /// Boxed: the block's address at `src` and `dst`; else the record in
    /// place, `size` bytes.
    pub boxed: bool,
    pub size: u32,
    /// The record's type (boxed: to copy or let go of its block).
    pub ty: TypeId,
    /// The bits of the optional fields, in the body.
    pub absent: u32,
    pub fields: Box<[WithField]>,
    /// When every field is a word holding no pointer and not optional
    /// ([`WithPlan::finish`]): each field's offset in the body and its
    /// value's in the frame, written as words; else empty.
    pub words: Box<[(u32, u32)]>,
}

impl WithPlan {
    /// [`WithPlan::words`] worked out, once its fields are known.
    fn finish(&mut self) {
        if self
            .fields
            .iter()
            .all(|f| f.size == 8 && !f.drop && f.bit.is_none() && f.off % 8 == 0)
        {
            self.words = self.fields.iter().map(|f| (f.off, f.val)).collect();
        }
    }
}

pub(super) struct WithField {
    /// The field's offset in the body, and its type.
    pub off: u32,
    pub ty: TypeId,
    /// The value's offset in the frame, and its size.
    pub val: u32,
    pub size: u32,
    /// Whether the field holds pointers (the old value is dropped, the
    /// new one kept aside first: it may be a view inside the old one).
    pub drop: bool,
    /// The bit of an optional field, cleared.
    pub bit: Option<u32>,
}

/// A switch on a text with more than one case, made ready: the cases
/// found by a hash of the text rather than compared one by one.
pub(super) struct TextSwitch {
    /// The cases of at most `value::INLINE` bytes, by the two words of
    /// the text kept in place (`Text::short_words`), in a table of a power
    /// of two places, at least twice as many as the cases: each at the
    /// place [`TextSwitch::place`] gives, or the first free one after it
    /// (a free place's block is [`TextSwitch::FREE`]); of cases written
    /// twice, the first.
    pub short: Box<[([u64; 2], BlockId)]>,
    /// 64 less the bits of a place; 0 for a switch of at most
    /// [`FEW_CASES`] cases, whose `short` are its cases in turn.
    pub shift: u32,
    /// The longer cases, in order: their places in the switch's cases.
    pub long: Box<[u32]>,
    /// The switch of the TIR (for the longer cases' texts).
    pub table: u32,
    pub default: BlockId,
}

impl TextSwitch {
    pub const FREE: BlockId = BlockId::MAX;

    /// Where the case of words `w` is looked for first.
    #[inline(always)]
    pub fn place(&self, w: [u64; 2]) -> usize {
        ((w[0] ^ w[1].rotate_left(32)).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> self.shift) as usize
    }

    /// The block of the case of words `w`, if one.
    #[inline(always)]
    pub fn find(&self, w: [u64; 2]) -> Option<BlockId> {
        if self.shift == 0 {
            // A few cases: in turn.
            return self
                .short
                .iter()
                .find(|(k, _)| same2(*k, w))
                .map(|(_, b)| *b);
        }
        let mask = self.short.len() - 1;
        let mut i = self.place(w);
        loop {
            let (k, b) = self.short[i];
            if b == Self::FREE {
                return None;
            }
            if same2(k, w) {
                return Some(b);
            }
            i = (i + 1) & mask;
        }
    }
}

/// Whether two pairs of words are the same (word by word: no call of
/// `PartialEq` where the code is made small).
#[inline(always)]
fn same2(a: [u64; 2], b: [u64; 2]) -> bool {
    a[0] == b[0] && a[1] == b[1]
}

/// The switches on texts of at most this many cases look for theirs in
/// turn, not by a hash.
const FEW_CASES: usize = 4;

/// The switches on texts with more cases than this are made a
/// [`TextSwitch`].
const TEXT_SWITCH_CASES: usize = 1;

fn text_switch(s: &crate::runtime::tir::SwitchInfo, table: u32) -> Option<TextSwitch> {
    use crate::runtime::tir::Case;
    if s.cases.len() <= TEXT_SWITCH_CASES {
        return None;
    }
    if s.cases.len() <= FEW_CASES {
        let mut short: Vec<([u64; 2], BlockId)> = vec![];
        let mut long = vec![];
        for (i, (c, b)) in s.cases.iter().enumerate() {
            let Case::Text(t) = c else { return None };
            match t.short_words() {
                Some(w) if !short.iter().any(|(x, _)| *x == w) => short.push((w, *b)),
                Some(_) => {}
                None => long.push(i as u32),
            }
        }
        return Some(TextSwitch {
            short: short.into(),
            shift: 0,
            long: long.into(),
            table,
            default: s.default,
        });
    }
    let places = (2 * s.cases.len()).next_power_of_two().max(2);
    let mut sw = TextSwitch {
        short: vec![([0, 0], TextSwitch::FREE); places].into(),
        shift: 64 - places.trailing_zeros(),
        long: Box::new([]),
        table,
        default: s.default,
    };
    let mut long = vec![];
    for (i, (c, b)) in s.cases.iter().enumerate() {
        let Case::Text(t) = c else { return None };
        match t.short_words() {
            Some(w) => {
                if sw.find(w).is_none() {
                    let mut k = sw.place(w);
                    while sw.short[k].1 != TextSwitch::FREE {
                        k = (k + 1) & (places - 1);
                    }
                    sw.short[k] = (w, *b);
                }
            }
            None => long.push(i as u32),
        }
    }
    sw.long = long.into();
    Some(sw)
}

/// Where the record an [`Op::Record`] makes goes.
#[derive(Clone, Copy, Debug)]
pub(super) enum RecordHow {
    /// In place in the frame, `size` bytes at `dst`.
    InPlace,
    /// A block of `8 + size` bytes, its address at `dst`.
    Boxed,
    /// A block of `8 + size` bytes of a choice with fields, option `o`
    /// (its word first in the body), its address at `dst`.
    Variant { o: u64 },
    /// An option without fields of the choice with fields `ty`: its one
    /// block, made with the layouts (`Layouts::option_block`).
    Fixed { ty: TypeId, o: u32 },
    /// In place in the frame, `size` bytes at `dst`, of a choice with
    /// fields kept in place: its option word `w` first.
    InPlaceVariant { w: u64 },
}

/// `Inst::Record` made ready (spec/typed.md §6.16): where the record goes,
/// and each field's bytes, worked out once rather than looked up in the
/// layouts at each record made.
pub(super) struct RecordPlan {
    pub dst: u32,
    pub how: RecordHow,
    /// The bytes of the body (without the block's count).
    pub size: u32,
    /// For each field given a value: its offset in the body, the offset of
    /// the value in the frame, its size in bytes.
    pub copies: Box<[(u32, u32, u32)]>,
    /// The bytes of the fields left out that are not zero once each is
    /// `missing` (the body starts zeroed): offset in the body, byte. The
    /// bits that say they were left out are among them.
    pub bytes: Box<[(u32, u8)]>,
    /// The words of the fields given a constant (an integer, a text as a
    /// view: nothing to count): offset in the body, word.
    pub words: Box<[(u32, W)]>,
    /// The bytes of a body kept in place to zero before the copies (offset
    /// and length): the words no copy writes whole.
    pub zero: Box<[(u32, u32)]>,
    /// Some fields are written where the record is kept by the operations
    /// that work them out (or a record made there): it is made only there,
    /// never in a list's room ([`Op::RecordPush`]).
    pub made: bool,
    /// The fields made where the record is kept by other operations
    /// (offset and length), as [`RecordPlan::finish`] was given them.
    pub made_at: Box<[(u32, u32)]>,
}

/// Rounds a register's size up to whole words (registers are 8-aligned
/// and take whole words of the frame).
fn words(size: usize) -> usize {
    size.div_ceil(8) * 8
}

/// The words of a value of `size` bytes at `p`.
unsafe fn words_of(p: *const u8, size: usize) -> Vec<W> {
    let mut out = vec![W::new(0); size.div_ceil(8)];
    // SAFETY: `size` bytes at `p`.
    unsafe { std::ptr::copy_nonoverlapping(p, out.as_mut_ptr() as *mut u8, size) };
    out
}

/// A copy of `size` bytes.
fn copy_op(dst: u32, src: u32, size: usize) -> Op {
    match size {
        0 => Op::Jmp { to: u32::MAX },
        8 => Op::Copy8 { dst, src },
        16 => Op::Copy16 { dst, src },
        24 => Op::Copy24 { dst, src },
        n => Op::CopyN {
            dst,
            src,
            size: n as u32,
        },
    }
}

/// The operations that copy (`dup`) or drop the value of type `t` at
/// `s` whose pointers are `ptrs`: one for each pointer when there are a
/// few blocks, texts and `extra` words (a record kept in place: `spot`'s
/// list and `extra` word), else one that walks the layout's pointers.
fn count_ops(ptrs: &[Ptr], s: u32, t: TypeId, dup: bool) -> Vec<Op> {
    // A `dyn` value (most registers of a flow that runs with every value
    // `dyn`, spec/typed.md §6.74): its `Value` counted or dropped at once.
    if let [Ptr::Dyn(k)] = ptrs {
        let src = s + *k as u32;
        return vec![match dup {
            true => Op::DupDyn { src },
            false => Op::DropDyn { src },
        }];
    }
    let simple = ptrs.len() <= 3
        && ptrs
            .iter()
            .all(|p| matches!(p, Ptr::Block(..) | Ptr::Text(_) | Ptr::Extra(_)));
    if !simple {
        return vec![match dup {
            true => Op::Dup { src: s, ty: t },
            false => Op::Drop { src: s, ty: t },
        }];
    }
    ptrs.iter()
        .map(|p| match (*p, dup) {
            (Ptr::Block(k, _) | Ptr::Extra(k), true) => Op::DupBlock { src: s + k as u32 },
            (Ptr::Block(k, bt), false) => Op::DropBlock {
                src: s + k as u32,
                ty: bt,
            },
            (Ptr::Extra(k), false) => Op::DropExtra { src: s + k as u32 },
            (Ptr::Text(k), true) => Op::DupText { src: s + k as u32 },
            (Ptr::Text(k), false) => Op::DropText { src: s + k as u32 },
            _ => unreachable!("a block, a text or an `extra` word"),
        })
        .collect()
}

/// What the operations made of a flow's TIR need to know of its registers
/// to fuse operations: how many times each is read, and the constant a
/// register written only once, by a constant, always holds.
struct Regs {
    /// How many instructions and terminators read each register, and
    /// unwinds name it.
    uses: Vec<u32>,
    /// `uses`, without the `With`s that write the register (which count
    /// as reading it: they may change it in place).
    reads: Vec<u32>,
    /// The integer of a register of type `integer` written once, by a
    /// constant.
    int: Vec<Option<i64>>,
    /// The text of a register of type `text` written once, by a constant
    /// (its number in [`Tir::consts`]).
    text: Vec<Option<u32>>,
}

impl Regs {
    fn of(tir: &Tir, l: &Layouts) -> Regs {
        let n = tir.regs.len();
        let mut uses = vec![0u32; n];
        let mut defs = vec![0u32; n];
        for &r in &tir.inputs {
            defs[r as usize] += 1;
        }
        let mut konst: Vec<Option<u32>> = vec![None; n];
        let mut with_dsts = vec![0u32; n];
        for b in &tir.blocks {
            for i in &b.code {
                tir.defs_uses(i, &mut |r| uses[r as usize] += 1, &mut |r| {
                    defs[r as usize] += 1
                });
                if let Inst::Const { dst, k } = *i {
                    konst[dst as usize] = Some(k);
                }
                if let Inst::With { dst, .. } = *i {
                    with_dsts[dst as usize] += 1;
                }
                if let Inst::Together { t } = *i {
                    for &(r, _) in tir.togethers[t as usize].iter() {
                        defs[r as usize] += 2;
                        uses[r as usize] += 2;
                    }
                }
            }
            tir.term_uses(&b.end, &mut |r| uses[r as usize] += 1);
        }
        for u in &tir.unwinds {
            for p in u.iter() {
                uses[p.reg as usize] += 1;
            }
        }
        let mut int = vec![None; n];
        let mut text = vec![None; n];
        for r in 0..n {
            let Some(k) = konst[r] else { continue };
            if defs[r] != 1 {
                continue;
            }
            match (&tir.consts[k as usize], &l.get(tir.regs[r].ty).kind) {
                (Konst::Int(v), Kind::Integer) => int[r] = Some(*v),
                (Konst::Text(_), Kind::Text) => text[r] = Some(k),
                _ => {}
            }
        }
        let reads = uses.iter().zip(&with_dsts).map(|(u, w)| u - w).collect();
        Regs {
            uses,
            reads,
            int,
            text,
        }
    }
}

/// Takes back the operation just made in the block (which starts at
/// `start`) when it only writes the constant of register `kr` (at offset
/// `kat`) that the operation about to be made takes in itself, and nothing
/// else reads it.
fn unconst(ops: &mut Vec<Op>, unwind: &mut Vec<u32>, start: u32, regs: &Regs, kr: Reg, kat: u32) {
    if regs.uses[kr as usize] != 1 || ops.len() <= start as usize {
        return;
    }
    let wrote = match ops.last() {
        Some(Op::Word { dst, .. }) | Some(Op::Words { dst, .. }) => *dst == kat,
        _ => false,
    };
    if wrote {
        ops.pop();
        unwind.pop();
    }
}

/// The blocks of at most this many operations a jump to is replaced by.
const SHORT_BLOCK: usize = 3;

/// How far back in a block [`forward`] looks for a copy.
const FORWARD_REACH: usize = 8;

/// `op` reading in place what an operation made before it in the block
/// (which starts at `start`) copied, when that copy is all that operation
/// does, nothing else reads what it wrote (a field of a record kept in
/// place, a variable read once) and nothing in between writes either
/// place: the copy taken back.
fn forward(
    ops: &mut Vec<Op>,
    unwind: &mut Vec<u32>,
    start: u32,
    regs: &Regs,
    reg_at: &RegAt,
    mut op: Op,
) -> Op {
    // Each operand in turn.
    loop {
        let n = ops.len();
        op = forward_one(ops, unwind, start, regs, reg_at, op);
        if ops.len() == n {
            return op;
        }
    }
}

/// [`forward`] of one copy, the last one `op` reads.
fn forward_one(
    ops: &mut Vec<Op>,
    unwind: &mut Vec<u32>,
    start: u32,
    regs: &Regs,
    reg_at: &RegAt,
    mut op: Op,
) -> Op {
    let lo = (start as usize).max(ops.len().saturating_sub(FORWARD_REACH));
    for j in (lo..ops.len()).rev() {
        let (dst, src, n) = match ops[j] {
            Op::Copy8 { dst, src } => (dst, src, 8),
            Op::Copy16 { dst, src } => (dst, src, 16),
            Op::Copy24 { dst, src } => (dst, src, 24),
            // A yes/no, a byte (a field of a record kept in place).
            Op::CopyN { dst, src, size } if size < 8 => (dst, src, size),
            _ => {
                // Looked past only when what it writes is known.
                if frame_writes(&ops[j]).is_none() {
                    return op;
                }
                continue;
            }
        };
        // Read at the copy's place, or (a word or a byte that tells
        // `missing`) inside it.
        let small = matches!(
            op,
            Op::IsNull { .. }
                | Op::IsNoText { .. }
                | Op::IsWord { .. }
                | Op::IsByte { .. }
                | Op::BrWord { .. }
                | Op::BrByte { .. }
        );
        let hit = |at: u32| at == dst || (small && at > dst && at < dst + n);
        let mut found = false;
        let mut probe = op;
        if !reads_mut(&mut probe, &mut |at| found |= hit(*at)) || !found {
            // Not read here: looked past, as an operation that writes `dst`.
            continue;
        }
        if !reg_at
            .get(&dst)
            .is_some_and(|&r| regs.uses[r as usize] == 1)
        {
            return op;
        }
        let overlaps = |(at, len): (u32, u32), x: u32| at < x + n && x < at + len;
        if ops[j + 1..].iter().any(|o| match frame_writes(o) {
            Some(w) => overlaps(w, dst) || overlaps(w, src),
            None => true,
        }) {
            return op;
        }
        reads_mut(&mut op, &mut |at| {
            if hit(*at) {
                *at = src + (*at - dst);
            }
        });
        ops.remove(j);
        unwind.remove(j);
        return op;
    }
    op
}

/// [`writes`], and nothing (an empty range) for the operations that only
/// count a pointer's block or text, or drop it, which write nothing in the
/// frame (a value read after them is the one read before).
fn frame_writes(op: &Op) -> Option<(u32, u32)> {
    match op {
        Op::DupBlock { .. }
        | Op::DupText { .. }
        | Op::DropBlock { .. }
        | Op::DropText { .. }
        | Op::DropText2 { .. }
        | Op::DupDyn { .. }
        | Op::DropDyn { .. }
        | Op::DropExtra { .. } => Some((0, 0)),
        _ => writes(op),
    }
}

/// The offset in the frame a field of a record about to be made can be
/// copied from instead of `at` (`len` bytes, a register read only by the
/// record): where the copy before it in the block (which starts at
/// `start`) that wrote `at` copied from, that copy taken back, when nothing
/// in between writes either place and it is not in the record's own room
/// (`room`, offset and length).
#[allow(clippy::too_many_arguments)]
fn forward_field(
    ops: &mut Vec<Op>,
    unwind: &mut Vec<u32>,
    start: u32,
    regs: &Regs,
    reg_at: &RegAt,
    records: &[RecordPlan],
    at: u32,
    len: u32,
    room: (u32, u32),
) -> Option<u32> {
    // What an operation writes, records made included.
    let written = |op: &Op| match *op {
        Op::Record { plan } => Some(records[plan as usize].room()),
        _ => frame_writes(op),
    };
    let overlaps = |(a, n): (u32, u32), (b, m): (u32, u32)| a < b + m && b < a + n;
    let lo = (start as usize).max(ops.len().saturating_sub(FORWARD_REACH));
    for j in (lo..ops.len()).rev() {
        let (dst, src, n) = match ops[j] {
            Op::Copy8 { dst, src } => (dst, src, 8),
            Op::Copy16 { dst, src } => (dst, src, 16),
            Op::Copy24 { dst, src } => (dst, src, 24),
            _ => {
                let w = written(&ops[j])?;
                if overlaps(w, (at, len)) {
                    return None;
                }
                continue;
            }
        };
        if dst != at {
            if overlaps((dst, n), (at, len)) {
                return None;
            }
            continue;
        }
        if n != words(len as usize) as u32
            || !reg_at
                .get(&dst)
                .is_some_and(|&r| regs.uses[r as usize] == 1)
            || overlaps((src, n), room)
            || ops[j + 1..].iter().any(|o| match written(o) {
                Some(w) => overlaps(w, (src, n)),
                None => true,
            })
        {
            return None;
        }
        ops.remove(j);
        unwind.remove(j);
        return Some(src);
    }
    None
}

/// The operation made before in the block (which starts at `start`) that
/// writes the constant at `at` (`len` bytes: a `Word` of an integer, a
/// yes/no or an option, or the `Words` of a text or a number), taken back,
/// when its register is read only by the record about to be made and
/// nothing in between writes it.
#[allow(clippy::too_many_arguments)]
fn take_const(
    ops: &mut Vec<Op>,
    unwind: &mut Vec<u32>,
    start: u32,
    regs: &Regs,
    reg_at: &RegAt,
    records: &[RecordPlan],
    at: u32,
    len: u32,
) -> Option<Op> {
    if !reg_at.get(&at).is_some_and(|&r| regs.uses[r as usize] == 1) {
        return None;
    }
    let written = |op: &Op| match *op {
        Op::Record { plan } => Some(records[plan as usize].room()),
        _ => frame_writes(op),
    };
    let size = words(len as usize) as u32;
    let overlaps = |(a, n): (u32, u32)| a < at + size && at < a + n;
    let lo = (start as usize).max(ops.len().saturating_sub(2 * FORWARD_REACH));
    for j in (lo..ops.len()).rev() {
        let found = match ops[j] {
            Op::Word { dst, .. } if dst == at => len == 1 || len == 8,
            Op::Words { dst, n, .. } if dst == at => n * 8 == len,
            _ => {
                if overlaps(written(&ops[j])?) {
                    return None;
                }
                continue;
            }
        };
        if !found {
            return None;
        }
        unwind.remove(j);
        return Some(ops.remove(j));
    }
    None
}

/// The bytes of the frame `op` writes, at most (offset and length), for
/// the operations that write one register and nothing else; `None` for the
/// others.
fn writes(op: &Op) -> Option<(u32, u32)> {
    Some(match *op {
        Op::Copy8 { dst, .. }
        | Op::Boxed8 { dst, .. }
        | Op::Word { dst, .. }
        | Op::EmptyList { dst }
        | Op::IAdd { dst, .. }
        | Op::ISub { dst, .. }
        | Op::IMul { dst, .. }
        | Op::IDiv { dst, .. }
        | Op::IRem { dst, .. }
        | Op::IAddK { dst, .. }
        | Op::ISubK { dst, .. }
        | Op::IMulK { dst, .. }
        | Op::IDivK { dst, .. }
        | Op::IRemK { dst, .. }
        | Op::IShrK { dst, .. }
        | Op::IAndK { dst, .. }
        | Op::IBits { dst, .. }
        | Op::IMulAddK { dst, .. }
        | Op::ICmp { dst, .. }
        | Op::ICmpX { dst, .. }
        | Op::Not { dst, .. }
        | Op::TextEq { dst, .. }
        | Op::TextEqK { dst, .. }
        | Op::ListLen { dst, .. }
        | Op::TextLen { dst, .. }
        | Op::IsNull { dst, .. }
        | Op::IsByte { dst, .. }
        | Op::IsNoText { dst, .. }
        | Op::IsWord { dst, .. }
        | Op::IsVariant { dst, .. }
        | Op::CharTest { dst, .. }
        | Op::OptField8 { dst, .. }
        | Op::OptFieldIn8 { dst, .. }
        | Op::TableHas { dst, .. }
        | Op::CopyDupBlock { dst, .. }
        | Op::IArithRemK { dst, .. }
        | Op::TextTest { dst, .. } => (dst, 8),
        Op::Copy16 { dst, .. } | Op::IAdd2 { dst, .. } => (dst, 16),
        Op::Copy24 { dst, .. } | Op::Boxed24 { dst, .. } => (dst, 24),
        Op::CopyN { dst, size, .. }
        | Op::BoxedN { dst, size, .. }
        | Op::ItemAt { dst, size, .. }
        | Op::Narrow { dst, size, .. }
        | Op::Index { dst, size, .. } => (dst, words(size as usize) as u32),
        Op::Words { dst, n, .. } => (dst, n * 8),
        _ => return None,
    })
}

/// Calls `f` on each offset `op` only reads; `false` for an operation
/// that may do more with an operand (give it away, keep it, drop it).
fn reads_mut(op: &mut Op, f: &mut impl FnMut(&mut u32)) -> bool {
    match op {
        Op::IAdd { a, b, .. }
        | Op::ISub { a, b, .. }
        | Op::IMul { a, b, .. }
        | Op::IDiv { a, b, .. }
        | Op::IRem { a, b, .. }
        | Op::IBits { a, b, .. }
        | Op::ICmp { a, b, .. }
        | Op::ICmpX { a, b, .. }
        | Op::BrICmp { a, b, .. }
        | Op::TextEq { a, b, .. }
        | Op::TextTest { a, b, .. } => {
            f(a);
            f(b);
        }
        Op::BrTextEq { a, b, konst, .. } => {
            f(a);
            if !*konst {
                f(b);
            }
        }
        Op::IAddK { a, .. }
        | Op::ISubK { a, .. }
        | Op::IMulK { a, .. }
        | Op::IDivK { a, .. }
        | Op::IRemK { a, .. }
        | Op::IShrK { a, .. }
        | Op::IAndK { a, .. }
        | Op::BrICmpK { a, .. }
        | Op::TextEqK { a, .. }
        | Op::Not { a, .. } => f(a),
        Op::CharTest { t, .. } => f(t),
        Op::BrCharTest { x, .. } => f(x),
        Op::ListLen { src, .. }
        | Op::TextLen { src, .. }
        | Op::IsNull { src, .. }
        | Op::IsByte { src, .. }
        | Op::IsNoText { src, .. }
        | Op::IsWord { src, .. }
        | Op::IsVariant { src, .. }
        | Op::Boxed8 { src, .. }
        | Op::Boxed24 { src, .. }
        | Op::BoxedN { src, .. } => f(src),
        Op::Narrow { src, .. }
        | Op::OptField8 { src, .. }
        | Op::BrWord { src, .. }
        | Op::BrByte { src, .. }
        | Op::BrVariant { src, .. }
        | Op::SwitchOption { src, .. } => f(src),
        Op::TableGet { table, key, .. } | Op::TableHas { table, key, .. } => {
            f(table);
            f(key);
        }
        Op::ItemAt { list, at, .. } | Op::Index { list, at, .. } => {
            f(list);
            f(at);
        }
        Op::CharAt { t, at, .. } => {
            f(t);
            f(at);
        }
        Op::PartText { t, from, to, .. } => {
            f(t);
            f(from);
            f(to);
        }
        Op::Br { cond, .. } => f(cond),
        _ => return false,
    }
    true
}

/// `x op k` as a bound of a range: `Some((true, lo))` for `x >= lo`,
/// `Some((false, hi))` for `x <= hi`, `None` for `==` and `!=` (and a bound
/// past `i32`).
fn bound(op: CmpOp, k: i32) -> Option<(bool, i32)> {
    match op {
        CmpOp::Ge => Some((true, k)),
        CmpOp::Gt => k.checked_add(1).map(|lo| (true, lo)),
        CmpOp::Le => Some((false, k)),
        CmpOp::Lt => k.checked_sub(1).map(|hi| (false, hi)),
        _ => None,
    }
}

/// The negation of a comparison (`!(x op k)` is `x (not op) k`).
fn negated(op: CmpOp) -> CmpOp {
    match op {
        CmpOp::Lt => CmpOp::Ge,
        CmpOp::Le => CmpOp::Gt,
        CmpOp::Gt => CmpOp::Le,
        CmpOp::Ge => CmpOp::Lt,
        CmpOp::Eq => CmpOp::Ne,
        CmpOp::Ne => CmpOp::Eq,
    }
}

/// [`Op::BrIRangeK`] of `BrICmpK { op, a, k, t, f }` (block numbers) and
/// the operation the block it goes to starts with (`first`), when that is
/// a `BrICmpK` of the same `a` against the other bound, which goes where
/// this one does on one side: `x < lo or x > hi` (both to the place out of
/// range), `x >= lo and x <= hi` (both to the place out of range when
/// false).
fn range_of(op: CmpOp, a: u32, k: i32, t: u32, f: u32, first: impl Fn(u32) -> Op) -> Option<Op> {
    // The way this branch goes on to the second test, and the condition
    // under which it does not (it goes to `out`, out of range).
    let (next, out, out_when) = match first(f) {
        Op::BrICmpK { a: a2, .. } if a2 == a => (f, t, op),
        _ => match first(t) {
            Op::BrICmpK { a: a2, .. } if a2 == a => (t, f, negated(op)),
            _ => return None,
        },
    };
    let Op::BrICmpK {
        op: op2,
        k: k2,
        t: t2,
        f: f2,
        ..
    } = first(next)
    else {
        return None;
    };
    // The second test goes out of range on one side, in range on the other.
    let (out_when2, inside) = match (t2 == out, f2 == out) {
        (true, false) => (op2, f2),
        (false, true) => (negated(op2), t2),
        _ => return None,
    };
    // Out of range when `x < lo` or `x > hi`: in range when the negations
    // of both hold, one a bound below and one above.
    let (b1, b2) = (bound(negated(out_when), k)?, bound(negated(out_when2), k2)?);
    let (lo, hi) = match (b1, b2) {
        ((true, lo), (false, hi)) | ((false, hi), (true, lo)) => (lo, hi),
        _ => return None,
    };
    (lo <= hi).then_some(Op::BrIRangeK {
        a,
        lo,
        hi,
        t: inside,
        f: out,
    })
}

/// The word at `at` once the operations `ops` (a block's so far) have run,
/// when the last of them to write any of its first `len` bytes is a `Word`
/// (a constant) at `at` and every one after it writes only what [`writes`]
/// says, elsewhere.
fn const_word(ops: &[Op], at: u32, len: u32) -> Option<u64> {
    for op in ops.iter().rev() {
        let (w, n) = writes(op)?;
        if w < at + len && at < w + n {
            return match *op {
                Op::Word { dst, w } if dst == at => Some(w),
                _ => None,
            };
        }
    }
    None
}

/// `op` with its operands swapped: `a op b` is `b (swapped op) a`.
fn swapped(op: CmpOp) -> CmpOp {
    match op {
        CmpOp::Lt => CmpOp::Gt,
        CmpOp::Le => CmpOp::Ge,
        CmpOp::Gt => CmpOp::Lt,
        CmpOp::Ge => CmpOp::Le,
        op => op,
    }
}

/// The register at each offset of a frame where one starts, of those that
/// take room: registers are at multiples of 8 ([`Slot::at`]), so found by
/// the offset's word, without hashing (spec/typed.md §6.63).
pub(super) struct RegAt(Vec<Reg>);

impl RegAt {
    /// Nothing starts at a word that has this.
    const NONE: Reg = Reg::MAX;

    fn of(slots: &[Slot]) -> RegAt {
        let mut at = vec![];
        for (r, s) in slots.iter().enumerate() {
            // One elsewhere (never) is left out: every use of this asks
            // whether a register starts there to do less work.
            if s.size == 0 || !s.at.is_multiple_of(8) {
                continue;
            }
            let w = (s.at / 8) as usize;
            if at.len() <= w {
                at.resize(w + 1, Self::NONE);
            }
            at[w] = r as Reg;
        }
        RegAt(at)
    }

    /// The register that starts at offset `at`, if one does.
    fn get(&self, at: &u32) -> Option<&Reg> {
        if !at.is_multiple_of(8) {
            return None;
        }
        self.0.get((at / 8) as usize).filter(|&&r| r != Self::NONE)
    }
}

/// Makes the code of `tir`, whose callees are `callees` (their TIR, by
/// call), over `l`; the bytes of a new frame to zero are `zero`
/// ([`zeroed`], kept with a flow linked into prom, spec/typed.md §6.63).
pub(super) fn decode(
    tir: &Tir,
    l: &Layouts,
    slots: &[Slot],
    callee_inputs: &[Callee],
    zero: &[(u32, u32)],
) -> Code {
    let at = |r: Reg| slots[r as usize].at;
    let size = |r: Reg| slots[r as usize].size as usize;
    let ty = |r: Reg| slots[r as usize].ty;
    let mut ops: Vec<Op> = vec![];
    let mut unwind: Vec<u32> = vec![];
    let mut insts: Vec<Inst> = vec![];
    let mut pool: Vec<W> = vec![];
    let mut records: Vec<RecordPlan> = vec![];
    let mut texts: Vec<TextSwitch> = vec![];
    let mut withs: Vec<WithPlan> = vec![];
    let mut jumps: Vec<Box<[u32]>> = vec![];
    let mut starts = vec![0u32; tir.blocks.len()];
    // The records kept in place made in the room of the record made just
    // after them (the frame's offset of each one's register, and where it
    // is made instead).
    let mut placed: HashMap<u32, u32> = HashMap::new();
    let mut pushes: Vec<ConstPush> = vec![];
    let regs = Regs::of(tir, l);
    // The register at each offset of the frame (those that take room).
    let reg_at = RegAt::of(slots);
    // The ops whose targets are blocks, to make places once all are known.
    for (bi, block) in tir.blocks.iter().enumerate() {
        starts[bi] = ops.len() as u32;
        let mut k = 0;
        while k < block.code.len() {
            let i = &block.code[k];
            let u = block.unwind.get(k).copied().unwrap_or(0);
            let mut slow = |ops: &mut Vec<Op>, unwind: &mut Vec<u32>| {
                insts.push(*i);
                ops.push(Op::Slow {
                    i: (insts.len() - 1) as u32,
                });
                unwind.push(u);
            };
            let start = starts[bi];
            let push = |ops: &mut Vec<Op>, unwind: &mut Vec<u32>, op: Op| {
                // A copy of nothing is no operation.
                if let Op::Jmp { to: u32::MAX } = op {
                    return;
                }
                let op = forward(ops, unwind, start, &regs, &reg_at, op);
                ops.push(op);
                unwind.push(u);
            };
            match *i {
                Inst::Copy { dst, src } | Inst::Move { dst, src } => push(
                    &mut ops,
                    &mut unwind,
                    copy_op(at(dst), at(src), words(size(dst))),
                ),
                Inst::Field { dst, src, field } | Inst::Take { dst, src, field } => {
                    let Kind::Record { body, boxed } = &l.get(ty(src)).kind else {
                        unreachable!("a record")
                    };
                    let f = &body.fields[field as usize];
                    let n = size(dst);
                    if *boxed {
                        let off = (8 + f.offset) as u32;
                        let op = match n {
                            8 => Op::Boxed8 {
                                dst: at(dst),
                                src: at(src),
                                off,
                            },
                            24 => Op::Boxed24 {
                                dst: at(dst),
                                src: at(src),
                                off,
                            },
                            n => Op::BoxedN {
                                dst: at(dst),
                                src: at(src),
                                off,
                                size: n as u32,
                            },
                        };
                        push(&mut ops, &mut unwind, op);
                    } else {
                        // A field of a record the operation just before
                        // copied out of a block, read only here: read from
                        // the block.
                        let boxed_from = match ops.last() {
                            _ if ops.len() <= start as usize || regs.uses[src as usize] != 1 => {
                                None
                            }
                            Some(
                                &(Op::Boxed24 {
                                    dst: d,
                                    src: b,
                                    off,
                                }
                                | Op::BoxedN {
                                    dst: d,
                                    src: b,
                                    off,
                                    ..
                                }),
                            ) if d == at(src) => Some((b, off + f.offset as u32)),
                            _ => None,
                        };
                        // A field of a record kept in place that the
                        // operation just before copied out of another,
                        // read only here (`left.next.at`): read from the
                        // other (spec/typed.md §6.32).
                        let copied_from = match ops.last() {
                            _ if boxed_from.is_some()
                                || n == 0
                                || ops.len() <= start as usize
                                || regs.uses[src as usize] != 1 =>
                            {
                                None
                            }
                            Some(
                                &(Op::Copy16 { dst: d, src: s }
                                | Op::Copy24 { dst: d, src: s }
                                | Op::CopyN { dst: d, src: s, .. }),
                            ) if d == at(src) => Some(s + f.offset as u32),
                            _ => None,
                        };
                        if let Some(s) = copied_from {
                            *ops.last_mut().expect("the copy") = copy_op(at(dst), s, n);
                            *unwind.last_mut().expect("the copy's unwind") = u;
                            k += 1;
                            continue;
                        }
                        match boxed_from {
                            Some((b, off)) => {
                                *ops.last_mut().expect("the copy") = match n {
                                    8 => Op::Boxed8 {
                                        dst: at(dst),
                                        src: b,
                                        off,
                                    },
                                    24 => Op::Boxed24 {
                                        dst: at(dst),
                                        src: b,
                                        off,
                                    },
                                    n => Op::BoxedN {
                                        dst: at(dst),
                                        src: b,
                                        off,
                                        size: n as u32,
                                    },
                                };
                                *unwind.last_mut().expect("the copy's unwind") = u;
                            }
                            None => push(
                                &mut ops,
                                &mut unwind,
                                copy_op(at(dst), at(src) + f.offset as u32, n),
                            ),
                        }
                    }
                }
                Inst::Const { dst, k: c } => {
                    let kind = &l.get(ty(dst)).kind;
                    let op = match (&tir.consts[c as usize], kind) {
                        (Konst::Int(n), Kind::Integer) => Some(Op::Word {
                            dst: at(dst),
                            w: *n as u64,
                        }),
                        (Konst::Int(n), Kind::Number) => {
                            pool.extend(
                                [u64::from(crate::typed::layout::NUMBER_WHOLE), *n as u64]
                                    .map(W::new),
                            );
                            Some((pool.len() - 2, 2)).map(|(k, n)| Op::Words {
                                dst: at(dst),
                                k: k as u32,
                                n,
                            })
                        }
                        (Konst::Num(x), Kind::Number) => {
                            pool.extend(
                                [
                                    u64::from(crate::typed::layout::NUMBER_FRACTION),
                                    x.to_bits(),
                                ]
                                .map(W::new),
                            );
                            Some(Op::Words {
                                dst: at(dst),
                                k: (pool.len() - 2) as u32,
                                n: 2,
                            })
                        }
                        (Konst::Bool(b), _) => Some(Op::Word {
                            dst: at(dst),
                            w: u64::from(*b),
                        }),
                        (Konst::Option(o), _) => Some(Op::Word {
                            dst: at(dst),
                            w: ((*o as u64) << 1) | 1,
                        }),
                        (Konst::EmptyList, _) => Some(Op::EmptyList { dst: at(dst) }),
                        (Konst::Text(t), _) => {
                            // SAFETY: a text's 24 bytes (a view: the flow's
                            // constants keep its string).
                            pool.extend(unsafe { words_of(t as *const Text as *const u8, 24) });
                            Some(Op::Words {
                                dst: at(dst),
                                k: (pool.len() - 3) as u32,
                                n: 3,
                            })
                        }
                        (Konst::Dyn(v), _) => {
                            // SAFETY: a `Value`'s 32 bytes, a view as above.
                            pool.extend(unsafe { words_of(v as *const Value as *const u8, 32) });
                            Some(Op::Words {
                                dst: at(dst),
                                k: (pool.len() - 4) as u32,
                                n: 4,
                            })
                        }
                        (Konst::Missing, Kind::Dyn) => {
                            let v = Value::Missing;
                            // SAFETY: `missing` holds nothing to count.
                            pool.extend(unsafe { words_of(&v as *const Value as *const u8, 32) });
                            Some(Op::Words {
                                dst: at(dst),
                                k: (pool.len() - 4) as u32,
                                n: 4,
                            })
                        }
                        (Konst::Missing, Kind::Unit) | (Konst::Nothing, _) => None,
                        (Konst::Missing, _) => {
                            let n = size(dst);
                            let mut room = vec![W::new(0); n.div_ceil(8)];
                            // SAFETY: zeroed room for a value of the type.
                            unsafe { l.missing_at(ty(dst), room.as_mut_ptr() as *mut u8) };
                            let k = pool.len();
                            let w = room.len();
                            pool.extend(room);
                            Some(Op::Words {
                                dst: at(dst),
                                k: k as u32,
                                n: w as u32,
                            })
                        }
                        (Konst::EmptyTable, _) => {
                            slow(&mut ops, &mut unwind);
                            k += 1;
                            continue;
                        }
                        (c, kind) => unreachable!("constant {c:?} in a register of {kind:?}"),
                    };
                    if let Some(op) = op {
                        push(&mut ops, &mut unwind, op);
                    }
                }
                Inst::Int { op, dst, a, b } if op.is_bits() => {
                    let (dst, a, b) = (at(dst), at(a), at(b));
                    push(&mut ops, &mut unwind, Op::IBits { dst, a, b, op });
                }
                Inst::Int { op, dst, a, b } if op != IntOp::Div && op != IntOp::Rem => {
                    // Of a constant: the constant in the operation.
                    let int32 = |r: Reg| regs.int[r as usize].and_then(|k| i32::try_from(k).ok());
                    let konst = match op {
                        IntOp::Add | IntOp::Step => int32(b)
                            .map(|k| (a, b, i64::from(k)))
                            .or(int32(a).map(|k| (b, a, i64::from(k)))),
                        IntOp::Sub => int32(b).map(|k| (a, b, i64::from(k))),
                        _ => regs.int[b as usize]
                            .map(|k| (a, b, k))
                            .or(regs.int[a as usize].map(|k| (b, a, k))),
                    };
                    if let Some((x, kr, k)) = konst {
                        unconst(&mut ops, &mut unwind, starts[bi], &regs, kr, at(kr));
                        let (dst, a) = (at(dst), at(x));
                        let op = match op {
                            IntOp::Add | IntOp::Step => Op::IAddK {
                                dst,
                                a,
                                k: k as i32,
                            },
                            IntOp::Sub => Op::ISubK {
                                dst,
                                a,
                                k: k as i32,
                            },
                            _ => Op::IMulK { dst, a, k },
                        };
                        push(&mut ops, &mut unwind, op);
                    } else {
                        let (dst, a, b) = (at(dst), at(a), at(b));
                        let op = match op {
                            IntOp::Add | IntOp::Step => Op::IAdd { dst, a, b },
                            IntOp::Sub => Op::ISub { dst, a, b },
                            _ => Op::IMul { dst, a, b },
                        };
                        push(&mut ops, &mut unwind, op);
                    }
                }
                Inst::Int { op, dst, a, b } => {
                    // `div` and `rem`, rounding down. By a constant above
                    // zero nothing can fail: by a power of two, a shift or
                    // a mask.
                    let div = op == IntOp::Div;
                    let op = match regs.int[b as usize].filter(|&k| k > 0) {
                        Some(k) => {
                            unconst(&mut ops, &mut unwind, starts[bi], &regs, b, at(b));
                            let (dst, a) = (at(dst), at(a));
                            match (k.count_ones() == 1, div) {
                                (true, true) => Op::IShrK {
                                    dst,
                                    a,
                                    s: k.trailing_zeros(),
                                },
                                (true, false) => Op::IAndK { dst, a, m: k - 1 },
                                (false, true) => Op::IDivK { dst, a, k },
                                (false, false) => Op::IRemK { dst, a, k },
                            }
                        }
                        None => {
                            let (dst, a, b) = (at(dst), at(a), at(b));
                            match div {
                                true => Op::IDiv { dst, a, b },
                                false => Op::IRem { dst, a, b },
                            }
                        }
                    };
                    push(&mut ops, &mut unwind, op);
                }
                Inst::ICmp {
                    op,
                    exact,
                    dst,
                    a,
                    b,
                } => {
                    let (dst, a, b) = (at(dst), at(a), at(b));
                    let op = match exact {
                        false => Op::ICmp { op, dst, a, b },
                        true => Op::ICmpX { op, dst, a, b },
                    };
                    push(&mut ops, &mut unwind, op);
                }
                Inst::Not { dst, a } => push(
                    &mut ops,
                    &mut unwind,
                    Op::Not {
                        dst: at(dst),
                        a: at(a),
                    },
                ),
                Inst::Eq { dst, a, b, ne } if matches!(l.get(ty(a)).kind, Kind::Text) => {
                    let konst = regs.text[b as usize]
                        .map(|c| (a, b, c))
                        .or(regs.text[a as usize].map(|c| (b, a, c)));
                    let op = match konst {
                        Some((x, kr, c)) => {
                            unconst(&mut ops, &mut unwind, starts[bi], &regs, kr, at(kr));
                            let Konst::Text(t) = &tir.consts[c as usize] else {
                                unreachable!("a text constant")
                            };
                            // SAFETY: a text's 24 bytes (a view: the flow's
                            // constants keep its string).
                            pool.extend(unsafe { words_of(t as *const Text as *const u8, 24) });
                            Op::TextEqK {
                                dst: at(dst),
                                a: at(x),
                                k: (pool.len() - 3) as u32,
                                ne,
                            }
                        }
                        None => Op::TextEq {
                            dst: at(dst),
                            a: at(a),
                            b: at(b),
                            ne,
                        },
                    };
                    push(&mut ops, &mut unwind, op);
                }
                Inst::ItemAt { dst, list, at: k } => push(
                    &mut ops,
                    &mut unwind,
                    Op::ItemAt {
                        dst: at(dst),
                        list: at(list),
                        at: at(k),
                        size: size(dst) as u32,
                    },
                ),
                Inst::Len { dst, src } if !matches!(l.get(ty(src)).kind, Kind::Table { .. }) => {
                    let op = match l.get(ty(src)).kind {
                        Kind::List { .. } => Op::ListLen {
                            dst: at(dst),
                            src: at(src),
                        },
                        _ => Op::TextLen {
                            dst: at(dst),
                            src: at(src),
                        },
                    };
                    push(&mut ops, &mut unwind, op);
                }
                Inst::IsMissing { dst, src } => {
                    let op = match l.get(ty(src)).kind {
                        Kind::Optional { niche, .. } => match niche {
                            Niche::Null => Some(Op::IsNull {
                                dst: at(dst),
                                src: at(src),
                            }),
                            Niche::Text => Some(Op::IsNoText {
                                dst: at(dst),
                                src: at(src) + crate::value::TEXT_DATA_AT as u32,
                            }),
                            Niche::Byte(b) => Some(Op::IsByte {
                                dst: at(dst),
                                src: at(src),
                                b,
                            }),
                            Niche::Flag { flag, .. } => Some(Op::IsByte {
                                dst: at(dst),
                                src: at(src) + flag as u32,
                                b: 1,
                            }),
                            Niche::Same => None,
                        },
                        _ => None,
                    };
                    match op {
                        Some(op) => push(&mut ops, &mut unwind, op),
                        None => slow(&mut ops, &mut unwind),
                    }
                }
                Inst::IsOption { dst, src, option } => {
                    // A choice with fields kept in place has its option
                    // word where a choice has it.
                    let op = match &l.get(ty(src)).kind {
                        Kind::Variant(v) if !v.in_place => Op::IsVariant {
                            dst: at(dst),
                            src: at(src),
                            o: option,
                        },
                        _ => Op::IsWord {
                            dst: at(dst),
                            src: at(src),
                            w: ((option as u64) << 1) | 1,
                        },
                    };
                    push(&mut ops, &mut unwind, op);
                }
                Inst::Dup { src } | Inst::Drop { src } => {
                    let dup = matches!(i, Inst::Dup { .. });
                    let (s, t) = (at(src), ty(src));
                    for op in count_ops(&l.get(t).pointers, s, t, dup) {
                        push(&mut ops, &mut unwind, op);
                    }
                }
                Inst::Call { call, .. } => {
                    let op = if callee_inputs[call as usize].own {
                        Op::CallOwn { call }
                    } else {
                        Op::Call { call }
                    };
                    push(&mut ops, &mut unwind, op)
                }
                Inst::Deep { more } => push(&mut ops, &mut unwind, Op::Deep { more }),
                Inst::Tick { counter, msg } => push(
                    &mut ops,
                    &mut unwind,
                    Op::Tick {
                        counter: at(counter),
                        msg,
                    },
                ),
                Inst::Index { dst, list, at: k } => push(
                    &mut ops,
                    &mut unwind,
                    Op::Index {
                        dst: at(dst),
                        list: at(list),
                        at: at(k),
                        size: size(dst) as u32,
                    },
                ),
                Inst::Kernel { f, dst, args } => {
                    let a = &tir.lists[args as usize];
                    let op = match f {
                        KFn::PartText if a[1] == a[2] => Some(Op::CharAt {
                            dst: at(dst),
                            t: at(a[0]),
                            at: at(a[1]),
                        }),
                        KFn::PartText => Some(Op::PartText {
                            dst: at(dst),
                            t: at(a[0]),
                            from: at(a[1]),
                            to: at(a[2]),
                        }),
                        KFn::IsLetter | KFn::IsNumeric | KFn::IsMark => Some(Op::CharTest {
                            dst: at(dst),
                            t: at(a[0]),
                            f: match f {
                                KFn::IsLetter => 0,
                                KFn::IsNumeric => 1,
                                _ => 2,
                            },
                        }),
                        KFn::StartsWith | KFn::EndsWith | KFn::Contains => Some(Op::TextTest {
                            dst: at(dst),
                            a: at(a[0]),
                            b: at(a[1]),
                            f: match f {
                                KFn::StartsWith => 0,
                                KFn::EndsWith => 1,
                                _ => 2,
                            },
                        }),
                        // `a + b` where `a` is dropped just after (`set
                        // line to line + more`): `a` handed over, and the
                        // drop taken in.
                        KFn::Concat
                            if matches!(block.code.get(k + 1), Some(&Inst::Drop { src })
                                if src == a[0])
                                && a[0] != a[1]
                                && a[0] != dst
                                && a[1] != dst =>
                        {
                            k += 1;
                            Some(Op::ConcatTake {
                                dst: at(dst),
                                a: at(a[0]),
                                b: at(a[1]),
                            })
                        }
                        KFn::Concat => Some(Op::Concat {
                            dst: at(dst),
                            a: at(a[0]),
                            b: at(a[1]),
                        }),
                        _ => None,
                    };
                    match op {
                        Some(op) => push(&mut ops, &mut unwind, op),
                        None => slow(&mut ops, &mut unwind),
                    }
                }
                Inst::Convert {
                    dst,
                    src,
                    how: Conv::Widen,
                    ..
                } if super::widen::widens_natively(l, ty(src), ty(dst)) => push(
                    &mut ops,
                    &mut unwind,
                    Op::Widen {
                        dst: at(dst),
                        src: at(src),
                        a: ty(src),
                        b: ty(dst),
                    },
                ),
                Inst::OptionField {
                    dst,
                    src,
                    field,
                    option,
                    check: false,
                } => {
                    // Read in the block, after its option word; or in place.
                    let Kind::Variant(v) = &l.get(ty(src)).kind else {
                        unreachable!("a choice with fields")
                    };
                    let f = &v.options[option as usize].body.fields[field as usize];
                    let n = size(dst);
                    let off = (8 + f.offset) as u32;
                    let op = match (v.in_place, n) {
                        (true, n) => copy_op(at(dst), at(src) + f.offset as u32, n),
                        (false, 8) => Op::Boxed8 {
                            dst: at(dst),
                            src: at(src),
                            off,
                        },
                        (false, 24) => Op::Boxed24 {
                            dst: at(dst),
                            src: at(src),
                            off,
                        },
                        (false, n) => Op::BoxedN {
                            dst: at(dst),
                            src: at(src),
                            off,
                            size: n as u32,
                        },
                    };
                    push(&mut ops, &mut unwind, op);
                }
                Inst::OptionField {
                    dst,
                    src,
                    field,
                    option,
                    check: true,
                } if size(dst) == 8 => {
                    let Kind::Variant(v) = &l.get(ty(src)).kind else {
                        unreachable!("a choice with fields")
                    };
                    let f = &v.options[option as usize].body.fields[field as usize];
                    insts.push(*i);
                    let op = match v.in_place {
                        true => Op::OptFieldIn8 {
                            dst: at(dst),
                            src: at(src),
                            off: f.offset as u32,
                            w: v.option_word(option) as u32,
                            i: (insts.len() - 1) as u32,
                        },
                        false => Op::OptField8 {
                            dst: at(dst),
                            src: at(src),
                            off: (8 + f.offset) as u32,
                            o: option,
                            i: (insts.len() - 1) as u32,
                        },
                    };
                    push(&mut ops, &mut unwind, op);
                }
                Inst::Narrow { dst, src, .. } => {
                    let how = match l.get(ty(src)).kind {
                        Kind::Optional { niche, .. } => match niche {
                            Niche::Null => Some((0, 0, 0)),
                            Niche::Text => Some((1, 0, crate::value::TEXT_DATA_AT as u32)),
                            Niche::Byte(b) => Some((2, b, 0)),
                            Niche::Flag { flag, at: 0 } => Some((2, 1, flag as u32)),
                            _ => None,
                        },
                        _ => None,
                    };
                    match how {
                        Some((kind, b, off)) => {
                            insts.push(*i);
                            push(
                                &mut ops,
                                &mut unwind,
                                Op::Narrow {
                                    kind,
                                    b,
                                    dst: at(dst),
                                    src: at(src),
                                    size: size(dst) as u32,
                                    i: (insts.len() - 1) as u32,
                                    off,
                                },
                            );
                        }
                        None => slow(&mut ops, &mut unwind),
                    }
                }
                // A table keyed by integers takes the instruction's own
                // way (`TableGet`, `TableHas` here read a text key).
                Inst::TableGet { dst, table, key }
                    if matches!(
                        l.get(ty(table)).kind,
                        Kind::Table {
                            keys: Keys::Text,
                            ..
                        }
                    ) =>
                {
                    push(
                        &mut ops,
                        &mut unwind,
                        Op::TableGet {
                            dst: at(dst),
                            table: at(table),
                            key: at(key),
                            tty: ty(table),
                            dty: ty(dst),
                        },
                    )
                }
                Inst::TableHas { dst, table, key }
                    if matches!(
                        l.get(ty(table)).kind,
                        Kind::Table {
                            keys: Keys::Text,
                            ..
                        }
                    ) =>
                {
                    let Kind::Table { item, .. } = l.get(ty(table)).kind else {
                        unreachable!("a table")
                    };
                    push(
                        &mut ops,
                        &mut unwind,
                        Op::TableHas {
                            dst: at(dst),
                            table: at(table),
                            key: at(key),
                            item,
                        },
                    )
                }
                Inst::DropField { src, field } if field == crate::runtime::tir::EXTRA => {
                    let Kind::Record { body, .. } = &l.get(ty(src)).kind else {
                        unreachable!("a record")
                    };
                    let s = at(src) + body.extra.expect("an `extra` word") as u32;
                    push(&mut ops, &mut unwind, Op::DropExtra { src: s });
                }
                Inst::DropField { src, field } => {
                    let Kind::Record { body, .. } = &l.get(ty(src)).kind else {
                        unreachable!("a record")
                    };
                    let f = &body.fields[field as usize];
                    let s = at(src) + f.offset as u32;
                    for op in count_ops(&l.get(f.ty).pointers, s, f.ty, false) {
                        push(&mut ops, &mut unwind, op);
                    }
                }
                Inst::With {
                    dst,
                    src,
                    field,
                    val,
                    ..
                } => {
                    let rt = ty(src);
                    let Kind::Record { body, boxed } = &l.get(rt).kind else {
                        unreachable!("a record")
                    };
                    let f = &body.fields[field as usize];
                    let wf = WithField {
                        off: f.offset as u32,
                        ty: f.ty,
                        val: at(val),
                        size: l.get(f.ty).size as u32,
                        drop: !l.get(f.ty).pointers.is_empty(),
                        bit: f.bit,
                    };
                    // On the record the `With` just before made, read only
                    // here: one plan. (A `With` counts as reading the record
                    // it changes in place: so twice.)
                    let last = match ops.last() {
                        Some(&Op::With { plan })
                            if ops.len() > start as usize
                                && withs[plan as usize].dst == at(src)
                                && withs[plan as usize].src != at(src)
                                && regs.uses[src as usize] == 2 =>
                        {
                            Some(plan)
                        }
                        _ => None,
                    };
                    match last {
                        Some(plan) => {
                            let w = &mut withs[plan as usize];
                            w.dst = at(dst);
                            let mut fs = std::mem::take(&mut w.fields).into_vec();
                            fs.push(wf);
                            w.fields = fs.into();
                            unwind.pop();
                            unwind.push(u);
                        }
                        None => {
                            withs.push(WithPlan {
                                dst: at(dst),
                                src: at(src),
                                boxed: *boxed,
                                size: body.size as u32,
                                ty: rt,
                                absent: body.absent as u32,
                                fields: Box::new([wf]),
                                words: Box::default(),
                            });
                            push(
                                &mut ops,
                                &mut unwind,
                                Op::With {
                                    plan: (withs.len() - 1) as u32,
                                },
                            );
                        }
                    }
                }
                Inst::Push { list, val, .. } => {
                    let Kind::List { item } = l.get(ty(list)).kind else {
                        unreachable!("a list")
                    };
                    push(
                        &mut ops,
                        &mut unwind,
                        Op::Push {
                            list: at(list),
                            val: at(val),
                            size: l.get(item).size as u32,
                            ty: ty(list),
                            once: regs.reads[val as usize] == 1,
                        },
                    )
                }
                Inst::Record { dst, rec } => {
                    let mut plan = record_plan(tir, l, slots, dst, rec);
                    // Each field given a constant read nowhere else: the
                    // constant in the plan, not written to its register.
                    let mut konst: Vec<(u32, W)> = vec![];
                    let mut bytes = std::mem::take(&mut plan.bytes).into_vec();
                    let mut copies = std::mem::take(&mut plan.copies).into_vec();
                    copies.retain(|&(off, src, n)| {
                        match take_const(
                            &mut ops,
                            &mut unwind,
                            start,
                            &regs,
                            &reg_at,
                            &records,
                            src,
                            n,
                        ) {
                            Some(Op::Word { w, .. }) if n == 1 => {
                                if w as u8 != 0 {
                                    bytes.push((off, w as u8));
                                }
                                false
                            }
                            Some(Op::Word { w, .. }) => {
                                konst.push((off, W::new(w)));
                                false
                            }
                            Some(Op::Words { k, n: wn, .. }) => {
                                for i in 0..wn {
                                    konst.push((off + 8 * i, pool[(k + i) as usize]));
                                }
                                false
                            }
                            _ => true,
                        }
                    });
                    (plan.copies, plan.bytes, plan.words) =
                        (copies.into(), bytes.into(), konst.into());
                    // Each field from where the copy into its register
                    // came from (`r.f` given to a record).
                    let room = plan.room();
                    for c in plan.copies.iter_mut() {
                        if let Some(src) = forward_field(
                            &mut ops,
                            &mut unwind,
                            start,
                            &regs,
                            &reg_at,
                            &records,
                            c.1,
                            c.2,
                            room,
                        ) {
                            c.1 = src;
                        }
                    }
                    // A record read only by the record made just after,
                    // kept in place in its room: made there (`{ ok: yes,
                    // next: s, node: { kind: .. } }`), not copied, when
                    // none of the values of either is read from there.
                    let mut moved_to = None;
                    if let RecordHow::InPlace = plan.how
                        && regs.uses[dst as usize] == 1
                        && let Some(&Inst::Record { dst: od, rec: orec }) = block.code.get(k + 1)
                    {
                        let outer = record_plan(tir, l, slots, od, orec);
                        let overlaps =
                            |(a, n): (u32, u32), (b, m): (u32, u32)| a < b + m && b < a + n;
                        if let RecordHow::InPlace = outer.how
                            && let Some(&(off, _, n)) =
                                outer.copies.iter().find(|&&(_, s, _)| s == plan.dst)
                            && n == plan.size
                            && off % 8 == 0
                        {
                            let room = (outer.dst + off, words(n as usize) as u32);
                            if plan.copies.iter().all(|&(_, s, m)| !overlaps((s, m), room))
                                && outer
                                    .copies
                                    .iter()
                                    .all(|&(o, s, m)| o == off || !overlaps((s, m), room))
                            {
                                moved_to = Some((plan.dst, room.0));
                                plan.dst = room.0;
                            }
                        }
                    }
                    // A field whose value the block worked out just before,
                    // read only here, written by that operation where the
                    // record keeps it (`{ at: s.at + 1, errors: e }`): when
                    // nothing after it fails (an unwind would find the
                    // record's place written early), writes or reads there.
                    let mut made = vec![];
                    if let RecordHow::InPlace = plan.how {
                        let overlaps =
                            |(a, n): (u32, u32), (b, m): (u32, u32)| a < b + m && b < a + n;
                        let once =
                            |at: u32| reg_at.get(&at).is_some_and(|&r| regs.uses[r as usize] == 1);
                        let written = |op: &Op| match *op {
                            Op::Record { plan } => Some(records[plan as usize].room()),
                            _ => frame_writes(op),
                        };
                        let mut i = 0;
                        while i < plan.copies.len() {
                            let (off, src, n) = plan.copies[i];
                            let room = (plan.dst + off, n);
                            let lo = (start as usize).max(ops.len().saturating_sub(FORWARD_REACH));
                            // Or a pointer copied and counted just after (and
                            // maybe the original let go of: moved out of a
                            // record), read only here: the count taken where
                            // the record keeps it.
                            let moved = |j: usize| {
                                matches!(
                                    (ops[j], ops.get(j + 1)),
                                    (Op::Copy8 { dst, src: s0 }, Some(&Op::DupBlock { src: d }))
                                        if dst == d && s0 != dst
                                ) && reg_at
                                    .get(&src)
                                    .is_some_and(|&r| regs.uses[r as usize] == 2)
                            };
                            let at = (n % 8 == 0 && off % 8 == 0)
                                .then(|| {
                                    (lo..ops.len())
                                        .rev()
                                        .find(|&j| writes(&ops[j]) == Some((src, n)))
                                })
                                .flatten()
                                .filter(|&j| once(src) || moved(j))
                                .filter(|_| {
                                    plan.copies
                                        .iter()
                                        .all(|&(o, s, m)| o == off || !overlaps((s, m), room))
                                });
                            if let Some(j) = at
                                && let Some(op) = retarget(ops[j], room.0)
                                && ops[j + 1..].iter().all(|o| {
                                    !may_fail(o)
                                        && written(o).is_some_and(|w| {
                                            !overlaps(w, room) && !overlaps(w, (src, n))
                                        })
                                        && frame_reads(o, &records).is_some_and(|rs| {
                                            rs.iter().all(|&r| !overlaps(r, room))
                                        })
                                })
                            {
                                if !once(src) {
                                    ops[j + 1] = Op::DupBlock { src: room.0 };
                                }
                                ops[j] = op;
                                let mut copies = std::mem::take(&mut plan.copies).into_vec();
                                copies.remove(i);
                                plan.copies = copies.into();
                                made.push((off, n));
                                continue;
                            }
                            i += 1;
                        }
                    }
                    // A field given the record kept in place made just
                    // before in its room (below): made already.
                    // When that record was made just before, its plan is
                    // taken into this one (one operation), but where one of
                    // its values is read from this one's room.
                    if !placed.is_empty() {
                        let overlaps =
                            |(a, n): (u32, u32), (b, m): (u32, u32)| a < b + m && b < a + n;
                        let whole = plan.room();
                        let mut taken: Option<RecordPlan> = None;
                        let mut copies = std::mem::take(&mut plan.copies).into_vec();
                        copies.retain(|&(off, src, n)| match placed.get(&src) {
                            Some(&to) if to == plan.dst + off => {
                                match ops.last() {
                                    Some(&Op::Record { plan: q })
                                        if taken.is_none()
                                            && ops.len() > start as usize
                                            && records[q as usize].dst == to
                                            && records[q as usize]
                                                .copies
                                                .iter()
                                                .all(|&(_, s, m)| !overlaps((s, m), whole)) =>
                                    {
                                        let inner = &records[q as usize];
                                        taken = Some(RecordPlan {
                                            dst: off,
                                            how: inner.how,
                                            size: inner.size,
                                            copies: inner.copies.clone(),
                                            bytes: inner.bytes.clone(),
                                            words: inner.words.clone(),
                                            zero: Box::default(),
                                            made: inner.made,
                                            made_at: inner.made_at.clone(),
                                        });
                                        ops.pop();
                                        unwind.pop();
                                    }
                                    _ => made.push((off, n)),
                                }
                                false
                            }
                            _ => true,
                        });
                        if let Some(inner) = taken {
                            let off = inner.dst;
                            copies.extend(inner.copies.iter().map(|&(o, s, n)| (off + o, s, n)));
                            let mut bytes = std::mem::take(&mut plan.bytes).into_vec();
                            bytes.extend(inner.bytes.iter().map(|&(o, b)| (off + o, b)));
                            plan.bytes = bytes.into();
                            let mut words = std::mem::take(&mut plan.words).into_vec();
                            words.extend(inner.words.iter().map(|&(o, w)| (off + o, w)));
                            plan.words = words.into();
                            made.extend(inner.made_at.iter().map(|&(o, n)| (off + o, n)));
                            if inner.made {
                                made.push((0, 0));
                            }
                        }
                        plan.copies = copies.into();
                    }
                    if let Some((from, to)) = moved_to {
                        placed.insert(from, to);
                        made.push((0, 0));
                    }
                    plan.finish(&made);
                    // A record kept in place all made where it is already:
                    // nothing to do.
                    if let (RecordHow::InPlace, [], [], [], [], false) = (
                        plan.how,
                        &*plan.copies,
                        &*plan.zero,
                        &*plan.bytes,
                        &*plan.words,
                        made.is_empty(),
                    ) {
                        k += 1;
                        continue;
                    }
                    // A record kept in place whose fields are all copied
                    // from one run of the frame: a copy.
                    if let (RecordHow::InPlace, [(0, src, n)], [], [], []) = (
                        plan.how,
                        &*plan.copies,
                        &*plan.zero,
                        &*plan.bytes,
                        &*plan.words,
                    ) && *n == plan.size
                        && n % 8 == 0
                        && !plan.made
                    {
                        push(&mut ops, &mut unwind, copy_op(plan.dst, *src, *n as usize));
                        k += 1;
                        continue;
                    }
                    records.push(plan);
                    push(
                        &mut ops,
                        &mut unwind,
                        Op::Record {
                            plan: (records.len() - 1) as u32,
                        },
                    );
                }
                // The operations of `dyn` values (most of a flow that runs
                // with every value `dyn`, spec/typed.md §6.74): run
                // without `t_inst`, and whole numbers and yes/no made and
                // read at once.
                Inst::Dyn { .. } => {
                    insts.push(*i);
                    let i = (insts.len() - 1) as u32;
                    push(&mut ops, &mut unwind, Op::Dyn { i });
                }
                Inst::ToDyn { dst, src } => match l.get(ty(src)).kind {
                    Kind::Integer => push(
                        &mut ops,
                        &mut unwind,
                        Op::ToDynInt {
                            dst: at(dst),
                            src: at(src),
                        },
                    ),
                    Kind::YesNo => push(
                        &mut ops,
                        &mut unwind,
                        Op::ToDynBool {
                            dst: at(dst),
                            src: at(src),
                        },
                    ),
                    _ => slow(&mut ops, &mut unwind),
                },
                Inst::FromDyn {
                    dst: dst_reg,
                    src,
                    why,
                } if !matches!(why, Why::Input(_))
                    && matches!(l.get(ty(dst_reg)).kind, Kind::Integer | Kind::YesNo) =>
                {
                    let dst = dst_reg;
                    insts.push(*i);
                    let i = (insts.len() - 1) as u32;
                    let (dst, src) = (at(dst), at(src));
                    let op = match l.get(ty(dst_reg)).kind {
                        Kind::Integer => Op::FromDynInt { dst, src, i },
                        _ => Op::FromDynBool { dst, src, i },
                    };
                    push(&mut ops, &mut unwind, op);
                }
                _ => slow(&mut ops, &mut unwind),
            }
            k += 1;
        }
        let op = match block.end {
            // To the next block: on into it.
            Term::Jmp(t) if t as usize == bi + 1 => continue,
            Term::Jmp(t) => Op::Jmp { to: t },
            Term::Br { cond, t, f } => {
                // The comparison into the condition just before: one
                // operation; the condition is not written when only the
                // branch reads it.
                let only = regs.uses[cond as usize] == 1;
                let inside = ops.len() > starts[bi] as usize;
                let made = match (ops.last(), block.code.last()) {
                    (_, _) if !inside => None,
                    (
                        Some(
                            &Op::ICmp {
                                dst, a: oa, b: ob, ..
                            }
                            | &Op::ICmpX {
                                dst, a: oa, b: ob, ..
                            },
                        ),
                        Some(&Inst::ICmp {
                            op, exact, a, b, ..
                        }),
                    ) if dst == at(cond) && only => {
                        ops.pop();
                        unwind.pop();
                        // (The operands' offsets are the operation's: a copy
                        // before it may have been read in place.)
                        let int32 =
                            |r: Reg| regs.int[r as usize].and_then(|k| i32::try_from(k).ok());
                        let konst =
                            int32(b)
                                .filter(|_| ob == at(b))
                                .map(|k| (op, oa, b, k))
                                .or(int32(a)
                                    .filter(|_| oa == at(a))
                                    .map(|k| (swapped(op), ob, a, k)));
                        Some(match konst {
                            Some((op, x, kr, k)) => {
                                unconst(&mut ops, &mut unwind, starts[bi], &regs, kr, at(kr));
                                Op::BrICmpK { op, a: x, k, t, f }
                            }
                            None => Op::BrICmp {
                                op,
                                exact,
                                a: oa,
                                b: ob,
                                t,
                                f,
                            },
                        })
                    }
                    (
                        Some(
                            &Op::IsNull { dst, src }
                            | &Op::IsNoText { dst, src }
                            | &Op::IsWord { dst, src, .. },
                        ),
                        _,
                    ) if dst == at(cond) && only => {
                        let w = match ops.last() {
                            Some(Op::IsNoText { .. }) => 1,
                            Some(&Op::IsWord { w, .. }) => w,
                            _ => 0,
                        };
                        ops.pop();
                        unwind.pop();
                        Some(Op::BrWord { src, w, t, f })
                    }
                    (Some(&Op::IsByte { dst, src, b }), _) if dst == at(cond) && only => {
                        ops.pop();
                        unwind.pop();
                        Some(Op::BrByte { src, b, t, f })
                    }
                    (Some(&Op::IsVariant { dst, src, o }), _) if dst == at(cond) && only => {
                        ops.pop();
                        unwind.pop();
                        Some(Op::BrVariant { src, o, t, f })
                    }
                    (Some(&Op::Not { dst, a }), _) if dst == at(cond) && only => {
                        ops.pop();
                        unwind.pop();
                        Some(Op::Br {
                            cond: a,
                            t: f,
                            f: t,
                        })
                    }
                    (Some(&Op::TextEq { dst, a, b, ne }), _) if dst == at(cond) && only => {
                        ops.pop();
                        unwind.pop();
                        Some(Op::BrTextEq {
                            a,
                            b,
                            ne,
                            konst: false,
                            t,
                            f,
                        })
                    }
                    (Some(&Op::TextEqK { dst, a, k, ne }), _) if dst == at(cond) && only => {
                        ops.pop();
                        unwind.pop();
                        Some(Op::BrTextEq {
                            a,
                            b: k,
                            ne,
                            konst: true,
                            t,
                            f,
                        })
                    }
                    (
                        Some(&Op::CharTest {
                            dst,
                            t: x,
                            f: which,
                        }),
                        _,
                    ) if dst == at(cond) && only => {
                        ops.pop();
                        unwind.pop();
                        Some(Op::BrCharTest {
                            x,
                            f: which,
                            t,
                            no: f,
                        })
                    }
                    _ => None,
                };
                made.unwrap_or(Op::Br {
                    cond: at(cond),
                    t,
                    f,
                })
            }
            Term::Switch { src, table } => match &l.get(ty(src)).kind {
                Kind::Text => match text_switch(&tir.switches[table as usize], table) {
                    Some(s) => {
                        texts.push(s);
                        Op::SwitchText {
                            src: at(src),
                            sw: (texts.len() - 1) as u32,
                            base: 0,
                        }
                    }
                    None => Op::Switch {
                        src,
                        table,
                        base: 0,
                    },
                },
                kind @ (Kind::Choice { .. } | Kind::Variant(_)) => {
                    let sw = &tir.switches[table as usize];
                    let options: Option<Vec<(u32, BlockId)>> = sw
                        .cases
                        .iter()
                        .map(|(c, b)| match c {
                            crate::runtime::tir::Case::Option(o) => Some((*o, *b)),
                            _ => None,
                        })
                        .collect();
                    match options {
                        Some(options) if !options.is_empty() => {
                            // Block numbers for now (places below); of an
                            // option written twice, the first.
                            let n = options
                                .iter()
                                .map(|(o, _)| *o as usize + 1)
                                .max()
                                .unwrap_or(0);
                            let mut tab = vec![sw.default; n + 1];
                            for &(o, b) in options.iter().rev() {
                                tab[o as usize] = b;
                            }
                            jumps.push(tab.into());
                            Op::SwitchOption {
                                src: at(src),
                                tab: (jumps.len() - 1) as u32,
                                // In place, the option word is a choice's.
                                variant: matches!(kind, Kind::Variant(v) if !v.in_place),
                            }
                        }
                        _ => Op::Switch {
                            src,
                            table,
                            base: 0,
                        },
                    }
                }
                _ => Op::Switch {
                    src,
                    table,
                    base: 0,
                },
            },
            Term::Ret { src } | Term::Yield { src } => Op::Ret {
                src,
                at: at(src),
                size: size(src) as u32,
                yields: matches!(block.end, Term::Yield { .. }),
            },
            Term::Stop { .. } | Term::Fail { .. } | Term::NoMatch { .. } => {
                Op::End { b: bi as u32 }
            }
        };
        let op = forward(&mut ops, &mut unwind, starts[bi], &regs, &reg_at, op);
        ops.push(op);
        unwind.push(0);
    }
    // A jump to an operation that branches, returns or jumps: that
    // operation in its place (the test of a loop at its end).
    for i in 0..ops.len() {
        for _ in 0..4 {
            let Op::Jmp { to } = ops[i] else { break };
            let there = ops[starts[to as usize] as usize];
            match there {
                Op::Jmp { .. }
                | Op::Br { .. }
                | Op::BrICmp { .. }
                | Op::BrICmpK { .. }
                | Op::BrTextEq { .. }
                | Op::BrCharTest { .. }
                | Op::BrWord { .. }
                | Op::BrByte { .. }
                | Op::BrVariant { .. }
                | Op::SwitchOption { .. }
                | Op::SwitchText { .. }
                | Op::Ret { .. } => ops[i] = there,
                _ => break,
            }
        }
    }
    // A jump to a block of a few operations that ends with one that jumps,
    // branches or returns: the block's operations in its place.
    {
        let ends = |op: &Op| {
            matches!(
                op,
                Op::Jmp { .. }
                    | Op::Br { .. }
                    | Op::BrICmp { .. }
                    | Op::BrICmpK { .. }
                    | Op::BrTextEq { .. }
                    | Op::BrCharTest { .. }
                    | Op::BrWord { .. }
                    | Op::BrByte { .. }
                    | Op::BrVariant { .. }
                    | Op::SwitchOption { .. }
                    | Op::SwitchText { .. }
                    | Op::Switch { .. }
                    | Op::Ret { .. }
                    | Op::End { .. }
            )
        };
        let range = |b: usize| {
            let end = starts.get(b + 1).map_or(ops.len(), |&e| e as usize);
            starts[b] as usize..end
        };
        let (mut new_ops, mut new_unwind) = (Vec::with_capacity(ops.len()), vec![]);
        let mut new_starts = vec![0u32; starts.len()];
        // A `Push` of the record kept in place the operation just before
        // in the block made (`With`, `Record`), read nowhere else: the
        // record made in the list's room ([`Op::WithPush`]).
        let made_in = |last: Option<&Op>, op: &Op| -> Option<Op> {
            let &Op::Push {
                list,
                val,
                ty,
                once: true,
                ..
            } = op
            else {
                return None;
            };
            match last {
                Some(&Op::With { plan })
                    if withs[plan as usize].dst == val && !withs[plan as usize].boxed =>
                {
                    Some(Op::WithPush { plan, list, ty })
                }
                Some(&Op::Record { plan })
                    if records[plan as usize].dst == val
                        && !records[plan as usize].made
                        && matches!(
                            records[plan as usize].how,
                            RecordHow::InPlace | RecordHow::InPlaceVariant { .. }
                        ) =>
                {
                    Some(Op::RecordPush { plan, list, ty })
                }
                _ => None,
            }
        };
        for (b, start) in new_starts.iter_mut().enumerate() {
            *start = new_ops.len() as u32;
            let emit = |new_ops: &mut Vec<Op>, new_unwind: &mut Vec<u32>, p: usize| {
                let last = new_ops
                    .len()
                    .checked_sub(1)
                    .filter(|&k| k >= *start as usize);
                if let Some(op) = made_in(last.map(|k| &new_ops[k]), &ops[p]) {
                    // It fails (it does not) where the record's operation
                    // does.
                    *new_ops.last_mut().expect("the record's operation") = op;
                    return;
                }
                new_ops.push(ops[p]);
                new_unwind.push(unwind[p]);
            };
            // The block's operations, with the short blocks it jumps to in
            // place of the jumps (a branch on a yes/no, or a switch on a
            // choice, the block just wrote a constant to, as a flow put in
            // place that gives one does, is a jump too).
            let mut queue: std::collections::VecDeque<usize> = range(b).collect();
            let mut inlined = 0;
            loop {
                let Some(p) = queue.pop_front() else {
                    // A block that goes on into the next one, a short one:
                    // that block's operations here too.
                    let on = new_ops.len() == *start as usize
                        || !ends(new_ops.last().expect("an operation"));
                    let r = if on && b + 1 < starts.len() {
                        range(b + 1)
                    } else {
                        0..0
                    };
                    if inlined < 4 && (1..=SHORT_BLOCK).contains(&r.len()) && ends(&ops[r.end - 1])
                    {
                        inlined += 1;
                        queue.extend(r);
                        continue;
                    }
                    break;
                };
                let to = match ops[p] {
                    Op::Jmp { to } => Some(to),
                    Op::Br { cond, t, f } => const_word(&new_ops[*start as usize..], cond, 1)
                        .map(|c| if c as u8 != 0 { t } else { f }),
                    Op::SwitchOption {
                        src,
                        tab,
                        variant: false,
                    } => const_word(&new_ops[*start as usize..], src, 8)
                        .filter(|w| w & 1 == 1)
                        .map(|w| {
                            let tab = &jumps[tab as usize];
                            tab[((w >> 1) as usize).min(tab.len() - 1)]
                        }),
                    _ => None,
                };
                if let Some(to) = to {
                    let r = range(to as usize);
                    if inlined < 4 && (1..=SHORT_BLOCK).contains(&r.len()) && ends(&ops[r.end - 1])
                    {
                        inlined += 1;
                        for q in r.rev() {
                            queue.push_front(q);
                        }
                        continue;
                    }
                    if !matches!(ops[p], Op::Jmp { .. }) {
                        new_ops.push(Op::Jmp { to });
                        new_unwind.push(0);
                        continue;
                    }
                }
                emit(&mut new_ops, &mut new_unwind, p);
            }
        }
        (ops, unwind, starts) = (new_ops, new_unwind, new_starts);
    }
    // Integer operations and their branch, in pairs: `IAndK` then a
    // branch on what it gave, `IMulK` then `IAddK` of what it gave (each
    // read nowhere else, and failing, if at all, with one unwind).
    {
        let once = |at: u32| reg_at.get(&at).is_some_and(|&r| regs.uses[r as usize] == 1);
        let (mut new_ops, mut new_unwind): (Vec<Op>, Vec<u32>) =
            (Vec::with_capacity(ops.len()), Vec::with_capacity(ops.len()));
        let mut new_starts = vec![0u32; starts.len()];
        for (b, start) in new_starts.iter_mut().enumerate() {
            *start = new_ops.len() as u32;
            let end = starts.get(b + 1).map_or(ops.len(), |&e| e as usize);
            for p in starts[b] as usize..end {
                let last = (new_ops.len() > *start as usize).then(|| new_ops[new_ops.len() - 1]);
                // A count of a pointer taken by its copy and given back by
                // the original just after (a value moved out of a record):
                // neither.
                let before =
                    (new_ops.len() >= *start as usize + 2).then(|| new_ops[new_ops.len() - 2]);
                let moved = match (before, last, ops[p]) {
                    (
                        Some(Op::Copy8 { dst, src }),
                        Some(Op::DupBlock { src: d }),
                        Op::DropBlock { src: s, .. },
                    )
                    | (
                        Some(Op::Copy24 { dst, src }),
                        Some(Op::DupText { src: d }),
                        Op::DropText { src: s },
                    ) => d == dst && s == src && dst != src,
                    _ => false,
                };
                if moved {
                    new_ops.pop();
                    new_unwind.pop();
                    continue;
                }
                // Values written to the frame just before a `Ret` that
                // does not give them: nothing reads them (the frame is
                // let go).
                if let Op::Ret {
                    at: ra,
                    size: rs,
                    yields: false,
                    ..
                } = ops[p]
                {
                    let given = (ra, words(rs as usize) as u32);
                    while new_ops.len() > *start as usize {
                        let last = new_ops[new_ops.len() - 1];
                        if let Op::Word2 { d1, d2, .. } = last
                            && [d1, d2]
                                .iter()
                                .all(|&d| d + 8 <= given.0 || given.0 + given.1 <= d)
                        {
                            new_ops.pop();
                            new_unwind.pop();
                            continue;
                        }
                        let w = match last {
                            Op::Word { .. }
                            | Op::Words { .. }
                            | Op::EmptyList { .. }
                            | Op::Copy8 { .. }
                            | Op::Copy16 { .. }
                            | Op::Copy24 { .. }
                            | Op::CopyN { .. } => writes(&last).expect("a write"),
                            _ => break,
                        };
                        if w.0 < given.0 + given.1 && given.0 < w.0 + w.1 {
                            break;
                        }
                        new_ops.pop();
                        new_unwind.pop();
                    }
                }
                // A `Deep` before the copies of integers and constants
                // just before it (nothing to drop in them if it fails), so
                // that they meet the operations after it (the lane without
                // `Deep`s has them next to each other).
                if let Op::Deep { .. } = ops[p] {
                    let plain = |at: u32| {
                        reg_at.get(&at).is_some_and(|&r| {
                            l.get(slots[r as usize].ty).pointers.is_empty()
                                && slots[r as usize].size <= 8
                        })
                    };
                    let mut moved = vec![];
                    while new_ops.len() > *start as usize {
                        match new_ops[new_ops.len() - 1] {
                            Op::Copy8 { dst, .. } | Op::Word { dst, .. } if plain(dst) => {
                                moved.push((new_ops.pop().expect("an op"), new_unwind.pop()));
                            }
                            _ => break,
                        }
                    }
                    new_ops.push(ops[p]);
                    new_unwind.push(unwind[p]);
                    for (op, u) in moved.into_iter().rev() {
                        new_ops.push(op);
                        new_unwind.push(u.expect("its unwind"));
                    }
                    continue;
                }
                // A count of a block's address taken by its copy just made
                // (and not given back just after, above): one operation.
                if let (Some(Op::Copy8 { dst, src }), Op::DupBlock { src: d }) = (last, ops[p])
                    && d == dst
                    && !matches!(ops.get(p + 1), Some(&Op::DropBlock { src: s, .. }) if p + 1 < end && s == src)
                {
                    *new_ops.last_mut().expect("the copy") = Op::CopyDupBlock { dst, src };
                    continue;
                }
                let fused = match (last, ops[p]) {
                    (
                        Some(Op::IAndK { dst, a, m }),
                        Op::BrICmpK {
                            op: op @ (CmpOp::Eq | CmpOp::Ne),
                            a: x,
                            k,
                            t,
                            f,
                        },
                    ) if x == dst && once(dst) && u32::try_from(m).is_ok() => Some(Op::BrAndK {
                        a,
                        m: m as u32,
                        k,
                        eq: op == CmpOp::Eq,
                        t,
                        f,
                    }),
                    (
                        Some(Op::Index {
                            dst,
                            list,
                            at,
                            size: 24,
                        }),
                        Op::BrTextEq {
                            a,
                            b,
                            ne,
                            konst: true,
                            t,
                            f,
                        },
                    ) if a == dst && once(dst) && list != dst && at != dst => {
                        Some(Op::BrIndexTextEqK {
                            list,
                            at,
                            k: b,
                            ne,
                            t,
                            f,
                        })
                    }
                    // A constant added to a list, its register read
                    // nowhere else: added from the constants.
                    (
                        Some(Op::Words { dst, k, n }),
                        Op::Push {
                            list,
                            val,
                            size,
                            ty,
                            ..
                        },
                    ) if val == dst && once(dst) && size == n * 8 && list != dst => {
                        Some(Op::PushK { list, k, size, ty })
                    }
                    (
                        Some(Op::Word { dst, w }),
                        Op::Push {
                            list,
                            val,
                            size,
                            ty,
                            ..
                        },
                    ) if val == dst && once(dst) && size <= 8 && list != dst => {
                        pool.push(W::new(w));
                        Some(Op::PushK {
                            list,
                            k: (pool.len() - 1) as u32,
                            size,
                            ty,
                        })
                    }
                    // A copy of an integer compared just after (`peek`'s
                    // place, put in place).
                    (
                        Some(Op::Copy8 { dst, src }),
                        Op::BrICmp {
                            op,
                            exact,
                            a,
                            b,
                            t,
                            f,
                        },
                    ) if a == dst && b != dst && src != dst && !exact => Some(Op::CopyBrICmp {
                        op,
                        exact,
                        dst,
                        a: src,
                        b,
                        t,
                        f,
                    }),
                    // `rem(x + y, m)`, `rem(x * y, m)`, the sum or product
                    // read nowhere else.
                    (
                        Some(Op::IAdd { dst, a, b } | Op::IMul { dst, a, b }),
                        Op::IRemK { dst: d, a: x, k },
                    ) if x == dst && once(dst) => Some(Op::IArithRemK {
                        mul: matches!(last, Some(Op::IMul { .. })),
                        dst: d,
                        a,
                        b,
                        k,
                    }),
                    // Two small constants in a row.
                    (Some(Op::Word { dst: d1, w: w1 }), Op::Word { dst: d2, w: w2 })
                        if u32::try_from(w1).is_ok()
                            && u32::try_from(w2).is_ok()
                            && !matches!(ops.get(p + 1), Some(&Op::Push { val, .. }) if p + 1 < end && val == d2) =>
                    {
                        Some(Op::Word2 {
                            d1,
                            d2,
                            w1: w1 as u32,
                            w2: w2 as u32,
                        })
                    }
                    (Some(Op::Record { plan: a }), Op::Record { plan: b }) => {
                        Some(Op::Record2 { a, b })
                    }
                    (Some(Op::DropBlock { src, ty }), Op::Br { cond, t, f }) if cond != src => {
                        Some(Op::DropBlockBr {
                            src,
                            ty,
                            cond,
                            t,
                            f,
                        })
                    }
                    // An integer worked out, then a word copied (and
                    // counted) that does not read it.
                    (
                        Some(Op::IAddK { dst, a, k }),
                        Op::Copy8 { dst: d2, src: s2 } | Op::CopyDupBlock { dst: d2, src: s2 },
                    ) if s2 != dst && d2 != a => Some(Op::IAddKCopy {
                        dup: matches!(ops[p], Op::CopyDupBlock { .. }),
                        dst,
                        a,
                        k,
                        d2,
                        s2,
                    }),
                    // Two texts let go of in a row.
                    (Some(Op::DropText { src: a }), Op::DropText { src: b }) => {
                        Some(Op::DropText2 { a, b })
                    }
                    // `x + dx`, `y + dy` of words next to each other.
                    (Some(Op::IAdd { dst, a, b }), Op::IAdd { dst: d, a: x, b: y })
                        if d == dst + 8
                            && x == a + 8
                            && y == b + 8
                            && new_unwind.last() == Some(&unwind[p]) =>
                    {
                        Some(Op::IAdd2 { dst, a, b })
                    }
                    (Some(Op::IMulK { dst, a, k: m }), Op::IAddK { dst: d, a: x, k: c })
                        if x == dst
                            && once(dst)
                            && i32::try_from(m).is_ok()
                            && new_unwind.last() == Some(&unwind[p]) =>
                    {
                        Some(Op::IMulAddK {
                            dst: d,
                            a,
                            m: m as i32,
                            c,
                        })
                    }
                    _ => None,
                };
                match fused {
                    Some(op) => {
                        *new_ops.last_mut().expect("the first of the pair") = op;
                        // A constant added fails (if at all) where the
                        // `Push` does (the constant's never fails).
                        if let Op::PushK { .. } = op {
                            *new_unwind.last_mut().expect("its unwind") = unwind[p];
                        }
                    }
                    None => {
                        new_ops.push(ops[p]);
                        new_unwind.push(unwind[p]);
                    }
                }
                // Constants added to lists in a row: one operation.
                let n = new_ops.len();
                if n >= *start as usize + 2
                    && let Op::PushK { list, k, size, ty } = new_ops[n - 1]
                {
                    let one = ConstPush { list, k, size, ty };
                    let run = match new_ops[n - 2] {
                        Op::PushK { list, k, size, ty } => {
                            pushes.push(ConstPush { list, k, size, ty });
                            Some(((pushes.len() - 1) as u32, 1))
                        }
                        Op::PushKs { at, n: m } if (at + m) as usize == pushes.len() => {
                            Some((at, m))
                        }
                        _ => None,
                    };
                    if let Some((at, m)) = run {
                        pushes.push(one);
                        new_ops.pop();
                        new_unwind.pop();
                        new_ops[n - 2] = Op::PushKs { at, n: m + 1 };
                    }
                }
            }
        }
        (ops, unwind, starts) = (new_ops, new_unwind, new_starts);
    }
    // Two branches on one integer against a bound below and one above, the
    // second the whole block the first goes to when it does not take its
    // own way (`x < 0 or x > n`), or when it does (`x >= 0 and x <= n`):
    // one test of a range.
    for p in 0..ops.len() {
        if let Op::BrICmpK { op, a, k, t, f } = ops[p]
            && let Some(op) = range_of(op, a, k, t, f, |b| ops[starts[b as usize] as usize])
        {
            ops[p] = op;
        }
    }
    // The test of a loop over a list's items whose body starts with the
    // item read and the place counted: the three in one operation.
    for p in 0..ops.len() {
        let Op::BrICmp {
            op: CmpOp::Lt,
            exact: true,
            a: i,
            b: n,
            t,
            f,
        } = ops[p]
        else {
            continue;
        };
        let s = starts[t as usize] as usize;
        if let (
            Some(&Op::ItemAt { dst, at, size, .. }),
            Some(&Op::IAddK {
                dst: i2,
                a: i3,
                k: 1,
            }),
        ) = (ops.get(s), ops.get(s + 1))
            && at == i
            && i2 == i
            && i3 == i
            && n != i
            && s + 1
                < starts
                    .get(t as usize + 1)
                    .map_or(ops.len(), |&e| e as usize)
            && (i + 8 <= dst || dst + size <= i)
        {
            ops[p] = Op::BrItemAt { i, n, t, f };
        }
    }
    // A branch to a block that starts with a `Tick`: the tick made in the
    // branch (it fails, if at all, as the `Tick` does).
    for p in 0..ops.len() {
        if let Op::BrICmpK { op, a, k, t, f } = ops[p]
            && let Some(&Op::Tick { counter, .. }) = ops.get(starts[t as usize] as usize)
        {
            ops[p] = Op::BrICmpKTick {
                op,
                a,
                k,
                t,
                f,
                counter,
            };
            unwind[p] = unwind[starts[t as usize] as usize];
        }
        if let Op::Jmp { to } = ops[p]
            && let Some(&Op::Tick { counter, .. }) = ops.get(starts[to as usize] as usize)
        {
            ops[p] = Op::JmpTick { to, counter };
            unwind[p] = unwind[starts[to as usize] as usize];
        }
        if let Op::Br { cond, t, f } = ops[p]
            && let Some(&Op::Tick { counter, .. }) = ops.get(starts[t as usize] as usize)
        {
            ops[p] = Op::BrTick {
                cond,
                t,
                f,
                counter,
            };
            unwind[p] = unwind[starts[t as usize] as usize];
        }
    }
    // A jump into a loop whose counter the block just started (`repeat
    // while`, entered): the counter started at one round, and the few
    // operations of the loop's first block after its `Tick` in place of
    // the jump.
    {
        let ends = |op: &Op| {
            matches!(
                op,
                Op::Jmp { .. }
                    | Op::Br { .. }
                    | Op::BrICmp { .. }
                    | Op::CopyBrICmp { .. }
                    | Op::BrICmpK { .. }
                    | Op::BrTextEq { .. }
                    | Op::BrIndexTextEqK { .. }
                    | Op::BrWord { .. }
                    | Op::BrByte { .. }
                    | Op::Ret { .. }
            )
        };
        let end = |b: usize| starts.get(b + 1).map_or(ops.len(), |&e| e as usize);
        let (mut new_ops, mut new_unwind): (Vec<Op>, Vec<u32>) =
            (Vec::with_capacity(ops.len()), Vec::with_capacity(ops.len()));
        let mut new_starts = vec![0u32; starts.len()];
        for (b, start) in new_starts.iter_mut().enumerate() {
            *start = new_ops.len() as u32;
            for p in starts[b] as usize..end(b) {
                if let Op::JmpTick { to, counter } = ops[p]
                    && new_ops.len() > *start as usize
                {
                    let (s, e) = (starts[to as usize] as usize + 1, end(to as usize));
                    let fits = (1..=2).contains(&(e - s)) && ends(&ops[e - 1]);
                    // The round the block just started the counter at.
                    let at = match new_ops.last() {
                        Some(&Op::Word { dst, w }) if dst == counter => Some(w),
                        Some(&Op::Word2 { d2, w2, .. }) if d2 == counter => Some(u64::from(w2)),
                        Some(&Op::Word2 { d1, w1, .. }) if d1 == counter => Some(u64::from(w1)),
                        _ => None,
                    }
                    .filter(|&c| c < u64::from(u32::MAX) && c < tir.max_repeat);
                    if fits && at.is_some() {
                        match new_ops.last_mut() {
                            Some(Op::Word { w, .. }) => *w += 1,
                            Some(Op::Word2 { d2, w2, .. }) if *d2 == counter => *w2 += 1,
                            Some(Op::Word2 { w1, .. }) => *w1 += 1,
                            _ => unreachable!("the counter's constant"),
                        }
                        for q in s..e {
                            new_ops.push(ops[q]);
                            new_unwind.push(unwind[q]);
                        }
                        continue;
                    }
                }
                new_ops.push(ops[p]);
                new_unwind.push(unwind[p]);
            }
        }
        (ops, unwind, starts) = (new_ops, new_unwind, new_starts);
    }
    // The step of a loop over integers: one operation (block numbers for
    // now; places below).
    for p in 0..ops.len() {
        let Op::BrICmp {
            op: CmpOp::Eq,
            exact: true,
            a: i,
            b: n,
            t: exit,
            f: step,
        } = ops[p]
        else {
            continue;
        };
        let s = starts[step as usize] as usize;
        let (
            Some(&Op::IAddK { dst, a, k }),
            Some(&Op::BrICmp {
                op: CmpOp::Le,
                exact: true,
                a: i2,
                b: n2,
                t: body,
                f: exit2,
            }),
        ) = (ops.get(s), ops.get(s + 1))
        else {
            continue;
        };
        if dst == i && a == i && i2 == i && n2 == n && exit2 == exit && k > 0 && n != i {
            ops[p] = Op::ForStep {
                i,
                n,
                k,
                body,
                exit,
            };
            // It fails where the `IAddK` does.
            unwind[p] = unwind[s];
        }
    }
    // A branch whose two ways each start with one integer operation that
    // writes the same register, then go on alike (the same operations, to
    // the end of each block): both operations worked out and one kept,
    // with no jump the processor must guess (`if rem(x, 2) is 0: set x to
    // div(x, 2) else: set x to 3 * x + 1`, the two ways ending alike once
    // the short block after them is taken into each).
    let mut selects: Vec<Select> = vec![];
    {
        let n = ops.len();
        let end = |b: u32| starts.get(b as usize + 1).map_or(n, |&e| e as usize);
        for p in 0..ops.len() {
            let (test, t, f) = match ops[p] {
                Op::BrAndK { a, m, k, eq, t, f } => (
                    Test::AndK {
                        a,
                        m: i64::from(m),
                        k: i64::from(k),
                        eq,
                    },
                    t,
                    f,
                ),
                Op::BrICmpK { op, a, k, t, f } => (
                    Test::CmpK {
                        op,
                        a,
                        k: i64::from(k),
                    },
                    t,
                    f,
                ),
                Op::Br { cond, t, f } => (Test::Byte { cond }, t, f),
                _ => continue,
            };
            if t == f {
                continue;
            }
            let (st, sf) = (starts[t as usize] as usize, starts[f as usize] as usize);
            let (et, ef) = (end(t), end(f));
            if et - st < 2 || et - st != ef - sf {
                continue;
            }
            let (Some((dx, x)), Some((dy, y))) = (arith(&ops[st]), arith(&ops[sf])) else {
                continue;
            };
            if dx != dy
                || ops[st + 1..et] != ops[sf + 1..ef]
                || unwind[st + 1..et] != unwind[sf + 1..ef]
            {
                continue;
            }
            selects.push(Select {
                test,
                dst: dx,
                arms: [x, y],
            });
            ops[p] = Op::Select {
                sel: (selects.len() - 1) as u32,
                t,
                f,
            };
        }
    }
    // A second lane of the same blocks without their `Deep`s, which a frame
    // runs when none of them can fail there (`Code::start`): the depth does
    // not change while a frame runs (a call gives it back), so a `Deep`
    // that passes once passes every time.
    let blocks = starts.len();
    let (lane, njumps) = (ops.len(), jumps.len());
    let deep = ops
        .iter()
        .filter_map(|op| match *op {
            Op::Deep { more } => Some(more),
            _ => None,
        })
        .max();
    if deep.is_some() {
        let range = |b: usize| {
            let end = starts.get(b + 1).map_or(lane, |&e| e as usize);
            starts[b] as usize..end
        };
        let mut second = vec![0u32; blocks];
        for (b, start) in second.iter_mut().enumerate() {
            *start = ops.len() as u32;
            for p in range(b) {
                let mut op = ops[p];
                match &mut op {
                    Op::Deep { .. } => continue,
                    Op::SwitchOption { tab, .. } => *tab += njumps as u32,
                    Op::Switch { base, .. } | Op::SwitchText { base, .. } => *base = blocks as u32,
                    _ => {}
                }
                ops.push(op);
                unwind.push(unwind[p]);
            }
        }
        jumps.extend_from_within(..);
        starts.extend(second);
    }
    // Jumps go to the places of their blocks (in their lane).
    for (n, tab) in jumps.iter_mut().enumerate() {
        let base = if n < njumps { 0 } else { blocks };
        for b in tab.iter_mut() {
            *b = starts[base + *b as usize];
        }
    }
    for (p, op) in ops.iter_mut().enumerate() {
        let starts = &starts[if p < lane { 0 } else { blocks }..];
        match op {
            Op::Jmp { to } | Op::JmpTick { to, .. } => *to = starts[*to as usize],
            Op::Br { t, f, .. }
            | Op::ForStep {
                body: t, exit: f, ..
            }
            | Op::BrICmp { t, f, .. }
            | Op::CopyBrICmp { t, f, .. }
            | Op::BrICmpK { t, f, .. }
            | Op::BrICmpKTick { t, f, .. }
            | Op::BrIRangeK { t, f, .. }
            | Op::BrTick { t, f, .. }
            | Op::BrIndexTextEqK { t, f, .. }
            | Op::BrItemAt { t, f, .. }
            | Op::BrAndK { t, f, .. }
            | Op::BrTextEq { t, f, .. }
            | Op::BrWord { t, f, .. }
            | Op::BrByte { t, f, .. }
            | Op::BrVariant { t, f, .. }
            | Op::BrCharTest { t, no: f, .. }
            | Op::DropBlockBr { t, f, .. }
            | Op::Select { t, f, .. } => {
                *t = starts[*t as usize];
                *f = starts[*f as usize];
            }
            _ => {}
        }
    }
    let plans = tir
        .calls
        .iter()
        .zip(callee_inputs)
        .enumerate()
        .map(|(n, (c, callee))| {
            let dst = tir
                .blocks
                .iter()
                .flat_map(|b| b.code.iter())
                .find_map(|i| match *i {
                    Inst::Call { dst, call } if call as usize == n => Some(dst),
                    _ => None,
                })
                .unwrap_or(0);
            CallPlan {
                flow: callee.flow,
                out: at(dst),
                args: c
                    .args
                    .iter()
                    .zip(callee.inputs.iter())
                    .map(|(&r, to)| (at(r), to.at, words(to.size as usize) as u32))
                    .collect(),
                more: c.more,
            }
        })
        .collect();
    Code {
        ops: ops.into(),
        unwind: unwind.into(),
        starts: starts.into(),
        blocks: blocks as u32,
        deep,
        lane: lane as u32,
        zero: zero.into(),
        insts: insts.into(),
        pool: pool.into(),
        plans,
        records: records.into(),
        texts: texts.into(),
        withs: withs
            .into_iter()
            .map(|mut w| {
                w.finish();
                w
            })
            .collect(),
        jumps: jumps.into(),
        selects: selects.into(),
        pushes: pushes.into(),
    }
}

/// The plan of `Inst::Record` `rec` of `tir`, made at register `dst`: what
/// `Runtime::t_record` works out from the layouts at each record it makes.
fn record_plan(tir: &Tir, l: &Layouts, slots: &[Slot], dst: Reg, rec: u32) -> RecordPlan {
    let info = &tir.records[rec as usize];
    let ty = slots[dst as usize].ty;
    let (body, how) = match (&l.get(ty).kind, info.option) {
        (Kind::Record { body, boxed: false }, _) => (body, RecordHow::InPlace),
        (Kind::Record { body, boxed: true }, _) => (body, RecordHow::Boxed),
        (Kind::Variant(v), Some(o)) if v.in_place => (
            &v.options[o as usize].body,
            RecordHow::InPlaceVariant {
                w: v.option_word(o),
            },
        ),
        (Kind::Variant(v), Some(o)) => {
            let ob = &v.options[o as usize].body;
            let how = match ob.fields.is_empty() && l.option_block(ty, o as usize).is_some() {
                true => RecordHow::Fixed { ty, o },
                false => RecordHow::Variant { o: u64::from(o) },
            };
            (ob, how)
        }
        _ => unreachable!("a record"),
    };
    let mut copies = vec![];
    let mut bytes: Vec<(u32, u8)> = vec![];
    for (f, v) in body.fields.iter().zip(info.values.iter()) {
        match v {
            Some(r) => {
                let s = &slots[*r as usize];
                copies.push((f.offset as u32, s.at, s.size));
            }
            None => {
                // `missing` written on zeroes, as the body starts: only the
                // bytes it sets are kept.
                let size = l.get(f.ty).size;
                let mut room = vec![W::new(0); size.div_ceil(8)];
                // SAFETY: zeroed room for a value of the type.
                unsafe { l.missing_at(f.ty, room.as_mut_ptr() as *mut u8) };
                // SAFETY: the `size` bytes just written.
                let written =
                    unsafe { std::slice::from_raw_parts(room.as_ptr() as *const u8, size) };
                for (i, &b) in written.iter().enumerate() {
                    if b != 0 {
                        bytes.push(((f.offset + i) as u32, b));
                    }
                }
                let bit = f.bit.expect("optional");
                let at = (body.absent + bit as usize / 8) as u32;
                match bytes.iter_mut().find(|(o, _)| *o == at) {
                    Some((_, b)) => *b |= 1 << (bit % 8),
                    None => bytes.push((at, 1 << (bit % 8))),
                }
            }
        }
    }
    RecordPlan {
        dst: slots[dst as usize].at,
        how,
        size: body.size as u32,
        copies: copies.into(),
        bytes: bytes.into(),
        words: Box::default(),
        zero: Box::default(),
        made: false,
        made_at: Box::default(),
    }
}

impl RecordPlan {
    /// The bytes of the frame making the record writes (offset and
    /// length): its body kept in place, or the address of its block.
    fn room(&self) -> (u32, u32) {
        match self.how {
            RecordHow::InPlace | RecordHow::InPlaceVariant { .. } => {
                (self.dst, words(self.size as usize) as u32)
            }
            _ => (self.dst, 8),
        }
    }

    /// The plan's copies, each field's, made as few as they can be, and
    /// what to zero before them (not the bytes of `made`, fields made in
    /// place already: offset and length).
    fn finish(&mut self, made: &[(u32, u32)]) {
        self.made = !made.is_empty();
        self.made_at = made.iter().copied().filter(|&(_, n)| n > 0).collect();
        let mut copies = std::mem::take(&mut self.copies).into_vec();
        // Copies next to each other in the body and in the frame made one, in
        // the body's order.
        copies.sort_unstable();
        let mut merged: Vec<(u32, u32, u32)> = Vec::with_capacity(copies.len());
        for (off, src, n) in copies {
            match merged.last_mut() {
                Some((o, s, m))
                    if *o + *m == off && *s + *m == src && *m % 8 == 0 && n % 8 == 0 =>
                {
                    *m += n
                }
                _ => merged.push((off, src, n)),
            }
        }
        // The words of the body no copy writes whole, zeroed first (the rest
        // the copies write).
        let size = self.size;
        let mut whole = vec![false; size.div_ceil(8) as usize];
        for &(off, _, n) in &merged {
            for w in off.div_ceil(8)..(off + n) / 8 {
                whole[w as usize] = true;
            }
        }
        for &(off, _) in self.words.iter() {
            whole[off as usize / 8] = true;
        }
        for &(off, n) in made {
            for w in off / 8..(off + n).div_ceil(8) {
                whole[w as usize] = true;
            }
        }
        // A word only constant bytes are written to (a yes/no given as
        // a constant, the bits of fields left out), nothing copied into
        // it: written whole, as a constant word, not zeroed first.
        let mut bytes = std::mem::take(&mut self.bytes).into_vec();
        let mut words = std::mem::take(&mut self.words).into_vec();
        for (w, done) in whole.iter_mut().enumerate() {
            let at = w as u32 * 8;
            // (A choice's option word, first, is written apart.)
            let option = matches!(
                self.how,
                RecordHow::Variant { .. } | RecordHow::InPlaceVariant { .. }
            );
            if *done
                || (option && at == 0)
                || at + 8 > size
                || merged
                    .iter()
                    .any(|&(off, _, n)| off < at + 8 && at < off + n)
                || made.iter().any(|&(off, n)| off < at + 8 && at < off + n)
                || !bytes.iter().any(|&(off, _)| off / 8 == at / 8)
            {
                continue;
            }
            let mut word = 0u64;
            bytes.retain(|&(off, b)| {
                if off / 8 != at / 8 {
                    return true;
                }
                word |= u64::from(b) << (8 * (off % 8));
                false
            });
            words.push((at, W::new(word)));
            *done = true;
        }
        self.bytes = bytes.into();
        self.words = words.into();
        let mut zero: Vec<(u32, u32)> = vec![];
        for (w, &done) in whole.iter().enumerate() {
            if done {
                continue;
            }
            let (at, end) = (w as u32 * 8, (w as u32 * 8 + 8).min(size));
            match zero.last_mut() {
                Some((o, n)) if *o + *n == at => *n = end - *o,
                _ => zero.push((at, end - at)),
            }
        }
        self.copies = merged.into();
        self.zero = zero.into();
    }
}

/// `op` writing what it writes at `d` instead: the operations that write
/// one register, of whole words, and do nothing else with its place.
fn retarget(op: Op, d: u32) -> Option<Op> {
    Some(match op {
        Op::Copy8 { src, .. } => Op::Copy8 { dst: d, src },
        Op::Copy16 { src, .. } => Op::Copy16 { dst: d, src },
        Op::Copy24 { src, .. } => Op::Copy24 { dst: d, src },
        Op::CopyN { src, size, .. } if size % 8 == 0 => Op::CopyN { dst: d, src, size },
        Op::Word { w, .. } => Op::Word { dst: d, w },
        Op::Words { k, n, .. } => Op::Words { dst: d, k, n },
        Op::IAdd { a, b, .. } => Op::IAdd { dst: d, a, b },
        Op::ISub { a, b, .. } => Op::ISub { dst: d, a, b },
        Op::IMul { a, b, .. } => Op::IMul { dst: d, a, b },
        Op::IAddK { a, k, .. } => Op::IAddK { dst: d, a, k },
        Op::ISubK { a, k, .. } => Op::ISubK { dst: d, a, k },
        Op::IMulK { a, k, .. } => Op::IMulK { dst: d, a, k },
        Op::IDivK { a, k, .. } => Op::IDivK { dst: d, a, k },
        Op::IRemK { a, k, .. } => Op::IRemK { dst: d, a, k },
        Op::IShrK { a, s, .. } => Op::IShrK { dst: d, a, s },
        Op::IAndK { a, m, .. } => Op::IAndK { dst: d, a, m },
        Op::IBits { a, b, op, .. } => Op::IBits { dst: d, a, b, op },
        Op::IMulAddK { a, m, c, .. } => Op::IMulAddK { dst: d, a, m, c },
        Op::CopyDupBlock { src, .. } => Op::CopyDupBlock { dst: d, src },
        Op::Boxed8 { src, off, .. } => Op::Boxed8 { dst: d, src, off },
        Op::Boxed24 { src, off, .. } => Op::Boxed24 { dst: d, src, off },
        Op::BoxedN { src, off, size, .. } if size % 8 == 0 => Op::BoxedN {
            dst: d,
            src,
            off,
            size,
        },
        Op::Index { list, at, size, .. } if size % 8 == 0 => Op::Index {
            dst: d,
            list,
            at,
            size,
        },
        _ => return None,
    })
}

/// Whether `op` may fail (conservatively: but for the operations known
/// not to).
fn may_fail(op: &Op) -> bool {
    !matches!(
        op,
        Op::Copy8 { .. }
            | Op::Copy16 { .. }
            | Op::Copy24 { .. }
            | Op::CopyN { .. }
            | Op::Word { .. }
            | Op::Words { .. }
            | Op::EmptyList { .. }
            | Op::DupBlock { .. }
            | Op::DupText { .. }
            | Op::DropText { .. }
            | Op::DropText2 { .. }
            | Op::DropBlock { .. }
            | Op::CopyDupBlock { .. }
            | Op::Record { .. }
    )
}

/// The bytes of the frame `op` reads, at most (offset and length; an
/// operand whose size is not known here counted as 24 bytes, the largest
/// [`reads_mut`] names), for the operations [`may_fail`] says do not fail
/// and those [`reads_mut`] knows; `None` for the others.
fn frame_reads(op: &Op, records: &[RecordPlan]) -> Option<Vec<(u32, u32)>> {
    Some(match *op {
        Op::Copy8 { src, .. } | Op::CopyDupBlock { src, .. } => vec![(src, 8)],
        Op::Copy16 { src, .. } => vec![(src, 16)],
        Op::Copy24 { src, .. } => vec![(src, 24)],
        Op::CopyN { src, size, .. } => vec![(src, size)],
        Op::Word { .. } | Op::Words { .. } | Op::EmptyList { .. } => vec![],
        Op::DupBlock { src } | Op::DropBlock { src, .. } => vec![(src, 8)],
        Op::DupText { src } | Op::DropText { src } => vec![(src, 24)],
        Op::Record { plan } => records[plan as usize]
            .copies
            .iter()
            .map(|&(_, s, n)| (s, n))
            .collect(),
        _ => {
            let mut out = vec![];
            let mut probe = *op;
            if !reads_mut(&mut probe, &mut |at| out.push((*at, 24))) {
                return None;
            }
            out
        }
    })
}

/// The bytes of a frame to zero when it is made: the registers that some
/// path reads, drops or unwinds before it writes them (a variable that may
/// have no value yet, its presence flag). Zeroes are, for every layout, a
/// value that dropping frees nothing for (spec/typed.md §3.10), and `no`.
pub(super) fn zeroed(tir: &Tir, slots: &[Slot]) -> Box<[(u32, u32)]> {
    let n = tir.regs.len();
    let nb = tir.blocks.len();
    // A set of registers, a bit each.
    let nw = n.div_ceil(64).max(1);
    let has = |set: &[u64], r: Reg| set[r as usize / 64] >> (r % 64) & 1 == 1;
    let put = |set: &mut [u64], r: Reg| set[r as usize / 64] |= 1 << (r % 64);
    // What is surely written where each block starts (`reached` false: not
    // reached yet); the start writes the inputs.
    let mut entry = vec![0u64; nb * nw];
    let mut reached = vec![false; nb];
    for &r in &tir.inputs {
        put(&mut entry[..nw], r);
    }
    reached[0] = true;
    // Merges `cur` into what block `e` starts with: whether it changed.
    let merge = |entry: &mut [u64], reached: &mut [bool], e: usize, cur: &[u64]| -> bool {
        let have = &mut entry[e * nw..(e + 1) * nw];
        if !std::mem::replace(&mut reached[e], true) {
            have.copy_from_slice(cur);
            return true;
        }
        let mut changed = false;
        for (h, c) in have.iter_mut().zip(cur) {
            let new = *h & *c;
            changed |= new != *h;
            *h = new;
        }
        changed
    };
    // Runs block `b` from what it starts with: what it ends with in `cur`,
    // the blocks it reaches merged; with `need`, the registers read before
    // they are surely written marked there.
    let mut cur = vec![0u64; nw];
    let run = |b: usize,
               entry: &mut [u64],
               reached: &mut [bool],
               cur: &mut Vec<u64>,
               mut need: Option<&mut Vec<bool>>,
               todo: &mut Vec<usize>| {
        cur.copy_from_slice(&entry[b * nw..(b + 1) * nw]);
        let block = &tir.blocks[b];
        let mut note = |cur: &[u64], r: Reg| {
            if let Some(need) = need.as_deref_mut()
                && !has(cur, r)
            {
                need[r as usize] = true;
            }
        };
        for (k, i) in block.code.iter().enumerate() {
            let u = block.unwind.get(k).copied().unwrap_or(0);
            for p in tir.unwinds[u as usize].iter() {
                note(cur, p.reg);
            }
            let mut def = None;
            tir.defs_uses(i, &mut |r| note(cur, r), &mut |r| def = Some(r));
            if let Inst::Together { t } = *i {
                for &(res, e) in tir.togethers[t as usize].iter() {
                    if merge(entry, reached, e as usize, cur) {
                        todo.push(e as usize);
                    }
                    put(cur, res);
                }
            }
            if let Some(d) = def {
                put(cur, d);
            }
        }
        tir.term_uses(&block.end, &mut |r| note(cur, r));
        let mut to = |s: BlockId| {
            if merge(entry, reached, s as usize, cur) {
                todo.push(s as usize);
            }
        };
        match block.end {
            Term::Jmp(t) => to(t),
            Term::Br { t, f, .. } => {
                to(t);
                to(f);
            }
            Term::Switch { table, .. } => {
                let s = &tir.switches[table as usize];
                for &(_, b) in s.cases.iter() {
                    to(b);
                }
                to(s.default);
            }
            _ => {}
        }
    };
    // To a fixed point (the greatest: what is written on every path), then
    // once more over every block reached to find what is needed.
    let mut todo: Vec<usize> = (0..nb).rev().collect();
    let mut queued = vec![true; nb];
    let mut found = vec![];
    while let Some(b) = todo.pop() {
        queued[b] = false;
        if !reached[b] {
            continue;
        }
        found.clear();
        run(b, &mut entry, &mut reached, &mut cur, None, &mut found);
        for &s in found.iter().rev() {
            if !std::mem::replace(&mut queued[s], true) {
                todo.push(s);
            }
        }
    }
    let mut need = vec![false; n];
    for b in 0..nb {
        if reached[b] {
            found.clear();
            run(
                b,
                &mut entry,
                &mut reached,
                &mut cur,
                Some(&mut need),
                &mut found,
            );
            debug_assert!(found.is_empty(), "a fixed point");
        }
    }
    let mut ranges: Vec<(u32, u32)> = vec![];
    for (r, s) in slots.iter().enumerate() {
        if !need[r] || s.size == 0 {
            continue;
        }
        let (from, to) = (s.at, s.at + words(s.size as usize) as u32);
        match ranges.last_mut() {
            Some((_, end)) if *end == from => *end = to,
            _ => ranges.push((from, to)),
        }
    }
    ranges.into()
}

#[cfg(test)]
pub(super) fn zeroed_before(tir: &Tir, slots: &[Slot]) -> Box<[(u32, u32)]> {
    let n = tir.regs.len();
    let nb = tir.blocks.len();
    // What is surely written where each block starts (`None`: not reached
    // yet); the start writes the inputs.
    let mut entry: Vec<Option<Vec<bool>>> = vec![None; nb];
    let mut start = vec![false; n];
    for &r in &tir.inputs {
        start[r as usize] = true;
    }
    entry[0] = Some(start);
    let mut need = vec![false; n];
    let merge = |slot: &mut Option<Vec<bool>>, cur: &[bool]| -> bool {
        match slot {
            None => {
                *slot = Some(cur.to_vec());
                true
            }
            Some(have) => {
                let mut changed = false;
                for (h, c) in have.iter_mut().zip(cur) {
                    if *h && !*c {
                        *h = false;
                        changed = true;
                    }
                }
                changed
            }
        }
    };
    // To a fixed point, then once more to find what is needed.
    let mut last = false;
    loop {
        let mut changed = false;
        for b in 0..nb {
            let Some(mut cur) = entry[b].clone() else {
                continue;
            };
            let block = &tir.blocks[b];
            for (k, i) in block.code.iter().enumerate() {
                let u = block.unwind.get(k).copied().unwrap_or(0);
                for p in tir.unwinds[u as usize].iter() {
                    if last && !cur[p.reg as usize] {
                        need[p.reg as usize] = true;
                    }
                }
                let mut uses = vec![];
                let mut defs = vec![];
                tir.defs_uses(i, &mut |r| uses.push(r), &mut |r| defs.push(r));
                for r in uses {
                    if last && !cur[r as usize] {
                        need[r as usize] = true;
                    }
                }
                if let Inst::Together { t } = *i {
                    for &(res, e) in tir.togethers[t as usize].iter() {
                        changed |= merge(&mut entry[e as usize], &cur);
                        cur[res as usize] = true;
                    }
                }
                for d in defs {
                    cur[d as usize] = true;
                }
            }
            tir.term_uses(&block.end, &mut |r| {
                if last && !cur[r as usize] {
                    need[r as usize] = true;
                }
            });
            let succs: Vec<BlockId> = match block.end {
                Term::Jmp(t) => vec![t],
                Term::Br { t, f, .. } => vec![t, f],
                Term::Switch { table, .. } => {
                    let s = &tir.switches[table as usize];
                    s.cases.iter().map(|(_, b)| *b).chain([s.default]).collect()
                }
                _ => vec![],
            };
            for s in succs {
                changed |= merge(&mut entry[s as usize], &cur);
            }
        }
        if last {
            break;
        }
        if !changed {
            last = true;
        }
    }
    let mut ranges: Vec<(u32, u32)> = vec![];
    for (r, s) in slots.iter().enumerate() {
        if !need[r] || s.size == 0 {
            continue;
        }
        let (from, to) = (s.at, s.at + words(s.size as usize) as u32);
        match ranges.last_mut() {
            Some((_, end)) if *end == from => *end = to,
            _ => ranges.push((from, to)),
        }
    }
    ranges.into()
}
