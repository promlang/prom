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
    let mut starts = vec![0u32; tir.blocks.len()];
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
            let push = |ops: &mut Vec<Op>, unwind: &mut Vec<u32>, op: Op| {
                // A copy of nothing is no operation.
                if let Op::Jmp { to: u32::MAX } = op {
                    return;
                }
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
                    let (dst, a, b) = (at(dst), at(a), at(b));
                    let op = match op {
                        IntOp::Add => Op::IAdd { dst, a, b },
                        IntOp::Sub => Op::ISub { dst, a, b },
                        _ => Op::IMul { dst, a, b },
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
                Inst::Eq { dst, a, b, ne } if matches!(l.get(ty(a)).kind, Kind::Text) => push(
                    &mut ops,
                    &mut unwind,
                    Op::TextEq {
                        dst: at(dst),
                        a: at(a),
                        b: at(b),
                        ne,
                    },
                ),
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
                _ => slow(&mut ops, &mut unwind),
            }
            k += 1;
        }
        let op = match block.end {
            // To the next block: on into it.
            Term::Jmp(t) if t as usize == bi + 1 => continue,
            Term::Jmp(t) => Op::Jmp { to: t },
            Term::Br { cond, t, f } => {
                // `ICmp` into the condition just before: one operation.
                let last = match ops.last() {
                    Some(&Op::ICmp { op, dst, a, b }) => Some((op, false, dst, a, b)),
                    Some(&Op::ICmpX { op, dst, a, b }) => Some((op, true, dst, a, b)),
                    _ => None,
                };
                match last {
                    Some((op, exact, dst, a, b))
                        if dst == at(cond) && ops.len() > starts[bi] as usize =>
                    {
                        ops.pop();
                        unwind.pop();
                        Op::BrICmp {
                            op,
                            exact,
                            dst,
                            a,
                            b,
                            t,
                            f,
                        }
                    }
                    _ => Op::Br {
                        cond: at(cond),
                        t,
                        f,
                    },
                }
            }
            Term::Switch { src, table } => Op::Switch { src, table },
            Term::Ret { src } | Term::Yield { src } => Op::Ret { src },
            Term::Stop { .. } | Term::Fail { .. } | Term::NoMatch { .. } => {
                Op::End { b: bi as u32 }
            }
        };
        ops.push(op);
        unwind.push(0);
    }
    // Jumps go to the places of their blocks.
    for op in ops.iter_mut() {
        match op {
            Op::Jmp { to } => *to = starts[*to as usize],
            Op::Br { t, f, .. } | Op::BrICmp { t, f, .. } => {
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
    }
}

/// The bytes of a frame to zero when it is made: the registers that some
/// path reads, drops or unwinds before it writes them (a variable that may
/// have no value yet, its presence flag). Zeroes are, for every layout, a
/// value that dropping frees nothing for (spec/typed.md §3.10), and `no`.
pub(super) fn zeroed(tir: &Tir, slots: &[Slot]) -> Box<[(u32, u32)]> {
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
