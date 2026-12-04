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
#[derive(Clone, Copy, Debug)]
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
    /// `ICmp` (or, with `exact`, `ICmpX`) then `Br` on it (the yes/no is
    /// still written).
    BrICmp {
        op: CmpOp,
        exact: bool,
        dst: u32,
        a: u32,
        b: u32,
        t: u32,
        f: u32,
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
    /// `BrICmp` of `a` and a constant `k`, its yes/no read by the branch
    /// only (so not written).
    BrICmpK {
        op: CmpOp,
        exact: bool,
        a: u32,
        k: i32,
        t: u32,
        f: u32,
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
    Drop {
        src: u32,
        ty: TypeId,
    },
    /// `Call` number `call` of the flow ([`Code::calls`]).
    Call {
        call: u32,
    },
    /// Fails when flows run each other as deep as they may (`Inst::Deep`).
    Deep,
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
    /// `Inst::Record` by plan `plan` of [`Code::records`].
    Record {
        plan: u32,
    },
    /// Instruction `i` of [`Code::insts`], run by `t_inst`.
    Slow {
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
    /// `Switch` on register `src` with table `table`.
    Switch {
        src: Reg,
        table: u32,
    },
    /// `Switch` on the text at `src` by [`Code::texts`] `sw`.
    SwitchText {
        src: u32,
        sw: u32,
    },
    /// `Ret` or `Yield` of register `src`.
    Ret {
        src: Reg,
    },
    /// `Stop`, `Fail` and `NoMatch`: the TIR terminator of block `b`.
    End {
        b: u32,
    },
}

/// A `Call` made ready: the flow run, and where each value given goes.
pub(super) struct CallPlan {
    pub callee: u32,
    /// The register the result goes to.
    pub dst: Reg,
    /// For each value given: its offset in the caller's frame, its offset
    /// in the callee's, its size.
    pub args: Box<[(u32, u32, u32)]>,
}

/// A flow's operations.
#[derive(Default)]
pub(super) struct Code {
    pub ops: Box<[Op]>,
    /// For each operation that may fail, its unwind ([`Tir::unwinds`]).
    pub unwind: Box<[u32]>,
    /// Where each block starts in `ops`.
    pub starts: Box<[u32]>,
    /// The instructions [`Op::Slow`] runs.
    pub insts: Box<[Inst]>,
    pub pool: Box<[W]>,
    /// Each `Call`'s plan, by its number in the TIR.
    pub plans: Box<[CallPlan]>,
    /// The plans [`Op::Record`] runs.
    pub records: Box<[RecordPlan]>,
    /// The switches on texts [`Op::SwitchText`] runs.
    pub texts: Box<[TextSwitch]>,
}

/// A switch on a text with more than a few cases, made ready: the cases
/// found by a binary search rather than compared one by one.
pub(super) struct TextSwitch {
    /// The cases of at most `value::INLINE` bytes, by the two words of
    /// the text kept in place (`Text::short_words`), sorted; of cases
    /// written twice, the first.
    pub short: Box<[([u64; 2], BlockId)]>,
    /// The longer cases, in order: their places in the switch's cases.
    pub long: Box<[u32]>,
    /// The switch of the TIR (for the longer cases' texts).
    pub table: u32,
    pub default: BlockId,
}

/// The switches on texts with more cases than this are made a
/// [`TextSwitch`].
const TEXT_SWITCH_CASES: usize = 4;

fn text_switch(s: &crate::runtime::tir::SwitchInfo, table: u32) -> Option<TextSwitch> {
    use crate::runtime::tir::Case;
    if s.cases.len() <= TEXT_SWITCH_CASES {
        return None;
    }
    let mut short: Vec<([u64; 2], BlockId)> = vec![];
    let mut long = vec![];
    for (i, (c, b)) in s.cases.iter().enumerate() {
        let Case::Text(t) = c else { return None };
        match t.short_words() {
            Some(w) => {
                if !short.iter().any(|(x, _)| *x == w) {
                    short.push((w, *b));
                }
            }
            None => long.push(i as u32),
        }
    }
    short.sort_unstable_by_key(|(w, _)| *w);
    Some(TextSwitch {
        short: short.into(),
        long: long.into(),
        table,
        default: s.default,
    })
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

/// What the operations made of a flow's TIR need to know of its registers
/// to fuse operations: how many times each is read, and the constant a
/// register written only once, by a constant, always holds.
struct Regs {
    /// How many instructions and terminators read each register, and
    /// unwinds name it.
    uses: Vec<u32>,
    /// The integer of a register of type `integer` written once, by a
    /// constant that fits 32 bits.
    int: Vec<Option<i32>>,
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
        for b in &tir.blocks {
            for i in &b.code {
                tir.defs_uses(i, &mut |r| uses[r as usize] += 1, &mut |r| {
                    defs[r as usize] += 1
                });
                if let Inst::Const { dst, k } = *i {
                    konst[dst as usize] = Some(k);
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
                (Konst::Int(v), Kind::Integer) => int[r] = i32::try_from(*v).ok(),
                (Konst::Text(_), Kind::Text) => text[r] = Some(k),
                _ => {}
            }
        }
        Regs { uses, int, text }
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

/// `op` reading in place what the operation just made in the block (which
/// starts at `start`) copied, when that copy is all that operation does and
/// nothing else reads what it wrote (a field of a record kept in place, a
/// variable read once): the copy taken back.
fn forward(
    ops: &mut Vec<Op>,
    unwind: &mut Vec<u32>,
    start: u32,
    regs: &Regs,
    reg_at: &HashMap<u32, Reg>,
    mut op: Op,
) -> Op {
    if ops.len() <= start as usize {
        return op;
    }
    let (dst, src) = match ops.last() {
        Some(&Op::Copy8 { dst, src } | &Op::Copy16 { dst, src } | &Op::Copy24 { dst, src }) => {
            (dst, src)
        }
        _ => return op,
    };
    if !reg_at
        .get(&dst)
        .is_some_and(|&r| regs.uses[r as usize] == 1)
    {
        return op;
    }
    let mut found = false;
    if !reads_mut(&mut op, &mut |at| {
        if *at == dst {
            *at = src;
            found = true;
        }
    }) || !found
    {
        return op;
    }
    ops.pop();
    unwind.pop();
    op
}

/// Calls `f` on each offset `op` only reads; `false` for an operation
/// that may do more with an operand (give it away, keep it, drop it).
fn reads_mut(op: &mut Op, f: &mut impl FnMut(&mut u32)) -> bool {
    match op {
        Op::IAdd { a, b, .. }
        | Op::ISub { a, b, .. }
        | Op::IMul { a, b, .. }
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
        Op::ItemAt { list, at, .. } | Op::Index { list, at, .. } => {
            f(list);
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

/// Makes the code of `tir`, whose callees are `callees` (their TIR, by
/// call), over `l`.
pub(super) fn decode(
    tir: &Tir,
    l: &Layouts,
    slots: &[Slot],
    callee_inputs: &[(u32, Vec<Slot>)],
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
    let mut starts = vec![0u32; tir.blocks.len()];
    let regs = Regs::of(tir, l);
    // The register at each offset of the frame (those that take room).
    let reg_at: HashMap<u32, Reg> = slots
        .iter()
        .enumerate()
        .filter(|(_, s)| s.size > 0)
        .map(|(r, s)| (s.at, r as Reg))
        .collect();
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
                        push(
                            &mut ops,
                            &mut unwind,
                            copy_op(at(dst), at(src) + f.offset as u32, n),
                        );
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
                Inst::Int { op, dst, a, b } if op != IntOp::Div && op != IntOp::Rem => {
                    // Of a constant: the constant in the operation.
                    let konst = match op {
                        IntOp::Add => regs.int[b as usize]
                            .map(|k| (a, b, k))
                            .or(regs.int[a as usize].map(|k| (b, a, k))),
                        IntOp::Sub => regs.int[b as usize].map(|k| (a, b, k)),
                        _ => None,
                    };
                    if let Some((x, kr, k)) = konst {
                        unconst(&mut ops, &mut unwind, starts[bi], &regs, kr, at(kr));
                        let (dst, a) = (at(dst), at(x));
                        let op = match op {
                            IntOp::Add => Op::IAddK { dst, a, k },
                            _ => Op::ISubK { dst, a, k },
                        };
                        push(&mut ops, &mut unwind, op);
                    } else {
                        let (dst, a, b) = (at(dst), at(a), at(b));
                        let op = match op {
                            IntOp::Add => Op::IAdd { dst, a, b },
                            IntOp::Sub => Op::ISub { dst, a, b },
                            _ => Op::IMul { dst, a, b },
                        };
                        push(&mut ops, &mut unwind, op);
                    }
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
                    let op = match l.get(ty(src)).kind {
                        Kind::Variant(_) => Op::IsVariant {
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
                    let op = match (&*l.get(t).pointers, dup) {
                        ([], _) => None,
                        ([Ptr::Block(0, _)], true) => Some(Op::DupBlock { src: s }),
                        ([Ptr::Block(0, bt)], false) => Some(Op::DropBlock { src: s, ty: *bt }),
                        ([Ptr::Text(0)], true) => Some(Op::DupText { src: s }),
                        ([Ptr::Text(0)], false) => Some(Op::DropText { src: s }),
                        (_, true) => Some(Op::Dup { src: s, ty: t }),
                        (_, false) => Some(Op::Drop { src: s, ty: t }),
                    };
                    if let Some(op) = op {
                        push(&mut ops, &mut unwind, op);
                    }
                }
                Inst::Call { call, .. } => push(&mut ops, &mut unwind, Op::Call { call }),
                Inst::Deep => push(&mut ops, &mut unwind, Op::Deep),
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
                Inst::Record { dst, rec } => {
                    records.push(record_plan(tir, l, slots, dst, rec));
                    push(
                        &mut ops,
                        &mut unwind,
                        Op::Record {
                            plan: (records.len() - 1) as u32,
                        },
                    );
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
                    ) if dst == at(cond) => {
                        ops.pop();
                        unwind.pop();
                        // (The operands' offsets are the operation's: a copy
                        // before it may have been read in place.)
                        let konst = regs.int[b as usize]
                            .filter(|_| ob == at(b))
                            .map(|k| (op, oa, b, k))
                            .or(regs.int[a as usize]
                                .filter(|_| oa == at(a))
                                .map(|k| (swapped(op), ob, a, k)));
                        Some(match konst {
                            Some((op, x, kr, k)) if only => {
                                unconst(&mut ops, &mut unwind, starts[bi], &regs, kr, at(kr));
                                Op::BrICmpK {
                                    op,
                                    exact,
                                    a: x,
                                    k,
                                    t,
                                    f,
                                }
                            }
                            _ => Op::BrICmp {
                                op,
                                exact,
                                dst,
                                a: oa,
                                b: ob,
                                t,
                                f,
                            },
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
                        }
                    }
                    None => Op::Switch { src, table },
                },
                _ => Op::Switch { src, table },
            },
            Term::Ret { src } | Term::Yield { src } => Op::Ret { src },
            Term::Stop { .. } | Term::Fail { .. } | Term::NoMatch { .. } => {
                Op::End { b: bi as u32 }
            }
        };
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
                | Op::Ret { .. } => ops[i] = there,
                _ => break,
            }
        }
    }
    // Jumps go to the places of their blocks.
    for op in ops.iter_mut() {
        match op {
            Op::Jmp { to } => *to = starts[*to as usize],
            Op::Br { t, f, .. }
            | Op::BrICmp { t, f, .. }
            | Op::BrICmpK { t, f, .. }
            | Op::BrTextEq { t, f, .. }
            | Op::BrCharTest { t, no: f, .. } => {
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
        .map(|(n, (c, (callee, inputs)))| {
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
                callee: *callee,
                dst,
                args: c
                    .args
                    .iter()
                    .zip(inputs.iter())
                    .map(|(&r, to)| (at(r), to.at, words(to.size as usize) as u32))
                    .collect(),
            }
        })
        .collect();
    Code {
        ops: ops.into(),
        unwind: unwind.into(),
        starts: starts.into(),
        insts: insts.into(),
        pool: pool.into(),
        plans,
        records: records.into(),
        texts: texts.into(),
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
    }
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
