//! Machine code from the TIR of one flow (spec/typed.md §6.2, §6.2.1).
//!
//! The flow's frame is the typed engine's: a block of words, each register
//! at the offset lowering gave it ([`super::super::Slot`]). Registers of one
//! word or one byte (integers, yes/no, choices, the addresses of blocks)
//! are kept in machine registers instead (Cranelift variables, made SSA by
//! `cranelift-frontend`): they are written to the frame only before a
//! function of the kernel reads them there (an instruction run by the typed
//! engine, an unwind), and read back from it after one writes them. So are
//! texts and records kept in place of up to 80 bytes, a variable for each 8
//! bytes, where most of what reads them is compiled here ([`held_in_words`],
//! spec/typed.md §6.18). Every other register is read and written in the
//! frame, at fixed offsets.
//!
//! The code holds no address of the process that made it: the flow's
//! constants that are not plain bytes, the flows it runs and the kernel are
//! all reached through the context and the flow's [`super::Env`], so it is
//! kept on disk (`.prom-cache/native/`) and written into executables
//! (`prom build`) as it is, without relocations.

use super::super::{Flow, Program, Slot};
use super::{
    CHUNK_BITS, CTX_ARENA, CTX_DEPTH, CTX_EMPTY_LIST, CTX_FAILED, CTX_KERNEL, CTX_STACK,
    ENV_CALLEES, ENV_CODE, ENV_INTERP, ENV_POOL, K, KERNEL_SIGS, Pool, STACK_CUR, fail, ptr,
};
use crate::runtime::MAX_DEPTH;
use crate::runtime::tir::{
    BlockId, Case, CmpOp, Conv, EXTRA, Inst, IntOp, KFn, Konst, Own, Reg, Term, Tir,
};
use crate::typed::layout::{Body, NUMBER_FRACTION, NUMBER_WHOLE};
use crate::typed::{Arena, Kind, Layouts, Niche, Ptr};
use crate::typed::{HEAD, LIST_CAP, LIST_ITEMS, LIST_LEN, VARIANT_FIELDS};
use crate::types::TypeId;
use crate::value::{TEXT_ASCII_AT, TEXT_BYTES_AT, TEXT_DATA_AT, TEXT_SIZE_AT, Text, Value};
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, AtomicRmwOp, Block, Function, InstBuilder, InstructionData, MemFlagsData, Opcode,
    SigRef, Signature, StackSlot, StackSlotData, StackSlotKind, Type, Value as V, types,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, Switch, Variable};
use std::collections::{HashMap, HashSet};

/// Makes again, where they are used, what Cranelift's optimizations
/// (already run on `func`) made once for a whole flow and would otherwise
/// be held in a register calls keep (spec/typed.md §6.29):
///
/// - **The addresses in the frame.** A frame on the machine's stack is a
///   slot of the function's own frame, its address one value (`stack_addr`)
///   for the whole flow, and so are the addresses of its registers made
///   from it (`iadd` of a constant): a load or a store takes the slot's
///   offset in its own address, but the address given to a call (the
///   kernel reads registers there) or kept is a value, merged by Cranelift
///   with every other use of it and placed before the first loop. Each such
///   use is given an address made right before it from the slot (one
///   addition to the stack pointer); what loads and stores took through an
///   addition is made from the slot too, so they take it in theirs.
/// - **Constants.** An integer constant an instruction uses, made in
///   another block or before a call of the instruction's block, is made
///   again in the block after the last call before the use. Cranelift
///   means to make a constant again in each block that uses it, but not
///   one it placed before a loop (merged with the hot paths' and held, in
///   cold blocks too: spec/typed.md §6.28), and never after a call in a
///   block. A use that takes it as an immediate costs nothing more.
///
/// Run after `Context::optimize` and before the code is lowered without
/// optimizing again (which would merge them back).
pub(crate) fn after_optimizing(func: &mut Function) {
    frame_addresses(func);
    local_constants(func);
}

/// The slot and offset of every value of `func` that is an address in a
/// slot: a `stack_addr`, or one plus a constant.
fn slot_addresses(func: &Function) -> HashMap<V, (StackSlot, i64)> {
    let mut at: HashMap<V, (StackSlot, i64)> = HashMap::new();
    loop {
        let before = at.len();
        for bl in func.layout.blocks() {
            for inst in func.layout.block_insts(bl) {
                let found = match func.dfg.insts[inst] {
                    InstructionData::StackAddr {
                        opcode: Opcode::StackAddr,
                        stack_slot,
                        offset,
                    } => Some((stack_slot, i64::from(i32::from(offset)))),
                    InstructionData::Binary {
                        opcode: Opcode::Iadd,
                        args,
                    } => {
                        let [a, b] = args.map(|v| func.dfg.resolve_aliases(v));
                        let base = at.get(&a).map(|&p| (p, b)).or(at.get(&b).map(|&p| (p, a)));
                        base.and_then(|((ss, o), k)| {
                            iconst_of(func, k).map(|(_, n)| (ss, o.wrapping_add(n)))
                        })
                    }
                    _ => None,
                };
                if let Some(p) = found {
                    at.insert(func.dfg.first_result(inst), p);
                }
            }
        }
        if at.len() == before {
            return at;
        }
    }
}

/// The type and value of `v` when an `iconst` of an integer type makes it.
fn iconst_of(func: &Function, v: V) -> Option<(Type, i64)> {
    let v = func.dfg.resolve_aliases(v);
    let def = func.dfg.value_def(v).inst()?;
    match func.dfg.insts[def] {
        InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } if func.dfg.value_type(v).is_int() => Some((func.dfg.value_type(v), imm.bits())),
        _ => None,
    }
}

/// See [`after_optimizing`]: each address in a slot used other than as a
/// load's or a store's address, by an instruction other than one making
/// another, is made right before its use from the slot.
fn frame_addresses(func: &mut Function) {
    let at = slot_addresses(func);
    if at.is_empty() {
        return;
    }
    let blocks: Vec<Block> = func.layout.blocks().collect();
    for bl in blocks {
        let insts: Vec<_> = func.layout.block_insts(bl).collect();
        for inst in insts {
            let results = func.dfg.inst_results(inst);
            if results.len() == 1 && at.contains_key(&results[0]) {
                // One made from another: unused once its uses are made anew.
                continue;
            }
            // The operand a load or a store takes as its address, which
            // takes a `stack_addr` in its own (not an addition).
            let address = match func.dfg.insts[inst] {
                InstructionData::Load { arg, .. } => Some(arg),
                InstructionData::Store { args, .. } => Some(args[1]),
                _ => None,
            };
            let mut again: HashMap<V, V> = HashMap::new();
            let values: Vec<V> = func.dfg.inst_values(inst).collect();
            for v in values {
                let r = func.dfg.resolve_aliases(v);
                let Some(&(ss, off)) = at.get(&r) else {
                    continue;
                };
                if again.contains_key(&v) {
                    continue;
                }
                let direct = matches!(
                    func.dfg
                        .value_def(r)
                        .inst()
                        .map(|d| func.dfg.insts[d].opcode()),
                    Some(Opcode::StackAddr)
                );
                if direct
                    && address == Some(v)
                    && func.dfg.inst_values(inst).filter(|&x| x == v).count() == 1
                {
                    continue;
                }
                let size = i64::from(func.sized_stack_slots[ss].size);
                if !(0..=size).contains(&off) {
                    continue;
                }
                let mut pos = FuncCursor::new(func).at_inst(inst);
                let x = pos.ins().stack_addr(I64, ss, off as i32);
                again.insert(v, x);
            }
            if !again.is_empty() {
                func.dfg
                    .map_inst_values(inst, |v| again.get(&v).copied().unwrap_or(v));
            }
        }
    }
    // The addresses no longer used (those the others were made from),
    // removed: nothing would lower them, but a reader of the function
    // would see them held.
    loop {
        let mut used: HashSet<V> = HashSet::new();
        for bl in func.layout.blocks() {
            for inst in func.layout.block_insts(bl) {
                used.extend(
                    func.dfg
                        .inst_values(inst)
                        .map(|v| func.dfg.resolve_aliases(v)),
                );
            }
        }
        let mut dead = vec![];
        for bl in func.layout.blocks() {
            for inst in func.layout.block_insts(bl) {
                let r = func.dfg.inst_results(inst);
                if r.len() == 1 && at.contains_key(&r[0]) && !used.contains(&r[0]) {
                    dead.push(inst);
                }
            }
        }
        if dead.is_empty() {
            return;
        }
        for inst in dead {
            func.layout.remove_inst(inst);
        }
    }
}

/// See [`after_optimizing`]: each integer constant an instruction uses,
/// made in another block or before a call of its own, is made again in
/// its block after the last call before it (once there for each value).
fn local_constants(func: &mut Function) {
    let blocks: Vec<Block> = func.layout.blocks().collect();
    let mut made: HashMap<(Type, i64), V> = HashMap::new();
    // The constants made in the block since its last call.
    let mut here: HashSet<V> = HashSet::new();
    for bl in blocks {
        made.clear();
        here.clear();
        let insts: Vec<_> = func.layout.block_insts(bl).collect();
        for inst in insts {
            let mut again: HashMap<V, V> = HashMap::new();
            let values: Vec<V> = func.dfg.inst_values(inst).collect();
            for v in values {
                let Some((ty, n)) = iconst_of(func, v) else {
                    continue;
                };
                let r = func.dfg.resolve_aliases(v);
                if here.contains(&r) || again.contains_key(&v) {
                    continue;
                }
                let x = match made.get(&(ty, n)) {
                    Some(&x) => x,
                    None => {
                        let mut pos = FuncCursor::new(func).at_inst(inst);
                        let x = pos.ins().iconst(ty, n);
                        made.insert((ty, n), x);
                        here.insert(x);
                        x
                    }
                };
                again.insert(v, x);
            }
            if !again.is_empty() {
                func.dfg
                    .map_inst_values(inst, |v| again.get(&v).copied().unwrap_or(v));
            }
            if func.dfg.insts[inst].opcode().is_call() {
                made.clear();
                here.clear();
            } else if func.dfg.insts[inst].opcode() == Opcode::Iconst {
                here.insert(func.dfg.first_result(inst));
            }
        }
    }
}

/// Memory generated code touches: frames, blocks, the context. Always
/// aligned to what is read, and valid.
fn mem() -> MemFlagsData {
    MemFlagsData::trusted()
}

const I64: Type = types::I64;
const I8: Type = types::I8;

/// The signature of a flow's code (spec/typed.md §6.20): `(ctx, env,
/// depth, out, args...) -> value`, `arity` words of arguments
/// ([`passes`]). A failure is told in the context ([`super::CTX_FAILED`]).
pub(crate) fn flow_signature(cc: CallConv, arity: usize) -> Signature {
    let mut s = Signature::new(cc);
    for _ in 0..4 + arity {
        s.params.push(AbiParam::new(I64));
    }
    s.returns.push(AbiParam::new(I64));
    s
}

/// The largest frame kept on the machine's stack, a slot of the function's
/// own frame (spec/typed.md §6.24): larger ones are made on the engine's
/// stack. With the depth limit, at most this many bytes a level.
pub(crate) const MACHINE_FRAME: usize = 4096;

/// The largest block made or freed in generated code (zeroed there store by
/// store): larger ones through the kernel.
const INLINE_BLOCK: usize = 128;

/// The most words of arguments a flow's code takes after its first four
/// (spec/typed.md §6.20): past them, inputs are given through an array of
/// their addresses ([`Pass::Over`]).
pub(crate) const MAX_ARGS: usize = 16;

/// How the value given for one input of a flow reaches its code.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Pass {
    /// A register of one word or one byte: in one argument (a byte
    /// zero-extended).
    Word,
    /// A text or a record kept in place of up to 80 bytes ([`in_words`]):
    /// its bytes in that many arguments, 8 each (the last one's bytes past
    /// the value's size not read).
    Words(u8),
    /// Anything else: the address of its bytes, which the flow copies.
    At,
    /// An input past [`MAX_ARGS`]: the address of its bytes is item `k` of
    /// an array whose address is the last argument.
    Over(u16),
}

/// How each input of `fl` is given to its code, and how many words of
/// arguments that takes (spec/typed.md §6.20). Only the inputs' types
/// decide, so a caller compiled apart from its callee agrees with it.
pub(crate) fn passes(l: &Layouts, fl: &Flow) -> (Vec<Pass>, usize) {
    let inputs = &fl.tir.inputs;
    let n = inputs.len();
    let over = n > MAX_ARGS;
    let direct = if over { MAX_ARGS - 1 } else { n };
    // Words left for inputs given in more than one.
    let mut spare = MAX_ARGS - direct - usize::from(over);
    let mut out = Vec::with_capacity(n);
    let mut arity = 0;
    for (k, &r) in inputs.iter().enumerate() {
        let s = fl.slots[r as usize];
        let p = if k >= direct {
            Pass::Over((k - direct) as u16)
        } else if s.size == 8 || s.size == 1 {
            Pass::Word
        } else {
            let words = (s.size as usize).div_ceil(8);
            if in_words(l, s.ty) && words - 1 <= spare && !by_address(l, s.ty) {
                spare -= words - 1;
                Pass::Words(words as u8)
            } else {
                Pass::At
            }
        };
        arity += match p {
            Pass::Words(w) => w as usize,
            Pass::Over(_) => 0,
            _ => 1,
        };
        out.push(p);
    }
    (out, arity + usize::from(over))
}

/// Whether a value of type `t`, which fits in machine words, is given to a
/// flow by its address all the same (spec/typed.md §6.34): a record of four
/// words or more, which a flow mostly reads a field or two of, or hands on
/// to the flows it runs. Only the type decides (see [`passes`]).
fn by_address(l: &Layouts, t: TypeId) -> bool {
    let lay = l.get(t);
    matches!(lay.kind, Kind::Record { boxed: false, .. }) && lay.size >= 32
}

/// For each register of `fl`, whether it is an input given by its address
/// ([`Pass::At`]) that the flow reads where it is, not copied to its
/// frame: borrowed and never written. The caller does not run while the
/// flow does, and its register is not `out` (checked when the flow starts:
/// a register given both ways is copied).
fn read_in_place(fl: &Flow, l: &Layouts) -> Vec<bool> {
    let tir = &fl.tir;
    let mut out = vec![false; fl.slots.len()];
    let (passes, _) = passes(l, fl);
    let held = held_in_words(fl, l);
    let written = std::cell::RefCell::new(vec![false; fl.slots.len()]);
    for i in tir.blocks.iter().flat_map(|b| b.code.iter()) {
        tir.defs_uses(i, &mut |_| {}, &mut |r| {
            written.borrow_mut()[r as usize] = true
        });
        if let Inst::Lift { src, .. } | Inst::With { src, .. } = *i {
            written.borrow_mut()[src as usize] = true;
        }
    }
    let written = written.into_inner();
    for (&r, p) in tir.inputs.iter().zip(passes) {
        let r = r as usize;
        out[r] = p == Pass::At && tir.regs[r].own == Own::Borrowed && !written[r] && !held[r];
    }
    out
}

/// Whether `fl` may need no frame: every register held in machine
/// registers (a word or a byte, or [`held_in_words`]). Whether it does is
/// known once it is compiled ([`Gen::wanted_frame`]).
pub(crate) fn may_be_frameless(fl: &Flow, l: &Layouts) -> bool {
    let held = held_in_words(fl, l);
    fl.slots
        .iter()
        .zip(held)
        .all(|(s, h)| h || s.size == 8 || s.size == 1)
}

/// Whether what `fl` gives is returned in a machine register (a value of
/// one word or one byte), else written through `out`.
pub(crate) fn gives_word(l: &Layouts, fl: &Flow) -> bool {
    matches!(l.get(fl.tir.gives).size, 8 | 1)
}

/// The signature of kernel function `k`.
fn kernel_signature(cc: CallConv, k: K) -> Signature {
    let (params, ret) = KERNEL_SIGS[k as usize];
    let mut s = Signature::new(cc);
    for _ in 0..params {
        s.params.push(AbiParam::new(I64));
    }
    if ret {
        s.returns.push(AbiParam::new(I64));
    }
    s
}

/// Where a value is: a whole register, the bytes of a register from an
/// offset (a field of a record kept in place, the value of an optional),
/// or bytes at an address.
#[derive(Clone, Copy)]
enum Loc {
    Reg(Reg),
    In(Reg, i32),
    At(V, i32),
}

/// How many instructions were compiled to machine code that does their work,
/// and how many to a call of the typed engine's function for them.
#[derive(Default, Clone, Copy)]
pub(crate) struct Counts {
    pub inline: usize,
    pub kernel: usize,
    /// Whether the flow has a copy of a loop whose `add`s check nothing
    /// ([`roomy_loops`]): the loop it copies cold.
    pub roomy: bool,
}

/// Builds the function of one flow.
pub(super) struct Gen<'g, 'b> {
    /// The places of the instructions run through the kernel by
    /// [`Gen::slow`], in the order compiled (spec/typed.md §6.52).
    pub slow: Vec<u32>,
    b: &'g mut FunctionBuilder<'b>,
    fl: &'g Flow,
    prog: &'g Program,
    l: &'g Layouts,
    pool: &'g Pool,
    cc: CallConv,
    ctx: V,
    env: V,
    /// The flow's frame: made by the flow when it starts, or, when it
    /// needs none ([`Gen::frameless`]), a stand-in never read.
    frame: V,
    /// In a cold path of a flow compiled without a frame that needs one
    /// (an unwind): the frame made for that path ([`Gen::with_cold_frame`]).
    cold_frame: Option<V>,
    /// Whether the flow is compiled without a frame; whether the frame
    /// was asked for even so (it is then compiled again with one).
    frameless: bool,
    /// Whether the frame is a slot of the function's own frame on the
    /// machine's stack ([`MACHINE_FRAME`]), else made on the engine's.
    on_machine: bool,
    pub wanted_frame: bool,
    out: V,
    /// The record kept in place made by the last instruction of a block
    /// that gives it back (`r = record {..}` then `ret r`): it is made
    /// where the caller asked for the result (`out`), not in the frame and
    /// then copied there. Set to the register while that instruction is
    /// compiled; [`Gen::built_out`] then says it was made there.
    ret_out: Option<Reg>,
    built_out: bool,
    /// The register kept where the caller asked for the result (`out`),
    /// not in the frame ([`home_reg`]): the flow's result, built, changed
    /// and given back there, so that `finish with` it copies nothing. It is
    /// copied to its slot of the frame only for a function of the kernel
    /// that reads the frame ([`Gen::put_in_frame`]), and back after one that
    /// writes it ([`Gen::take_from_frame`]).
    home: Option<Reg>,
    /// For each input given by its address that the flow reads where it
    /// is (borrowed, never written: [`read_in_place`]), that address (or,
    /// when it is `out`, the input's slot of the frame, where it was
    /// copied).
    bases: Vec<Option<V>>,
    /// The comparison of two texts that ends the block being compiled and
    /// that its branch alone reads (`a`, `b`, whether it is `is not`):
    /// compiled with the branch, which it goes to straight from each of
    /// its paths ([`Gen::text_branch`]).
    fused: Option<(Reg, Reg, bool)>,
    /// The comparison of two integers as numbers that ends the block
    /// being compiled and that its branch alone reads: compiled with the
    /// branch, as integers first ([`Gen::int_branch`]).
    int_fused: Option<(CmpOp, Reg, Reg)>,
    /// For each instruction of the block being compiled: an `add` that
    /// starts a run of `n` (2 or more) to one list ([`push_runs`]), `n`;
    /// one of such a run after its first, [`IN_RUN`]; else 0.
    runs: Vec<u32>,
    /// The position of the instruction being compiled in its block.
    in_block: usize,
    /// The depth of flows running each other where the flow was run, and
    /// the flow's own (one more): given in a machine register, written to
    /// the runtime only before the typed engine runs something.
    depth: V,
    level: V,
    blocks: Vec<Block>,
    /// The registers of one word or one byte kept in machine registers,
    /// and their type.
    vars: Vec<Option<(Variable, Type)>>,
    /// The registers of more than a word kept in machine registers, a
    /// variable for each 8 bytes (the last one's high bytes unused when
    /// the size is not a multiple of 8); empty for the others
    /// ([`held_in_words`]).
    words: Vec<Vec<Variable>>,
    /// For each register only ever written by one constant text kept in
    /// place (`if k is "newline"`), its two words: a comparison with it is
    /// made with them, not with the register's memory.
    const_texts: Vec<Option<[u64; 2]>>,
    /// For each register only ever written by one integer constant, the
    /// integer: arithmetic with it is made for it (`rem(x, 2)` a mask, `x
    /// + 1` checked by a comparison).
    const_ints: Vec<Option<i64>>,
    /// For each text held in words that is only ever one character or
    /// none ([`one_char_regs`]): its second word and its data word are
    /// always zero, so only its first word is held (the lengths and the
    /// character's bytes), and the tests of it read that word alone.
    chars: Vec<bool>,
    /// For each input text held in words that the flow never writes and
    /// reads one character of at a time (`part(line, col, col)`,
    /// [`char_view_regs`]): two variables set once where the flow starts,
    /// the address of its first byte and how many bytes it has, when it is
    /// a view of a shared string all ASCII (else 0 and 0). A character is
    /// then read with one comparison and one load ([`Gen::part_text`]).
    char_views: Vec<Option<[Variable; 2]>>,
    /// For each register, how many instructions and ends of blocks read it.
    uses: Vec<u32>,
    /// For each block that is the head of a loop and ends in a branch to
    /// the loop's body on one side only: that side ([`loop_heads`]); none
    /// when the flow is not optimized by Cranelift, which alone makes the
    /// inverted branch [`Gen::term`] gives such a head cost nothing.
    loop_heads: Vec<Option<BlockId>>,
    /// The loops whose `add`s have their room made before them
    /// ([`roomy_loops`]), each compiled twice: as any loop, and with those
    /// `add`s checking nothing, entered when the room is there.
    roomy: Vec<Roomy>,
    /// For each block, the loop of [`Gen::roomy`] it enters.
    roomy_pre: Vec<Option<usize>>,
    /// The lists whose `add`s check nothing in the loop being compiled,
    /// each with the variable that holds its length there.
    roomy_lists: Vec<(Reg, Variable)>,
    /// In that loop's copy, the registers it reads and never writes, held
    /// in machine registers, with their values as it starts: each of its
    /// blocks starts with them (they are the same all through the loop),
    /// so that none is a parameter of its blocks moved round after round.
    roomy_fixed: Vec<(Variable, V)>,
    /// For each unwind (`Tir::unwinds`), its cold block: drops what the
    /// flow holds, then returns the failure.
    unwinds: HashMap<u32, Block>,
    /// For each unwind, the cold block that drops what the flow holds once
    /// it is in the frame ([`Gen::spilled_unwind`]).
    spilled: HashMap<u32, Block>,
    /// For each unwind, failure and its two constant numbers, the cold
    /// block of the checks that fail so ([`Gen::check`]).
    failing: HashMap<(u32, i64, i64, i64), Block>,
    failed: Block,
    sigs: HashMap<u8, SigRef>,
    /// The signatures of flows' code, by arity.
    flow_sigs: HashMap<usize, SigRef>,
    /// The number of the instruction being compiled, over all blocks (the
    /// typed engine's instruction is found by it: [`super::Native::insts`]).
    at: u32,
    /// The unwind of the instruction being compiled.
    unwind: u32,
    pub counts: Counts,
}

impl<'g, 'b> Gen<'g, 'b> {
    pub(super) fn new(
        b: &'g mut FunctionBuilder<'b>,
        fl: &'g Flow,
        prog: &'g Program,
        pool: &'g Pool,
        cc: CallConv,
        frameless: bool,
    ) -> Self {
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let p = b.block_params(entry).to_vec();
        let failed = b.create_block();
        let l = &prog.layouts;
        let vars = fl
            .slots
            .iter()
            .map(|s| match s.size {
                8 => Some((b.declare_var(I64), I64)),
                1 => Some((b.declare_var(I8), I8)),
                _ => None,
            })
            .collect();
        let held = held_in_words(fl, l);
        let words = fl
            .slots
            .iter()
            .zip(&held)
            .map(|(s, &h)| match h {
                true => (0..(s.size as usize).div_ceil(8))
                    .map(|_| b.declare_var(I64))
                    .collect(),
                false => vec![],
            })
            .collect();
        let blocks = fl.tir.blocks.iter().map(|_| b.create_block()).collect();
        let const_texts = const_texts(fl);
        let const_ints = const_ints(fl);
        let chars = one_char_regs(fl, &held);
        let char_views = char_view_regs(fl, &held)
            .into_iter()
            .map(|v| v.then(|| [(); 2].map(|_| b.declare_var(I64))))
            .collect();
        let uses = reg_uses(fl);
        let loop_heads = match super::at_speed(fl) || super::opt_level() == "speed" {
            true => loop_heads(fl),
            false => vec![None; fl.tir.blocks.len()],
        };
        let mut roomy = roomy_loops(fl, &const_ints);
        let mut roomy_pre = vec![None; fl.tir.blocks.len()];
        for (k, r) in roomy.iter_mut().enumerate() {
            roomy_pre[r.pre as usize] = Some(k);
            r.fast = r
                .body
                .iter()
                .map(|&inside| inside.then(|| b.create_block()))
                .collect();
            r.lens = r.lists.iter().map(|_| b.declare_var(I64)).collect();
        }
        let zero = b.ins().iconst(I64, 0);
        Gen {
            b,
            fl,
            prog,
            l,
            pool,
            cc,
            ctx: p[0],
            env: p[1],
            depth: p[2],
            out: p[3],
            ret_out: None,
            built_out: false,
            home: home_reg(fl, l),
            bases: vec![None; fl.slots.len()],
            fused: None,
            int_fused: None,
            runs: vec![],
            in_block: 0,
            frame: zero,
            cold_frame: None,
            frameless,
            on_machine: fl.words * 8 <= MACHINE_FRAME,
            wanted_frame: false,
            level: zero,
            blocks,
            vars,
            words,
            const_texts,
            const_ints,
            chars,
            char_views,
            uses,
            loop_heads,
            roomy,
            roomy_pre,
            roomy_lists: vec![],
            roomy_fixed: vec![],
            unwinds: HashMap::new(),
            spilled: HashMap::new(),
            failing: HashMap::new(),
            failed,
            sigs: HashMap::new(),
            flow_sigs: HashMap::new(),
            at: 0,
            unwind: 0,
            counts: Counts::default(),
            slow: vec![],
        }
    }

    /// The flow's frame (for a flow compiled without one, noted: it is
    /// compiled again with one), or the frame a cold path of a flow
    /// compiled without one made for itself ([`Gen::cold_frame`]).
    fn fr(&mut self) -> V {
        if let Some(f) = self.cold_frame {
            return f;
        }
        if self.frameless {
            self.wanted_frame = true;
        }
        self.frame
    }

    /// A frame: a slot of the function's own frame on the machine's stack
    /// (up to [`MACHINE_FRAME`] bytes), else on the engine's stack, a bump
    /// of its top, made by the kernel when the frame would cross into
    /// another megabyte (the stack's chunks are aligned to one, so the
    /// top's own megabyte ends its chunk or is all in it). Its blocks cold
    /// with `cold`.
    fn make_frame(&mut self, cold: bool) -> V {
        let bytes = (self.fl.words * 8) as i64;
        if self.on_machine {
            // A slot of the function's frame: made and let go with it, by
            // the moves of the stack pointer the function makes anyway.
            let slot = self.b.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                bytes as u32,
                3,
            ));
            return self.b.ins().stack_addr(I64, slot, 0);
        }
        let stack = self.b.ins().load(I64, mem(), self.ctx, CTX_STACK);
        let top = self.b.ins().load(I64, mem(), stack, STACK_CUR);
        let next = self.b.ins().iadd_imm_s(top, bytes);
        let cross = self.b.ins().bxor(top, next);
        let cross = self.b.ins().ushr_imm_u(cross, i64::from(CHUNK_BITS));
        let fits = self.b.create_block();
        let grow = self.b.create_block();
        let go = self.b.create_block();
        if cold {
            self.b.set_cold_block(fits);
            self.b.set_cold_block(go);
        }
        self.b.append_block_param(go, I64);
        self.b.ins().brif(cross, grow, &[], fits, &[]);
        self.b.switch_to_block(fits);
        self.b.ins().store(mem(), next, stack, STACK_CUR);
        self.b.ins().jump(go, &[top.into()]);
        self.b.switch_to_block(grow);
        self.b.set_cold_block(grow);
        let n = self.iconst(bytes);
        let f = self.call_kernel(K::Frame, &[stack, n]).expect("a frame");
        self.b.ins().jump(go, &[f.into()]);
        self.b.switch_to_block(go);
        self.b.block_params(go)[0]
    }

    /// Runs `f` (a cold path that ends the flow: an unwind, a failure
    /// before the flow starts) with a frame: the flow's, or, for a flow
    /// compiled without one, one made here for the path alone and let go
    /// when `f` is done, so that the flow's other paths make none.
    fn with_cold_frame(&mut self, f: impl FnOnce(&mut Self)) {
        if !self.frameless || self.cold_frame.is_some() {
            return f(self);
        }
        let fr = self.make_frame(true);
        self.cold_frame = Some(fr);
        f(self);
        self.cold_frame = None;
        if self.on_machine {
            return;
        }
        let stack = self.b.ins().load(I64, mem(), self.ctx, CTX_STACK);
        self.b.ins().store(mem(), fr, stack, STACK_CUR);
    }

    // ----- the flow -----

    /// The whole function: the start (the frame, the inputs, the depth),
    /// each block, the way out of a failure.
    pub(super) fn flow(&mut self) {
        let tir = &self.fl.tir;
        let entry = self.b.current_block().expect("the entry");
        let params = self.b.block_params(entry).to_vec();
        let deep_checked = self.deep_on_typed(&params);
        // The frame ([`Gen::make_frame`]).
        if !self.frameless {
            self.frame = self.make_frame(false);
        }
        // The inputs, from the arguments.
        let (passes, arity) = passes(self.l, self.fl);
        let args = &params[4..4 + arity];
        let in_place = read_in_place(self.fl, self.l);
        let mut k = 0;
        for (i, &r) in tir.inputs.iter().enumerate() {
            let size = self.size(r);
            match passes[i] {
                Pass::Word => {
                    let x = match self.var(r) {
                        Some((_, ty)) if ty == I8 => self.b.ins().ireduce(I8, args[k]),
                        _ => args[k],
                    };
                    self.set(r, x);
                    k += 1;
                }
                Pass::Words(n) => {
                    let ws = &args[k..k + n as usize];
                    if self.split(r) {
                        for (j, &w) in ws.iter().enumerate() {
                            let v = self.words[r as usize][j];
                            self.b.def_var(v, w);
                        }
                    } else {
                        let at = self.slot(r).at as i32;
                        let fr = self.fr();
                        for (o, ty) in pieces(0, 0, size) {
                            let w = ws[(o / 8) as usize];
                            let x = match o % 8 {
                                0 => w,
                                sh => self.b.ins().ushr_imm_u(w, i64::from(sh * 8)),
                            };
                            let x = match ty == I64 {
                                true => x,
                                false => self.b.ins().ireduce(ty, x),
                            };
                            self.b.ins().store(mem(), x, fr, at + o);
                        }
                    }
                    k += n as usize;
                }
                Pass::At | Pass::Over(_) => {
                    let from = match passes[i] {
                        Pass::Over(j) => {
                            let arr = args[arity - 1];
                            self.b.ins().load(I64, mem(), arr, i32::from(j) * 8)
                        }
                        _ => {
                            k += 1;
                            args[k - 1]
                        }
                    };
                    let fr = self.fr();
                    let at = self.slot(r).at as i32;
                    if in_place[r as usize] {
                        // Read where it is, unless that is `out` (the
                        // caller's register given both ways): then copied.
                        let same = self.b.ins().icmp(IntCC::Equal, from, self.out);
                        let copy = self.b.create_block();
                        let go = self.b.create_block();
                        self.b.ins().brif(same, copy, &[], go, &[]);
                        self.b.switch_to_block(copy);
                        self.b.set_cold_block(copy);
                        self.transfer(Loc::At(fr, at), Loc::At(from, 0), size);
                        self.b.ins().jump(go, &[]);
                        self.b.switch_to_block(go);
                        let mine = self.b.ins().iadd_imm_s(fr, i64::from(at));
                        let a = self.b.ins().select(same, mine, from);
                        self.bases[r as usize] = Some(a);
                        continue;
                    }
                    let ps = pieces(at, 0, size);
                    let parts = self.read(Loc::At(from, 0), &ps);
                    self.write(Loc::At(fr, at), &parts);
                    self.reload(r);
                }
            }
        }
        for r in 0..self.char_views.len() {
            self.char_view(r as Reg);
        }
        // The depth of flows running each other: checked (above, with a
        // `Deep`, where it runs on the typed engine when too deep); this
        // flow's is one more.
        if !deep_checked {
            self.too_deep();
        }
        self.level = self.b.ins().iadd_imm_s(self.depth, 1);
        // The registers some path reads before it writes them: zeroed (in
        // machine registers for those held there, else in the frame).
        let zero = self.b.ins().iconst(I64, 0);
        for (r, s) in self.fl.slots.iter().enumerate() {
            let zeroed = self
                .fl
                .zero()
                .iter()
                .any(|&(from, to)| from <= s.at && s.at < to);
            if !zeroed {
                continue;
            }
            if let Some((v, ty)) = self.vars[r] {
                let z = self.b.ins().iconst(ty, 0);
                self.b.def_var(v, z);
            } else if self.split(r as Reg) {
                for k in 0..self.words[r].len() {
                    let v = self.words[r][k];
                    self.b.def_var(v, zero);
                }
            } else {
                let (fr, at) = self.base(r as Reg);
                for (o, ty) in pieces(at, 0, s.size as usize) {
                    let z = match ty == I64 {
                        true => zero,
                        false => self.b.ins().iconst(ty, 0),
                    };
                    self.b.ins().store(mem(), z, fr, at + o);
                }
            }
        }
        let first = self.blocks[0];
        self.b.ins().jump(first, &[]);
        for bi in 0..tir.blocks.len() {
            self.block(bi);
        }
        // Each loop whose `add`s have their room, again: its blocks those
        // of its copy, its `add`s checking nothing ([`roomy_loops`]).
        for k in 0..self.roomy.len() {
            let original = self.blocks.clone();
            let (body, fast) = (self.roomy[k].body.clone(), self.roomy[k].fast.clone());
            for (bi, f) in fast.iter().enumerate() {
                if let Some(f) = f {
                    self.blocks[bi] = *f;
                }
            }
            // Its ways out through cold blocks of their own: the values
            // the copy holds are moved where the block after the loop
            // wants them there, not between its head and its body.
            let outs: Vec<usize> = (0..body.len())
                .filter(|&bi| body[bi])
                .flat_map(|bi| successors(self.fl, bi))
                .filter(|&s| !body[s])
                .collect();
            for s in outs {
                if self.blocks[s] != original[s] {
                    continue;
                }
                let out = self.b.create_block();
                self.b.switch_to_block(out);
                self.b.set_cold_block(out);
                self.b.ins().jump(original[s], &[]);
                self.blocks[s] = out;
            }
            self.roomy_lists = (self.roomy[k].lists.iter().zip(&self.roomy[k].lens))
                .map(|(&(l, _), &v)| (l, v))
                .collect();
            self.roomy_fixed = (self.roomy[k].fixed.iter())
                .map(|&(v, x, _)| (v, x))
                .collect();
            for (bi, &inside) in body.iter().enumerate() {
                if inside {
                    self.block(bi);
                }
            }
            self.roomy_lists.clear();
            self.roomy_fixed.clear();
            self.blocks = original;
            // The loop it copies, run where its `add`s may want room:
            // cold, after the code that runs, its copy the loop aligned.
            for (bi, &inside) in body.iter().enumerate() {
                if inside {
                    self.b.set_cold_block(self.blocks[bi]);
                }
            }
            self.counts.roomy = true;
        }
        self.fill_unwinds();
        // A failure: told in the context, the frame let go.
        let failed = self.failed;
        self.b.switch_to_block(failed);
        self.b.set_cold_block(failed);
        let one = self.iconst(1);
        self.b.ins().store(mem(), one, self.ctx, CTX_FAILED);
        self.leave();
        let z = self.iconst(0);
        self.b.ins().return_(&[z]);
    }

    /// Compiles block `bi` of the flow into `self.blocks[bi]`.
    fn block(&mut self, bi: usize) {
        let tir = &self.fl.tir;
        let bl = self.blocks[bi];
        self.b.switch_to_block(bl);
        for k in 0..self.roomy_fixed.len() {
            let (v, x) = self.roomy_fixed[k];
            self.b.def_var(v, x);
        }
        let block = &tir.blocks[bi];
        // The number of its first instruction, over all blocks.
        self.at = tir.blocks[..bi].iter().map(|b| b.code.len() as u32).sum();
        let mut taken = false;
        self.built_out = false;
        self.fused = self.text_test(bi as BlockId);
        self.int_fused = self.int_number_test(bi as BlockId);
        self.runs = push_runs(self.fl, bi as BlockId);
        for (k, i) in block.code.iter().enumerate() {
            self.in_block = k;
            self.unwind = block.unwind.get(k).copied().unwrap_or(0);
            self.ret_out = match (i, &block.end) {
                (Inst::Record { dst, .. }, Term::Ret { src })
                    if k + 1 == block.code.len()
                        && dst == src
                        && self.ty(*dst) == tir.gives
                        && !gives_word(self.l, self.fl) =>
                {
                    Some(*dst)
                }
                _ => None,
            };
            if std::mem::take(&mut taken) {
                // The drop of what the concatenation before took.
                self.at += 1;
                continue;
            }
            if (self.fused.is_some() || self.int_fused.is_some()) && k + 1 == block.code.len() {
                // Compiled with the branch ([`Gen::text_test`],
                // [`Gen::int_number_test`]).
                self.at += 1;
                continue;
            }
            match concat_taking(tir, i, block.code.get(k + 1)) {
                Some((dst, a, c)) => {
                    let (x, y) = (self.addr_in(a), self.addr_in(c));
                    let d = self.addr_out(dst);
                    self.call_kernel(K::ConcatTake, &[d, x, y]);
                    self.reload(dst);
                    taken = true;
                }
                None => self.inst(i),
            }
            self.at += 1;
        }
        self.term(bi as BlockId);
    }

    /// Where the flow runs too deep: what it was given to keep dropped,
    /// it fails.
    fn too_deep(&mut self) {
        let tir = &self.fl.tir;
        let deep = self.b.ins().icmp_imm_s(
            IntCC::UnsignedGreaterThanOrEqual,
            self.depth,
            MAX_DEPTH as i64,
        );
        let too_deep = self.b.create_block();
        let go = self.b.create_block();
        self.b.ins().brif(deep, too_deep, &[], go, &[]);
        self.b.switch_to_block(too_deep);
        self.b.set_cold_block(too_deep);
        let owned: Vec<Reg> = (tir.inputs.iter().copied())
            .filter(|&r| tir.regs[r as usize].own == Own::Owned)
            .collect();
        if !owned.is_empty() {
            self.with_cold_frame(|g| {
                for r in owned {
                    let t = g.ty(r);
                    g.count(t, Loc::Reg(r), false);
                }
            });
        }
        self.call_kernel(K::TooDeep, &[self.ctx]);
        let failed = self.failed;
        self.b.ins().jump(failed, &[]);
        self.b.switch_to_block(go);
    }

    /// Where the flow runs so deep that a flow it runs in place would be
    /// too deep (an [`Inst::Deep`] would fail: its depth is one of the
    /// last `more + 1` below [`MAX_DEPTH`], `more` the most of its
    /// `Deep`s), or deeper, it runs on the typed engine instead, from its
    /// start, given what it was given, as a flow that is not compiled does
    /// (the `Env`'s `interp`): that engine checks each `Deep` where it is,
    /// so the flow fails as and where it would, and fails at its start
    /// where it is too deep itself. Its code then checks none (spec/typed.md
    /// §6.45): the depth is the same all through a run of it, so each
    /// `Deep` holds wherever it is reached. Whether it has a `Deep`.
    fn deep_on_typed(&mut self, params: &[V]) -> bool {
        let most = (self.fl.tir.blocks.iter())
            .flat_map(|b| b.code.iter())
            .filter_map(|i| match *i {
                Inst::Deep { more } => Some(i64::from(more)),
                _ => None,
            })
            .max();
        let Some(more) = most else {
            return false;
        };
        // Too deep for a `Deep` of `more`: `depth + 1 > MAX_DEPTH - 1 -
        // more`.
        let lo = (MAX_DEPTH as i64 - 1 - more).max(0);
        let near = self
            .b
            .ins()
            .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, self.depth, lo);
        let typed = self.b.create_block();
        let go = self.b.create_block();
        self.b.ins().brif(near, typed, &[], go, &[]);
        self.b.switch_to_block(typed);
        self.b.set_cold_block(typed);
        let (_, arity) = passes(self.l, self.fl);
        let sig = self.flow_sig(arity);
        let f = self.b.ins().load(I64, mem(), self.env, ENV_INTERP);
        let call = self.b.ins().call_indirect(sig, f, params);
        let r = self.b.inst_results(call)[0];
        self.b.ins().return_(&[r]);
        self.b.switch_to_block(go);
        true
    }

    /// Lets the flow's frame go: the stack's top where it was when the
    /// flow started (the frame's start).
    fn leave(&mut self) {
        if self.frameless || self.on_machine {
            return;
        }
        let stack = self.b.ins().load(I64, mem(), self.ctx, CTX_STACK);
        self.b.ins().store(mem(), self.frame, stack, STACK_CUR);
    }

    /// Writes this flow's depth where the typed engine reads it, before it
    /// runs something.
    fn tell_depth(&mut self) {
        let at = self.b.ins().load(I64, mem(), self.ctx, CTX_DEPTH);
        self.b.ins().store(mem(), self.level, at, 0);
    }

    fn slot(&self, r: Reg) -> Slot {
        self.fl.slots[r as usize]
    }

    fn ty(&self, r: Reg) -> TypeId {
        self.slot(r).ty
    }

    fn size(&self, r: Reg) -> usize {
        self.slot(r).size as usize
    }

    fn kind(&self, r: Reg) -> &'g Kind {
        &self.l.get(self.ty(r)).kind
    }

    fn var(&self, r: Reg) -> Option<(Variable, Type)> {
        self.vars[r as usize]
    }

    /// Whether register `r` is held in machine words ([`held_in_words`]).
    fn split(&self, r: Reg) -> bool {
        !self.words[r as usize].is_empty()
    }

    /// The bytes of `ty` at `pos` of a register held in words: within one
    /// word (the pieces values are cut in never cross one, [`pieces`]).
    fn word_get(&mut self, r: Reg, pos: i32, ty: Type) -> V {
        let (k, sh) = ((pos / 8) as usize, pos % 8);
        debug_assert!(sh as u32 + ty.bytes() <= 8, "a piece across words");
        if k > 0 && self.chars[r as usize] {
            // One character or none: its other words are zero.
            return self.b.ins().iconst(ty, 0);
        }
        let w = self.b.use_var(self.words[r as usize][k]);
        let x = match sh {
            0 => w,
            _ => self.b.ins().ushr_imm_u(w, i64::from(sh * 8)),
        };
        match ty == I64 {
            true => x,
            false => self.b.ins().ireduce(ty, x),
        }
    }

    /// Sets the bytes of `x` at `pos` of a register held in words.
    fn word_set(&mut self, r: Reg, pos: i32, x: V) {
        let ty = self.b.func.dfg.value_type(x);
        let (k, sh) = ((pos / 8) as usize, pos % 8);
        debug_assert!(sh as u32 + ty.bytes() <= 8, "a piece across words");
        if k > 0 && self.chars[r as usize] {
            // Zero, as every text written to it has there.
            return;
        }
        let v = self.words[r as usize][k];
        if ty == I64 {
            self.b.def_var(v, x);
            return;
        }
        let bits = ty.bits() as i64;
        let mask = ((1i64 << bits) - 1) << (sh * 8);
        let w = self.b.use_var(v);
        let w = self.b.ins().band_imm_s(w, !mask);
        let x = self.b.ins().uextend(I64, x);
        let x = match sh {
            0 => x,
            _ => self.b.ins().ishl_imm_u(x, i64::from(sh * 8)),
        };
        let w = self.b.ins().bor(w, x);
        self.b.def_var(v, w);
    }

    /// A load of `ty` at `off` in register `r`: from its machine words when
    /// it is held in them, else from the frame.
    fn fload(&mut self, ty: Type, r: Reg, off: i32) -> V {
        if self.split(r) {
            return self.word_get(r, off, ty);
        }
        if let Some((v, vty)) = self.var(r)
            && off == 0
            && vty == ty
        {
            return self.b.use_var(v);
        }
        debug_assert!(self.var(r).is_none(), "a part of a machine register");
        let (fr, at) = self.base(r);
        self.b.ins().load(ty, mem(), fr, at + off)
    }

    /// A store of `x` at `off` in register `r` (as [`Gen::fload`]).
    fn fstore_at(&mut self, x: V, r: Reg, off: i32) {
        if self.split(r) {
            return self.word_set(r, off, x);
        }
        if let Some((v, vty)) = self.var(r)
            && off == 0
            && vty == self.b.func.dfg.value_type(x)
        {
            return self.b.def_var(v, x);
        }
        debug_assert!(self.var(r).is_none(), "a part of a machine register");
        let (fr, at) = self.base(r);
        self.b.ins().store(mem(), x, fr, at + off);
    }

    /// The address of register `r` in the frame, for a register that is
    /// in the frame. For one held in machine words, [`Gen::addr_in`] (to
    /// read it there) or [`Gen::addr_out`] (to write it there).
    fn addr(&mut self, r: Reg) -> V {
        debug_assert!(!self.split(r), "the address of a register in words");
        let (fr, at) = self.base(r);
        self.at_offset(fr, at)
    }

    /// Where register `r` is read and written in memory: its slot of the
    /// frame, or `out` for the register kept there ([`Gen::home`]).
    fn base(&mut self, r: Reg) -> (V, i32) {
        if self.home == Some(r) {
            return (self.out, 0);
        }
        if let Some(a) = self.bases[r as usize] {
            return (a, 0);
        }
        let at = self.slot(r).at as i32;
        (self.fr(), at)
    }

    /// `a + off` (`a` itself for 0).
    fn at_offset(&mut self, a: V, off: i32) -> V {
        match off {
            0 => a,
            _ => self.b.ins().iadd_imm_s(a, i64::from(off)),
        }
    }

    /// Copies the register kept in `out` ([`Gen::home`]) to its slot of the
    /// frame, where a function of the kernel reads it (an unwind, the
    /// typed engine); nothing for any other register.
    fn put_in_frame(&mut self, r: Reg) {
        let from = match (self.home == Some(r), self.bases[r as usize]) {
            (true, _) => self.out,
            (false, Some(a)) => a,
            (false, None) => return,
        };
        let at = self.slot(r).at as i32;
        let fr = self.fr();
        self.transfer(Loc::At(fr, at), Loc::At(from, 0), self.size(r));
    }

    /// Copies the register kept in `out` back from its slot of the frame,
    /// after a function of the kernel wrote it there.
    fn take_from_frame(&mut self, r: Reg) {
        if self.home != Some(r) {
            return;
        }
        let at = self.slot(r).at as i32;
        let fr = self.fr();
        let out = self.out;
        self.transfer(Loc::At(out, 0), Loc::At(fr, at), self.size(r));
    }

    /// [`Gen::spill`], and [`Gen::put_in_frame`]: register `r` in the frame for
    /// a function of the kernel that reads it there.
    fn spill_frame(&mut self, r: Reg) {
        self.spill(r);
        self.put_in_frame(r);
    }

    /// The address of register `r` in the frame, to be read there: written
    /// there first when it is held in machine registers.
    fn addr_in(&mut self, r: Reg) -> V {
        self.spill(r);
        let (fr, at) = self.base(r);
        self.at_offset(fr, at)
    }

    /// The address of register `r` in the frame, to be written there: the
    /// caller reads it back ([`Gen::reload`]) once it is.
    fn addr_out(&mut self, r: Reg) -> V {
        let (fr, at) = self.base(r);
        self.at_offset(fr, at)
    }

    /// The value of a register of one word or one byte.
    fn get(&mut self, r: Reg) -> V {
        // A register only ever written by one integer constant: the
        // constant itself, so that it is not held (and spilled) across
        // the flow.
        if let Some(n) = self.const_ints[r as usize]
            && self.var(r).is_some()
        {
            return self.iconst(n);
        }
        let ty = if self.size(r) == 1 { I8 } else { I64 };
        self.fload(ty, r, 0)
    }

    /// Sets a register of one word or one byte.
    fn set(&mut self, r: Reg, x: V) {
        self.fstore_at(x, r, 0);
    }

    /// Writes a register kept in machine registers to the frame (where a
    /// function of the kernel, the typed engine or an unwind reads it).
    fn spill(&mut self, r: Reg) {
        if let Some((v, _)) = self.var(r) {
            let x = self.b.use_var(v);
            let at = self.slot(r).at as i32;
            let fr = self.fr();
            self.b.ins().store(mem(), x, fr, at);
        }
        if self.split(r) {
            let at = self.slot(r).at as i32;
            for (k, ty) in pieces(0, 0, self.size(r)) {
                let x = self.word_get(r, k, ty);
                let fr = self.fr();
                self.b.ins().store(mem(), x, fr, at + k);
            }
        }
    }

    /// Reads a register kept in machine registers back from the frame
    /// (after something wrote it there).
    fn reload(&mut self, r: Reg) {
        if let Some((v, ty)) = self.var(r) {
            let at = self.slot(r).at as i32;
            let fr = self.fr();
            let x = self.b.ins().load(ty, mem(), fr, at);
            self.b.def_var(v, x);
        }
        if self.split(r) {
            let at = self.slot(r).at as i32;
            let size = self.size(r);
            // Each word whole, its pieces put together (the bytes past the
            // register's size zero).
            let mut word: Option<(usize, V)> = None;
            let flush = |g: &mut Self, word: &mut Option<(usize, V)>| {
                if let Some((k, w)) = word.take() {
                    let v = g.words[r as usize][k];
                    g.b.def_var(v, w);
                }
            };
            for (k, ty) in pieces(0, 0, size) {
                let fr = self.fr();
                let x = self.b.ins().load(ty, mem(), fr, at + k);
                let x = match ty == I64 {
                    true => x,
                    false => self.b.ins().uextend(I64, x),
                };
                let (wk, sh) = ((k / 8) as usize, k % 8);
                let x = match sh {
                    0 => x,
                    _ => self.b.ins().ishl_imm_u(x, i64::from(sh * 8)),
                };
                match word {
                    Some((pk, w)) if pk == wk => {
                        let w = self.b.ins().bor(w, x);
                        word = Some((wk, w));
                    }
                    _ => {
                        flush(self, &mut word);
                        word = Some((wk, x));
                    }
                }
            }
            flush(self, &mut word);
        }
    }

    /// The address and offset of `loc` in memory, written to the frame
    /// first when it is (in) a register kept in machine registers: to be
    /// read there.
    fn place(&mut self, loc: Loc) -> (V, i32) {
        match loc {
            Loc::Reg(r) => {
                self.spill(r);
                self.base(r)
            }
            Loc::In(r, off) => {
                self.spill(r);
                let (fr, at) = self.base(r);
                (fr, at + off)
            }
            Loc::At(a, off) => (a, off),
        }
    }

    /// Reads the `pieces` of the value at `loc` (each at its offset from
    /// `loc`).
    fn read(&mut self, loc: Loc, pieces: &[(i32, Type)]) -> Vec<(i32, V)> {
        let mut out = Vec::with_capacity(pieces.len());
        for &(k, ty) in pieces {
            let x = match loc {
                Loc::At(a, off) => self.b.ins().load(ty, mem(), a, off + k),
                Loc::Reg(r) => self.fload(ty, r, k),
                Loc::In(r, off) => self.fload(ty, r, off + k),
            };
            out.push((k, x));
        }
        out
    }

    /// Writes `parts` (each at its offset from `loc`) at `loc`.
    fn write(&mut self, loc: Loc, parts: &[(i32, V)]) {
        for &(k, x) in parts {
            match loc {
                Loc::At(a, off) => {
                    self.b.ins().store(mem(), x, a, off + k);
                }
                Loc::Reg(r) => self.fstore_at(x, r, k),
                Loc::In(r, off) => self.fstore_at(x, r, off + k),
            }
        }
    }

    /// Where `loc` starts in its register or block, for cutting a value
    /// into pieces that are aligned there ([`pieces`]).
    fn offset(loc: Loc) -> i32 {
        match loc {
            Loc::Reg(_) => 0,
            Loc::In(_, off) | Loc::At(_, off) => off,
        }
    }

    /// Copies a value of `size` bytes from `src` to `dst` (the same type,
    /// or the bytes of one at an address). Everything is read before
    /// anything is written.
    fn transfer(&mut self, dst: Loc, src: Loc, size: usize) {
        if size == 0 {
            return;
        }
        // A whole machine register: one value.
        let whole = |g: &Self, loc: Loc| match loc {
            Loc::Reg(r) | Loc::In(r, 0) => g.var(r).filter(|_| g.size(r) == size),
            _ => None,
        };
        if let Some((_, ty)) = whole(self, src).or(whole(self, dst)) {
            let x = self.read(src, &[(0, ty)]);
            self.write(dst, &x);
            return;
        }
        let ps = pieces(Self::offset(dst), Self::offset(src), size);
        let parts = self.read(src, &ps);
        self.write(dst, &parts);
    }

    fn sig(&mut self, k: K) -> SigRef {
        if let Some(s) = self.sigs.get(&(k as u8)) {
            return *s;
        }
        let s = self.b.import_signature(kernel_signature(self.cc, k));
        self.sigs.insert(k as u8, s);
        s
    }

    /// Calls kernel function `k` (through the context's table).
    fn call_kernel(&mut self, k: K, args: &[V]) -> Option<V> {
        let sig = self.sig(k);
        let f = self
            .b
            .ins()
            .load(I64, mem(), self.ctx, CTX_KERNEL + 8 * k as i32);
        let call = self.b.ins().call_indirect(sig, f, args);
        self.b.inst_results(call).first().copied()
    }

    fn iconst(&mut self, n: i64) -> V {
        self.b.ins().iconst(I64, n)
    }

    /// The cold block that drops what the flow holds when the instruction
    /// being compiled fails, then returns the failure (filled at the end,
    /// [`Gen::fill_unwinds`]).
    fn unwind_block(&mut self) -> Block {
        let u = self.unwind;
        if let Some(b) = self.unwinds.get(&u) {
            return *b;
        }
        let bl = self.b.create_block();
        self.b.set_cold_block(bl);
        self.unwinds.insert(u, bl);
        bl
    }

    /// Fills the blocks of [`Gen::unwind_block`].
    fn fill_unwinds(&mut self) {
        let mut all: Vec<(u32, Block)> = self.unwinds.iter().map(|(u, b)| (*u, *b)).collect();
        all.sort_unstable_by_key(|(u, _)| *u);
        for (u, bl) in all {
            self.b.switch_to_block(bl);
            let parts = &self.fl.tir.unwinds[u as usize];
            if !parts.is_empty() {
                // The registers dropped, or a part of them, in the frame.
                let mut regs: Vec<Reg> = parts.iter().map(|p| p.reg).collect();
                regs.sort_unstable();
                regs.dedup();
                self.with_cold_frame(|g| {
                    for r in regs {
                        g.spill_frame(r);
                    }
                    let u = g.iconst(i64::from(u));
                    let fr = g.fr();
                    g.call_kernel(K::Unwind, &[g.ctx, g.env, fr, u]);
                });
            }
            let failed = self.failed;
            self.b.ins().jump(failed, &[]);
        }
        // The failures of checks of constant numbers ([`Gen::check`]):
        // what the unwind drops written to the frame, the failure told,
        // then the unwind.
        let mut all: Vec<((u32, i64, i64, i64), Block)> =
            self.failing.iter().map(|(k, b)| (*k, *b)).collect();
        all.sort_unstable_by_key(|(k, _)| *k);
        for ((u, what, a, b), bl) in all {
            self.b.switch_to_block(bl);
            for r in self.unwind_regs(u) {
                self.spill_frame(r);
            }
            let (w, a, b) = (self.iconst(what), self.iconst(a), self.iconst(b));
            self.call_kernel(K::Fail, &[self.ctx, self.env, w, a, b]);
            let bl = self.spilled_unwind(u);
            self.b.ins().jump(bl, &[]);
        }
        // The unwinds whose registers a failed check wrote to the frame
        // already.
        let mut all: Vec<(u32, Block)> = self.spilled.iter().map(|(u, b)| (*u, *b)).collect();
        all.sort_unstable_by_key(|(u, _)| *u);
        for (u, bl) in all {
            self.b.switch_to_block(bl);
            let u = self.iconst(i64::from(u));
            let fr = self.fr();
            self.call_kernel(K::Unwind, &[self.ctx, self.env, fr, u]);
            let failed = self.failed;
            self.b.ins().jump(failed, &[]);
        }
    }

    /// The cold block that drops what unwind `u` says the flow holds, once
    /// it is in the frame (filled by [`Gen::fill_unwinds`]).
    fn spilled_unwind(&mut self, u: u32) -> Block {
        if let Some(b) = self.spilled.get(&u) {
            return *b;
        }
        let bl = self.b.create_block();
        self.b.set_cold_block(bl);
        self.spilled.insert(u, bl);
        bl
    }

    /// Goes on when `ok`, else fails with `what` (a [`fail`] code) and
    /// its two numbers.
    ///
    /// What the flow holds is written to the frame (for the unwind) before
    /// the failure is told, not after: a value held in a machine register
    /// then lives across no call on the failing path, where one that does
    /// is kept, on the hot path too, in a register calls keep, or spilled
    /// to the frame and read back around the loop (spec/typed.md §6.33).
    /// The failures of one unwind with constant numbers share their block;
    /// one with numbers made at run time (an item's position) has its own.
    /// A flow compiled without a frame (an unwind then makes one) or
    /// holding nothing has the failure told first, then the unwind.
    fn check(&mut self, ok: V, what: i64, a: V, b: V) {
        let go = self.b.create_block();
        let bad = self.b.create_block();
        self.b.ins().brif(ok, go, &[], bad, &[]);
        self.b.switch_to_block(bad);
        self.b.set_cold_block(bad);
        let u = self.unwind;
        let consts = (iconst_of(self.b.func, a), iconst_of(self.b.func, b));
        if self.frameless || self.fl.tir.unwinds[u as usize].is_empty() {
            let w = self.iconst(what);
            self.call_kernel(K::Fail, &[self.ctx, self.env, w, a, b]);
            let u = self.unwind_block();
            self.b.ins().jump(u, &[]);
        } else if let (Some((_, ka)), Some((_, kb))) = consts {
            let key = (u, what, ka, kb);
            let bl = match self.failing.get(&key) {
                Some(b) => *b,
                None => {
                    let bl = self.b.create_block();
                    self.b.set_cold_block(bl);
                    self.failing.insert(key, bl);
                    bl
                }
            };
            self.b.ins().jump(bl, &[]);
        } else {
            for r in self.unwind_regs(u) {
                self.spill_frame(r);
            }
            let w = self.iconst(what);
            self.call_kernel(K::Fail, &[self.ctx, self.env, w, a, b]);
            let bl = self.spilled_unwind(u);
            self.b.ins().jump(bl, &[]);
        }
        self.b.switch_to_block(go);
    }

    /// The registers unwind `u` drops (or a part of them).
    fn unwind_regs(&self, u: u32) -> Vec<Reg> {
        let mut regs: Vec<Reg> = self.fl.tir.unwinds[u as usize]
            .iter()
            .map(|p| p.reg)
            .collect();
        regs.sort_unstable();
        regs.dedup();
        regs
    }

    /// Goes to the unwind when the status `st` is not 0.
    fn on_status(&mut self, st: V) {
        let go = self.b.create_block();
        let u = self.unwind_block();
        self.b.ins().brif(st, u, &[], go, &[]);
        self.b.switch_to_block(go);
    }

    // ----- counts -----

    /// One more count of the block whose address is `p` (maybe null), a
    /// block of type `t`. Counts are signed (spec/typed.md §4.5): above
    /// zero, a plain load, add and store; below zero (shared between
    /// threads), atomic; zero (immortal), nothing.
    fn retain(&mut self, p: V, t: TypeId) {
        let first = self.often_immortal(t);
        self.when(p, |g| g.retain_at_as(p, false, first));
    }

    /// Whether blocks of type `t` are often immortal (zero), so that their
    /// counts test for that first, in one branch: the empty list (every
    /// `[]`), the blocks of options without fields of a choice with fields
    /// ([`crate::typed::mem::Fixed`]). Other blocks are immortal only when
    /// they are a kept program's constants: they test for being counted
    /// by one thread first, as before.
    fn often_immortal(&self, t: TypeId) -> bool {
        matches!(self.l.get(t).kind, Kind::List { .. } | Kind::Variant(_))
    }

    /// [`Gen::retain`] of a block that is there: its count is at `p`.
    fn retain_at(&mut self, p: V) {
        self.retain_at_cold(p, false)
    }

    /// [`Gen::retain_at`], all of it cold with `cold`.
    fn retain_at_cold(&mut self, p: V, cold: bool) {
        self.retain_at_as(p, cold, false)
    }

    /// [`Gen::retain_at_cold`], testing for an immortal count first with
    /// `immortal_first` ([`Gen::often_immortal`]).
    fn retain_at_as(&mut self, p: V, cold: bool, immortal_first: bool) {
        let local = self.b.create_block();
        let other = self.b.create_block();
        let shared = self.b.create_block();
        let done = self.b.create_block();
        let c = self.b.ins().load(I64, mem(), p, 0);
        if immortal_first {
            // Nothing, one branch; else above zero or below.
            let counted = self.b.create_block();
            self.b.ins().brif(c, counted, &[], done, &[]);
            self.b.switch_to_block(counted);
            if cold {
                self.b.set_cold_block(counted);
            }
            let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, c, 0);
            self.b.ins().brif(neg, shared, &[], local, &[]);
        } else {
            let pos = self.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, c, 0);
            self.b.ins().brif(pos, local, &[], other, &[]);
        }
        self.b.switch_to_block(local);
        if cold {
            self.b.set_cold_block(local);
        }
        let c1 = self.b.ins().iadd_imm_s(c, 1);
        self.b.ins().store(mem(), c1, p, 0);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(other);
        self.b.set_cold_block(other);
        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, c, 0);
        self.b.ins().brif(neg, shared, &[], done, &[]);
        self.b.switch_to_block(shared);
        self.b.set_cold_block(shared);
        let minus = self.iconst(-1);
        self.b
            .ins()
            .atomic_rmw(I64, mem(), AtomicRmwOp::Add, p, minus);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        if cold {
            self.b.set_cold_block(done);
        }
    }

    /// One count less of the block whose address is `p` (maybe null), of a
    /// value of type `t`: freed with its last ([`Gen::retain`]). Inline
    /// only the usual case, a count above 1 taken down by one (and, first,
    /// a null address, and for a type whose blocks are often immortal, a
    /// count of 0); anything else, a block held once (freed), shared
    /// between threads or immortal, by the kernel ([`K::Release`]), one
    /// function for every type, rather than those paths inline for each
    /// (spec/typed.md §6.67).
    fn release(&mut self, p: V, t: TypeId) {
        let nonnull = self.b.create_block();
        let local = self.b.create_block();
        let other = self.b.create_block();
        let done = self.b.create_block();
        self.b.ins().brif(p, nonnull, &[], done, &[]);
        self.b.switch_to_block(nonnull);
        let c = self.b.ins().load(I64, mem(), p, 0);
        if self.often_immortal(t) {
            // Immortal (zero) first: nothing, one branch.
            let counted = self.b.create_block();
            self.b.ins().brif(c, counted, &[], done, &[]);
            self.b.switch_to_block(counted);
        }
        let more = self.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, c, 1);
        self.b.ins().brif(more, local, &[], other, &[]);
        self.b.switch_to_block(local);
        let c1 = self.b.ins().iadd_imm_s(c, -1);
        self.b.ins().store(mem(), c1, p, 0);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(other);
        self.b.set_cold_block(other);
        let ty = self.iconst(i64::from(t.0));
        self.call_kernel(K::Release, &[self.ctx, ty, p]);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
    }

    /// The arena's list of blocks of size class `c`: where its first block
    /// and its length are, from the arena's address.
    fn arena_at(c: usize) -> (i32, i32) {
        ((Arena::HEADS + 8 * c) as i32, (Arena::LENS + 8 * c) as i32)
    }

    /// A new block of `size` bytes, zeroed, counted once: the first of the
    /// thread's arena's list of its size when there is one (spec/typed.md
    /// §6.20), else carved from the room left in the arena's chunk (zeroed,
    /// never handed out: §6.23), else from the kernel.
    fn new_block(&mut self, size: usize) -> V {
        self.new_block_as(size, true)
    }

    /// [`Gen::new_block`], its bytes after the count zeroed only with
    /// `zero` (else the caller writes every one of them).
    fn new_block_as(&mut self, size: usize, zero: bool) -> V {
        let n = self.iconst(size as i64);
        let Some(c) = Arena::class(size).filter(|_| size <= INLINE_BLOCK) else {
            return self
                .call_kernel(K::NewBlock, &[self.ctx, n])
                .expect("a block");
        };
        let (heads, lens) = Self::arena_at(c);
        let check = self.b.create_block();
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.b.create_block();
        self.b.append_block_param(done, I64);
        let arena = self.b.ins().load(I64, mem(), self.ctx, CTX_ARENA);
        self.b.ins().brif(arena, check, &[], slow, &[]);
        self.b.switch_to_block(check);
        let carve = self.b.create_block();
        let b = self.b.ins().load(I64, mem(), arena, heads);
        self.b.ins().brif(b, fast, &[], carve, &[]);
        // The list empty: from the chunk, when `c` words are left in it.
        self.b.switch_to_block(carve);
        let bump = self.b.ins().load(I64, mem(), arena, Arena::BUMP as i32);
        let end = self.b.ins().load(I64, mem(), arena, Arena::END as i32);
        let left = self.b.ins().isub(end, bump);
        let fits = self
            .b
            .ins()
            .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, left, (c * 8) as i64);
        let carved = self.b.create_block();
        self.b.ins().brif(fits, carved, &[], slow, &[]);
        self.b.switch_to_block(carved);
        let next = self.b.ins().iadd_imm_s(bump, (c * 8) as i64);
        self.b.ins().store(mem(), next, arena, Arena::BUMP as i32);
        let one = self.iconst(1);
        self.b.ins().store(mem(), one, bump, 0);
        if cfg!(debug_assertions) {
            self.call_kernel(K::Track, &[bump, one]);
        }
        self.b.ins().jump(done, &[bump.into()]);
        self.b.switch_to_block(fast);
        let next = self.b.ins().load(I64, mem(), b, 0);
        self.b.ins().store(mem(), next, arena, heads);
        let len = self.b.ins().load(I64, mem(), arena, lens);
        let len = self.b.ins().iadd_imm_s(len, -1);
        self.b.ins().store(mem(), len, arena, lens);
        let one = self.iconst(1);
        self.b.ins().store(mem(), one, b, 0);
        if zero {
            let z = self.iconst(0);
            for at in (8..c * 8).step_by(8) {
                self.b.ins().store(mem(), z, b, at as i32);
            }
        }
        if cfg!(debug_assertions) {
            self.call_kernel(K::Track, &[b, one]);
        }
        self.b.ins().jump(done, &[b.into()]);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        let b = self
            .call_kernel(K::NewBlock, &[self.ctx, n])
            .expect("a block");
        self.b.ins().jump(done, &[b.into()]);
        self.b.switch_to_block(done);
        self.b.block_params(done)[0]
    }

    /// One more count (`dup`) or one less of each pointer of the value of
    /// type `t` at `loc`.
    fn count(&mut self, t: TypeId, loc: Loc, dup: bool) {
        let ptrs = &self.l.get(t).pointers;
        if ptrs.is_empty() {
            return;
        }
        // A register of one word that is a block's address: counted from
        // the machine register.
        if let (Loc::Reg(r), [Ptr::Block(0, bt)]) = (loc, &ptrs[..])
            && self.var(r).is_some()
        {
            let w = self.get(r);
            match dup {
                true => self.retain(w, *bt),
                false => self.release(w, *bt),
            }
            self.counts.inline += 1;
            return;
        }
        self.count_ptrs(ptrs, loc, dup);
        self.counts.inline += 1;
    }

    /// One word at `loc`.
    fn word_at(&mut self, loc: Loc) -> V {
        self.read(loc, &[(0, I64)])[0].1
    }

    /// The address of `loc` in memory, written to the frame first when it
    /// is in a register held in machine registers ([`Gen::place`]): for
    /// the kernel to read it there.
    fn address(&mut self, loc: Loc) -> V {
        let (a, o) = self.place(loc);
        self.b.ins().iadd_imm_s(a, i64::from(o))
    }

    /// [`Gen::count`] of pointers `ptrs` of a value at `loc`. The bytes are
    /// read where they are (in machine registers or in memory); a register
    /// held in machine registers is written to the frame only on the way
    /// to the kernel, which reads them there.
    fn count_ptrs(&mut self, ptrs: &[Ptr], loc: Loc, dup: bool) {
        for p in ptrs.iter() {
            match *p {
                Ptr::Block(off, bt) => {
                    let w = self.word_at(shift(loc, off as i32));
                    match dup {
                        true => self.retain(w, bt),
                        false => self.release(w, bt),
                    }
                }
                Ptr::Text(off) => {
                    // Shared when its data word is neither null (kept in
                    // place) nor 1 (`missing`).
                    let t = shift(loc, off as i32);
                    let data = self.word_at(shift(t, TEXT_DATA_AT as i32));
                    let shared = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, data, 1);
                    // Its string's count is the first word there
                    // (`value::count`): a copy is counted inline; a drop
                    // of an immortal string (a constant) is nothing, of
                    // another one through the kernel (which may free it).
                    self.when(shared, |g| {
                        if dup {
                            g.retain_at(data);
                        } else {
                            let c = g.b.ins().load(I64, mem(), data, 0);
                            g.when(c, |g| {
                                let at = g.address(t);
                                g.call_kernel(K::TextDrop, &[at]);
                            });
                        }
                    });
                }
                Ptr::Extra(off) => {
                    // Null but for a record given fields its type does not
                    // declare.
                    let x = shift(loc, off as i32);
                    let w = self.word_at(x);
                    // A copy counts its block here, as a block's: no call
                    // in the way of a loop's registers (spec/typed.md
                    // §6.26).
                    // Both cold: the word is null but for a record given
                    // fields its type does not declare, and the code that
                    // follows is the one laid out next (spec/typed.md §6.33).
                    if dup {
                        self.when_cold(w, true, |g| g.retain_at_cold(w, true));
                        continue;
                    }
                    let how = ptr::DROP_EXTRA;
                    self.when_cold(w, true, |g| {
                        let at = g.address(x);
                        let how = g.iconst(how);
                        let z = g.iconst(0);
                        g.call_kernel(K::Ptr, &[g.ctx, how, at, z]);
                    });
                }
                Ptr::Choice(off) => {
                    // An option is an odd word; an answer outside the list
                    // the address of a counted block.
                    let x = shift(loc, off as i32);
                    let w = self.word_at(x);
                    let odd = self.b.ins().band_imm_s(w, 1);
                    let even = self.b.ins().icmp_imm_s(IntCC::Equal, odd, 0);
                    let set = self.b.ins().icmp_imm_s(IntCC::NotEqual, w, 0);
                    let block = self.b.ins().band(even, set);
                    let how = if dup {
                        ptr::DUP_CHOICE
                    } else {
                        ptr::DROP_CHOICE
                    };
                    self.when(block, |g| {
                        let at = g.address(x);
                        let how = g.iconst(how);
                        let z = g.iconst(0);
                        g.call_kernel(K::Ptr, &[g.ctx, how, at, z]);
                    });
                }
                Ptr::Dyn(off) => {
                    let at = self.address(shift(loc, off as i32));
                    let how = self.iconst(if dup { ptr::DUP_DYN } else { ptr::DROP_DYN });
                    let z = self.iconst(0);
                    self.call_kernel(K::Ptr, &[self.ctx, how, at, z]);
                }
                Ptr::Guarded { flag, at, inner } => {
                    let f = self.read(shift(loc, flag as i32), &[(0, I8)])[0].1;
                    let there = self.b.ins().icmp_imm_s(IntCC::Equal, f, 0);
                    let inner = &self.l.get(inner).pointers;
                    self.when(there, |g| g.count_ptrs(inner, shift(loc, at as i32), dup));
                }
            }
        }
    }

    /// Stores `n` zero bytes at `at`.
    fn zero_at(&mut self, at: Loc, n: usize) {
        self.store_words(at, &vec![0; n.div_ceil(8)], n);
    }

    /// Runs what `f` emits when `cond` (an integer) is not zero.
    fn when(&mut self, cond: V, f: impl FnOnce(&mut Self)) {
        self.when_cold(cond, false, f)
    }

    /// [`Gen::when`], its code a cold block (or blocks) with `cold`.
    fn when_cold(&mut self, cond: V, cold: bool, f: impl FnOnce(&mut Self)) {
        let then = self.b.create_block();
        let done = self.b.create_block();
        self.b.ins().brif(cond, then, &[], done, &[]);
        self.b.switch_to_block(then);
        if cold {
            self.b.set_cold_block(then);
        }
        f(self);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
    }

    // ----- instructions -----

    /// Runs instruction number [`Gen::at`] in the typed engine: the
    /// registers it reads written to the frame first, those it reads or
    /// writes read back after.
    fn slow(&mut self, i: &Inst) {
        self.slow.push(self.at);
        let at = self.iconst(i64::from(self.at));
        self.through_kernel(i, K::Slow, &[at]);
    }

    /// Runs `i` with kernel function `k`, given the context, the flow's
    /// `Env`, its frame and `more`: the registers `i` reads written to the
    /// frame first, those it reads or writes read back after, as
    /// [`Gen::slow`] does. `k` gives a status.
    fn through_kernel(&mut self, i: &Inst, k: K, more: &[V]) {
        let regs = std::cell::RefCell::new(vec![]);
        self.fl
            .tir
            .defs_uses(i, &mut |r| regs.borrow_mut().push(r), &mut |r| {
                regs.borrow_mut().push(r)
            });
        let mut regs = regs.into_inner();
        regs.sort_unstable();
        regs.dedup();
        for &r in &regs {
            self.spill_frame(r);
        }
        // What the typed engine runs reads the depth there.
        self.tell_depth();
        let fr = self.fr();
        let mut args = vec![self.ctx, self.env, fr];
        args.extend_from_slice(more);
        let st = self.call_kernel(k, &args).expect("a status");
        self.on_status(st);
        for &r in &regs {
            self.reload(r);
            self.take_from_frame(r);
        }
        self.counts.kernel += 1;
    }

    fn inst(&mut self, i: &Inst) {
        match *i {
            Inst::Const { dst, k } => return self.konst(dst, k),
            Inst::Copy { dst, src } | Inst::Move { dst, src } => {
                let n = self.size(dst);
                self.transfer(Loc::Reg(dst), Loc::Reg(src), n);
            }
            Inst::Convert { dst, src, how, .. } => match how {
                Conv::IntToNum => {
                    let n = self.get(src);
                    let tag = self.b.ins().iconst(I8, i64::from(NUMBER_WHOLE));
                    self.fstore_at(tag, dst, 0);
                    self.fstore_at(n, dst, 8);
                }
                Conv::Some => {
                    let n = self.size(src);
                    match self.kind(dst) {
                        Kind::Optional {
                            niche: Niche::Flag { flag, at },
                            ..
                        } => {
                            let (flag, at) = (*flag as i32, *at as i32);
                            self.transfer(Loc::In(dst, at), Loc::Reg(src), n);
                            let z = self.b.ins().iconst(I8, 0);
                            self.fstore_at(z, dst, flag);
                        }
                        _ => self.transfer(Loc::Reg(dst), Loc::Reg(src), n),
                    }
                }
                Conv::Widen => {
                    let (a, b) = (self.ty(src), self.ty(dst));
                    if !super::super::widen::widens_natively(self.l, a, b) {
                        return self.slow(i);
                    }
                    match self.record_moves(a, b) {
                        Some(moves) => self.widen_record(dst, src, a, b, &moves),
                        None => self.widen_by_kernel(dst, src),
                    }
                }
            },
            Inst::Narrow { dst, src, why, .. } => {
                let Some(missing) = self.is_missing(src) else {
                    return self.slow(i);
                };
                let ok = self.b.ins().icmp_imm_s(IntCC::Equal, missing, 0);
                let (what, a) = match why {
                    0 => (fail::THERE, 0),
                    k => (fail::TEXT, i64::from(k)),
                };
                let a = self.iconst(a);
                self.check(ok, what, a, a);
                let n = self.size(dst);
                match self.kind(src) {
                    Kind::Optional {
                        niche: Niche::Flag { at, .. },
                        ..
                    } => {
                        let at = *at as i32;
                        self.transfer(Loc::Reg(dst), Loc::In(src, at), n);
                    }
                    _ => self.transfer(Loc::Reg(dst), Loc::Reg(src), n),
                }
            }
            // A loop's step: no overflow to check (lowering makes it only
            // where the counter is below a bound).
            Inst::Int {
                op: IntOp::Step,
                dst,
                a,
                b,
            } => {
                let r = match self.const_ints[b as usize] {
                    Some(c) => {
                        let x = self.get(a);
                        self.b.ins().iadd_imm_s(x, c)
                    }
                    None => {
                        let (x, y) = (self.get(a), self.get(b));
                        self.b.ins().iadd(x, y)
                    }
                };
                self.set(dst, r);
            }
            // `x + c` and `x - c` of a constant: too large exactly when the
            // result is past `x` the wrong way (a compare and a branch the
            // machine fuses, where the overflow flag is not branched on).
            Inst::Int { op, dst, a, b }
                if matches!(op, IntOp::Add | IntOp::Sub)
                    && (self.const_ints[b as usize].is_some()
                        || (op == IntOp::Add && self.const_ints[a as usize].is_some())) =>
            {
                let (x, c) = match self.const_ints[b as usize] {
                    Some(c) => (a, c),
                    None => (b, self.const_ints[a as usize].expect("a constant")),
                };
                let x = self.get(x);
                let (r, up) = match op {
                    IntOp::Add => (self.b.ins().iadd_imm_s(x, c), c >= 0),
                    _ => {
                        let y = self.iconst(c);
                        (self.b.ins().isub(x, y), c < 0)
                    }
                };
                if c != 0 {
                    // Going up, the result is less than `x` only when it
                    // wrapped; going down, more.
                    let cc = if up {
                        IntCC::SignedGreaterThanOrEqual
                    } else {
                        IntCC::SignedLessThanOrEqual
                    };
                    let ok = self.b.ins().icmp(cc, r, x);
                    let z = self.iconst(0);
                    self.check(ok, fail::TOO_LARGE, z, z);
                }
                self.set(dst, r);
            }
            // The integers as bits (spec/system.md §4): one instruction
            // each; a shift or rotation checks that it moves the bits by 0
            // to 63 places (by a constant, when it is lowered).
            Inst::Int { op, dst, a, b } if op.is_bits() => {
                let x = self.get(a);
                let k = self.const_ints[b as usize];
                let r = match op {
                    IntOp::And => match k {
                        Some(c) => self.b.ins().band_imm_s(x, c),
                        None => {
                            let y = self.get(b);
                            self.b.ins().band(x, y)
                        }
                    },
                    IntOp::Or => match k {
                        Some(c) => self.b.ins().bor_imm_s(x, c),
                        None => {
                            let y = self.get(b);
                            self.b.ins().bor(x, y)
                        }
                    },
                    IntOp::Xor => match k {
                        Some(-1) => self.b.ins().bnot(x),
                        Some(c) => self.b.ins().bxor_imm_s(x, c),
                        None => {
                            let y = self.get(b);
                            self.b.ins().bxor(x, y)
                        }
                    },
                    IntOp::WrapAdd => {
                        let y = self.get(b);
                        self.b.ins().iadd(x, y)
                    }
                    IntOp::WrapSub => {
                        let y = self.get(b);
                        self.b.ins().isub(x, y)
                    }
                    IntOp::WrapMul => {
                        let y = self.get(b);
                        self.b.ins().imul(x, y)
                    }
                    _ => {
                        let y = match k {
                            Some(c) if (0..64).contains(&c) => self.iconst(c),
                            _ => {
                                let y = self.get(b);
                                let ok = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, y, 64);
                                let which = self.iconst(match op {
                                    IntOp::Shl => 0,
                                    IntOp::Shr => 1,
                                    IntOp::Rotl => 2,
                                    _ => 3,
                                });
                                self.check(ok, fail::SHIFT, which, y);
                                y
                            }
                        };
                        match op {
                            IntOp::Shl => self.b.ins().ishl(x, y),
                            IntOp::Shr => self.b.ins().ushr(x, y),
                            IntOp::Rotl => self.b.ins().rotl(x, y),
                            _ => self.b.ins().rotr(x, y),
                        }
                    }
                };
                self.set(dst, r);
            }
            Inst::Int { op, dst, a, b } if matches!(op, IntOp::Add | IntOp::Sub | IntOp::Mul) => {
                let (x, y) = (self.get(a), self.get(b));
                let (r, over) = match op {
                    IntOp::Add => self.b.ins().sadd_overflow(x, y),
                    IntOp::Sub => self.b.ins().ssub_overflow(x, y),
                    _ => self.b.ins().smul_overflow(x, y),
                };
                let ok = self.b.ins().icmp_imm_s(IntCC::Equal, over, 0);
                let z = self.iconst(0);
                self.check(ok, fail::TOO_LARGE, z, z);
                self.set(dst, r);
            }
            Inst::Neg { dst, a } if matches!(self.kind(a), Kind::Integer) => {
                // The least integer has no opposite: too large.
                let x = self.get(a);
                let z = self.iconst(0);
                let (r, over) = self.b.ins().ssub_overflow(z, x);
                let ok = self.b.ins().icmp_imm_s(IntCC::Equal, over, 0);
                self.check(ok, fail::TOO_LARGE, z, z);
                self.set(dst, r);
            }
            // `div` and `rem` by a constant above zero: no division by
            // zero, no overflow; by a power of two, a shift or a mask (which
            // round down already).
            Inst::Int { op, dst, a, b } if self.const_ints[b as usize].is_some_and(|c| c > 0) => {
                let c = self.const_ints[b as usize].expect("a constant");
                let x = self.get(a);
                let v = if c.count_ones() == 1 {
                    match op {
                        IntOp::Div => self.b.ins().sshr_imm_u(x, i64::from(c.trailing_zeros())),
                        _ => self.b.ins().band_imm_s(x, c - 1),
                    }
                } else {
                    let y = self.iconst(c);
                    let q = self.b.ins().sdiv(x, y);
                    let qc = self.b.ins().imul_imm_s(q, c);
                    let r = self.b.ins().isub(x, qc);
                    // Rounded down: a remainder below zero (the divisor is
                    // above), one less, and the divisor added.
                    let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
                    match op {
                        IntOp::Div => {
                            let q1 = self.b.ins().iadd_imm_s(q, -1);
                            self.b.ins().select(neg, q1, q)
                        }
                        _ => {
                            let rc = self.b.ins().iadd_imm_s(r, c);
                            self.b.ins().select(neg, rc, r)
                        }
                    }
                };
                self.set(dst, v);
            }
            Inst::Int { op, dst, a, b } => {
                // `div` and `rem`, rounded down (as `div_rem`).
                let (x, y) = (self.get(a), self.get(b));
                let nonzero = self.b.ins().icmp_imm_s(IntCC::NotEqual, y, 0);
                let which = self.iconst(i64::from(op == IntOp::Rem));
                self.check(nonzero, fail::DIV_ZERO, which, which);
                let least = self.b.ins().icmp_imm_s(IntCC::Equal, x, i64::MIN);
                let minus = self.b.ins().icmp_imm_s(IntCC::Equal, y, -1);
                let over = self.b.ins().band(least, minus);
                let ok = self.b.ins().icmp_imm_s(IntCC::Equal, over, 0);
                let z = self.iconst(0);
                self.check(ok, fail::TOO_LARGE, z, z);
                let q = self.b.ins().sdiv(x, y);
                let r = self.b.ins().srem(x, y);
                // Rounded down: when the remainder's sign is not the
                // divisor's, one less, and the divisor added.
                let rnz = self.b.ins().icmp_imm_s(IntCC::NotEqual, r, 0);
                let signs = self.b.ins().bxor(r, y);
                let differ = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, signs, 0);
                let fix = self.b.ins().band(rnz, differ);
                let fix = self.b.ins().uextend(I64, fix);
                let v = match op {
                    IntOp::Div => self.b.ins().isub(q, fix),
                    _ => {
                        let add = self.b.ins().imul(fix, y);
                        self.b.ins().iadd(r, add)
                    }
                };
                self.set(dst, v);
            }
            Inst::ICmp {
                op,
                exact,
                dst,
                a,
                b,
            } => {
                let (x, y) = (self.get(a), self.get(b));
                let c = if exact {
                    self.b.ins().icmp(int_cc(op), x, y)
                } else {
                    let fx = self.b.ins().fcvt_from_sint(types::F64, x);
                    let fy = self.b.ins().fcvt_from_sint(types::F64, y);
                    self.b.ins().fcmp(float_cc(op), fx, fy)
                };
                self.set(dst, c);
            }
            Inst::Eq { dst, a, b, ne } => {
                let same = match self.kind(a) {
                    Kind::Text => self.text_eq(a, b),
                    Kind::Integer => {
                        let (x, y) = (self.get(a), self.get(b));
                        let fx = self.b.ins().fcvt_from_sint(types::F64, x);
                        let fy = self.b.ins().fcvt_from_sint(types::F64, y);
                        self.b.ins().fcmp(FloatCC::Equal, fx, fy)
                    }
                    Kind::YesNo => {
                        let (x, y) = (self.get(a), self.get(b));
                        self.b.ins().icmp(IntCC::Equal, x, y)
                    }
                    _ => return self.slow(i),
                };
                let v = if ne {
                    self.b.ins().bxor_imm_s(same, 1)
                } else {
                    same
                };
                self.set(dst, v);
            }
            Inst::Not { dst, a } => {
                let x = self.get(a);
                let v = self.b.ins().icmp_imm_s(IntCC::Equal, x, 0);
                self.set(dst, v);
            }
            Inst::IsMissing { dst, src } => {
                let Some(v) = self.is_missing(src) else {
                    return self.slow(i);
                };
                self.set(dst, v);
            }
            Inst::IsOption { dst, src, option } => {
                let v = match self.kind(src) {
                    // In place, the option word is a choice's, first.
                    Kind::Variant(v) if !v.in_place => {
                        let b = self.get(src);
                        let o = self.b.ins().load(I64, mem(), b, VARIANT_FIELDS as i32);
                        self.b.ins().icmp_imm_s(IntCC::Equal, o, i64::from(option))
                    }
                    _ => {
                        let w = self.get(src);
                        let o = (i64::from(option) << 1) | 1;
                        self.b.ins().icmp_imm_s(IntCC::Equal, w, o)
                    }
                };
                self.set(dst, v);
            }
            Inst::Len { dst, src } => match self.kind(src) {
                Kind::List { .. } => {
                    let b = self.get(src);
                    let n = self.b.ins().load(I64, mem(), b, LIST_LEN as i32);
                    self.set(dst, n);
                }
                // Bytes are laid out as text with one character a byte
                // (spec/system.md §5.5).
                Kind::Text | Kind::Bytes => {
                    let n = self.text_len(src);
                    self.set(dst, n);
                }
                _ => return self.slow(i),
            },
            Inst::Record { dst, rec } => {
                let info = &self.fl.tir.records[rec as usize];
                match (self.kind(dst), info.option) {
                    (Kind::Record { body, boxed: false }, _) => {
                        // Given back at once: made where the caller asked
                        // for it (every value read before anything is
                        // written, so one may be in that room).
                        if self.ret_out == Some(dst) {
                            let out = self.out;
                            self.record_body(Loc::At(out, 0), body, rec, false);
                            self.built_out = true;
                        } else {
                            self.record_body(Loc::Reg(dst), body, rec, false);
                        }
                    }
                    (Kind::Record { body, boxed: true }, _) => {
                        // Every byte of the body written: not zeroed first.
                        let b = self.new_block_as(HEAD + body.size, false);
                        self.record_body(Loc::At(b, HEAD as i32), body, rec, false);
                        self.set(dst, b);
                    }
                    // A choice with fields kept in place: its body, every
                    // byte written, then its option word over the zeros of
                    // that word.
                    (Kind::Variant(v), Some(o)) if v.in_place => {
                        let ob = &v.options[o as usize].body;
                        self.record_body(Loc::Reg(dst), ob, rec, false);
                        self.store_words(Loc::Reg(dst), &[v.option_word(o)], 8);
                    }
                    // An option with fields of a choice with fields: a block
                    // of its option's number, then its fields (an option
                    // without fields is a block the layouts keep: the
                    // typed engine gives it).
                    (Kind::Variant(v), Some(o))
                        if !v.options[o as usize].body.fields.is_empty() =>
                    {
                        let ob = &v.options[o as usize].body;
                        // Every byte of the body written (the option's
                        // number last, over the zeros of its word).
                        let b = self.new_block_as(HEAD + ob.size, false);
                        self.record_body(Loc::At(b, HEAD as i32), ob, rec, false);
                        let w = self.iconst(i64::from(o));
                        self.b.ins().store(mem(), w, b, VARIANT_FIELDS as i32);
                        self.set(dst, b);
                    }
                    // An option without fields: the block the layouts keep
                    // for it (never counted), from the kernel.
                    (Kind::Variant(v), Some(o)) if v.options[o as usize].fixed.is_some() => {
                        let which = (i64::from(self.ty(dst).0) << 32) | i64::from(o);
                        let which = self.iconst(which);
                        let b = self
                            .call_kernel(K::OptionBlock, &[self.ctx, which])
                            .expect("a block");
                        self.set(dst, b);
                    }
                    _ => return self.slow(i),
                }
            }
            Inst::Field { dst, src, field } | Inst::Take { dst, src, field } => {
                let Kind::Record { body, boxed } = self.kind(src) else {
                    unreachable!("a record")
                };
                let f = &body.fields[field as usize];
                let n = self.size(dst);
                if *boxed {
                    let b = self.get(src);
                    let off = (HEAD + f.offset) as i32;
                    self.transfer(Loc::Reg(dst), Loc::At(b, off), n);
                } else {
                    self.transfer(Loc::Reg(dst), Loc::In(src, f.offset as i32), n);
                }
            }
            Inst::Lift { dst, src, field } => {
                let Kind::Record { body, boxed } = self.kind(src) else {
                    unreachable!("a record")
                };
                let f = &body.fields[field as usize];
                let n = self.size(dst);
                if !*boxed {
                    // Kept in place: the register alone holds it, so the
                    // field is handed over and left zero.
                    let off = f.offset as i32;
                    self.transfer(Loc::Reg(dst), Loc::In(src, off), n);
                    self.zero_at(Loc::In(src, off), n);
                    self.counts.inline += 1;
                    return;
                }
                let (fty, off) = (f.ty, (HEAD + f.offset) as i32);
                let b = self.get(src);
                self.transfer(Loc::Reg(dst), Loc::At(b, off), n);
                // Held once: the field handed over, left zero; else copied.
                let c = self.b.ins().load(I64, mem(), b, 0);
                let once = self.b.ins().icmp_imm_s(IntCC::Equal, c, 1);
                let take = self.b.create_block();
                let copy = self.b.create_block();
                let done = self.b.create_block();
                self.b.ins().brif(once, take, &[], copy, &[]);
                self.b.switch_to_block(take);
                self.zero_at(Loc::At(b, off), n);
                self.b.ins().jump(done, &[]);
                self.b.switch_to_block(copy);
                self.count(fty, Loc::Reg(dst), true);
                self.b.ins().jump(done, &[]);
                self.b.switch_to_block(done);
            }
            Inst::OptionField {
                dst,
                src,
                option,
                field,
                check,
            } => {
                let Kind::Variant(v) = self.kind(src) else {
                    unreachable!("a choice with fields")
                };
                let f = &v.options[option as usize].body.fields[field as usize];
                if v.in_place {
                    // In the register: its option word, then the field.
                    if check {
                        let w = self.fload(I64, src, 0);
                        let ok =
                            self.b
                                .ins()
                                .icmp_imm_s(IntCC::Equal, w, v.option_word(option) as i64);
                        let r = self.iconst(i64::from(src));
                        let w = self.iconst((i64::from(option) << 32) | i64::from(field));
                        self.check(ok, fail::OPTION, r, w);
                    }
                    let n = self.size(dst);
                    self.transfer(Loc::Reg(dst), Loc::In(src, f.offset as i32), n);
                    return;
                }
                let b = self.get(src);
                if check {
                    let o = self.b.ins().load(I64, mem(), b, VARIANT_FIELDS as i32);
                    let ok = self.b.ins().icmp_imm_s(IntCC::Equal, o, i64::from(option));
                    let r = self.iconst(i64::from(src));
                    let w = self.iconst((i64::from(option) << 32) | i64::from(field));
                    self.check(ok, fail::OPTION, r, w);
                }
                let n = self.size(dst);
                let off = (HEAD + f.offset) as i32;
                self.transfer(Loc::Reg(dst), Loc::At(b, off), n);
            }
            Inst::With {
                dst,
                src,
                field,
                val,
                ..
            } => match self.kind(src) {
                Kind::Record { body, boxed: false } => {
                    self.with_in_place(dst, src, body, field, val)
                }
                Kind::Record { body, boxed: true } => {
                    self.with_boxed(i, dst, src, body, field, val)
                }
                _ => return self.slow(i),
            },
            Inst::List { dst, items } => {
                // A new block of the items, moved in (the empty list is the
                // context's).
                let Kind::List { item } = self.kind(dst) else {
                    unreachable!("a list")
                };
                let size = self.l.get(*item).size;
                let items = &self.fl.tir.lists[items as usize];
                if items.is_empty() {
                    let v = self.b.ins().load(I64, mem(), self.ctx, CTX_EMPTY_LIST);
                    self.set(dst, v);
                } else {
                    let n = items.len();
                    let b = self.new_block(LIST_ITEMS + n * size);
                    let len = self.iconst(n as i64);
                    self.b.ins().store(mem(), len, b, LIST_LEN as i32);
                    self.b.ins().store(mem(), len, b, LIST_CAP as i32);
                    for (k, &r) in items.iter().enumerate() {
                        let at = (LIST_ITEMS + k * size) as i32;
                        self.transfer(Loc::At(b, at), Loc::Reg(r), size);
                    }
                    self.set(dst, b);
                }
            }
            Inst::Push { list, val, .. } if self.roomy_lists.iter().any(|l| l.0 == list) => {
                let len = self.roomy_lists.iter().find(|l| l.0 == list).map(|l| l.1);
                self.push_known(list, val, len.expect("a list"));
            }
            Inst::Push { list, val, .. } => match self.runs[self.in_block] {
                0 => self.push(i, list, val),
                IN_RUN => self.push_in_run(list, val),
                n => {
                    self.room(list, n);
                    self.push_in_run(list, val);
                }
            },
            Inst::Reserve {
                list,
                lo,
                hi,
                times,
            } => {
                let t = self.iconst((i64::from(times) << 32) | i64::from(self.ty(list).0));
                let (lo, hi) = (self.get(lo), self.get(hi));
                self.spill(list);
                let lp = self.addr(list);
                self.call_kernel(K::Reserve, &[self.ctx, t, lp, lo, hi]);
                self.reload(list);
                self.counts.kernel += 1;
            }
            Inst::Kernel { f, dst, args } => {
                let a = &self.fl.tir.lists[args as usize];
                match f {
                    KFn::PartText => self.part_text(dst, a[0], a[1], a[2]),
                    KFn::Normalize => {
                        // A text kept in place, all ASCII (a name the lexer
                        // reads), is its own normal form: copied here, as the
                        // kernel would (nothing to count); else the kernel.
                        let t = a[0];
                        let w0 = self.fload(I64, t, 0);
                        let data = self.fload(I64, t, TEXT_DATA_AT as i32);
                        let bytes = self.b.ins().band_imm_s(w0, 0xff);
                        let chars = self.b.ins().ushr_imm_u(w0, 8);
                        let chars = self.b.ins().band_imm_s(chars, 0xff);
                        let ascii = self.b.ins().icmp(IntCC::Equal, bytes, chars);
                        let inline = self.b.ins().icmp_imm_s(IntCC::Equal, data, 0);
                        let fast_ok = self.b.ins().band(ascii, inline);
                        let fast = self.b.create_block();
                        let slow = self.b.create_block();
                        let done = self.b.create_block();
                        self.b.ins().brif(fast_ok, fast, &[], slow, &[]);
                        self.b.switch_to_block(fast);
                        let w1 = self.fload(I64, t, 8);
                        self.fstore_at(w0, dst, 0);
                        self.fstore_at(w1, dst, 8);
                        self.fstore_at(data, dst, TEXT_DATA_AT as i32);
                        self.b.ins().jump(done, &[]);
                        self.b.switch_to_block(slow);
                        self.slow(i);
                        self.b.ins().jump(done, &[]);
                        self.b.switch_to_block(done);
                    }
                    KFn::CharacterCode => self.character_code(i, dst, a[0], args),
                    KFn::ByteAt => self.byte_at(i, dst, a[0], a[1], args),
                    KFn::Byte => self.byte(i, dst, a[0], args),
                    // `add b to buf`: straight to the kernel's function,
                    // `buf` handed over (appended in place when held once).
                    KFn::BytesConcat => {
                        let (x, y) = (self.addr_in(a[0]), self.addr_in(a[1]));
                        let d = self.addr_out(dst);
                        self.call_kernel(K::BytesConcat, &[d, x, y]);
                        self.reload(dst);
                        self.counts.kernel += 1;
                    }
                    KFn::IntAt(k)
                        if crate::runtime::bytes::IntKind::of_code(k).is_some_and(|k| !k.float) =>
                    {
                        self.int_at(i, dst, k, a[0], a[1], args)
                    }
                    KFn::SetIntAt(k)
                        if crate::runtime::bytes::IntKind::of_code(k).is_some_and(|k| !k.float) =>
                    {
                        self.set_int_at(i, dst, k, a[0], a[1], a[2], args)
                    }
                    KFn::SetItem if self.plain_items(a[0]) => {
                        self.set_item(i, dst, a[0], a[1], a[2], args)
                    }
                    KFn::ListConcat => self.list_concat(i, dst, a[0], a[1]),
                    KFn::First | KFn::Last => self.end_item(i, f, dst, a[0]),
                    KFn::IsLetter | KFn::IsNumeric | KFn::IsMark => {
                        let v = self.char_test(f, a[0]);
                        self.set(dst, v);
                    }
                    KFn::StartsWith | KFn::EndsWith | KFn::Contains => {
                        let (x, y) = (self.addr_in(a[0]), self.addr_in(a[1]));
                        let f = self.iconst(match f {
                            KFn::StartsWith => 0,
                            KFn::EndsWith => 1,
                            _ => 2,
                        });
                        let r = self.call_kernel(K::TextTest, &[x, y, f]).expect("a result");
                        let r = self.b.ins().ireduce(I8, r);
                        self.set(dst, r);
                    }
                    KFn::Concat => {
                        let (x, y) = (self.addr_in(a[0]), self.addr_in(a[1]));
                        let d = self.addr_out(dst);
                        self.call_kernel(K::Concat, &[d, x, y]);
                        self.reload(dst);
                    }
                    // Straight to the kernel's function, not through the
                    // typed engine: but for an empty separator, which it
                    // tells.
                    KFn::Split => {
                        let (x, y) = (self.addr_in(a[0]), self.addr_in(a[1]));
                        let d = self.addr_out(dst);
                        let done = self.call_kernel(K::Split, &[d, x, y]).expect("a result");
                        let slow = self.b.create_block();
                        let after = self.b.create_block();
                        self.b.ins().brif(done, after, &[], slow, &[]);
                        self.b.switch_to_block(slow);
                        self.slow(i);
                        self.b.ins().jump(after, &[]);
                        self.b.switch_to_block(after);
                        self.reload(dst);
                    }
                    KFn::Lines => {
                        let x = self.addr_in(a[0]);
                        let d = self.addr_out(dst);
                        self.call_kernel(K::Lines, &[d, x]);
                        self.reload(dst);
                    }
                    // `text_of` an integer and `integer_of` a text: straight
                    // to the kernel's function.
                    KFn::TextOf if matches!(self.kind(a[0]), Kind::Integer) => {
                        let n = self.get(a[0]);
                        let d = self.addr_out(dst);
                        self.call_kernel(K::TextOfInt, &[d, n]);
                        self.reload(dst);
                    }
                    KFn::IntegerOf
                        if matches!(self.kind(a[0]), Kind::Text)
                            && matches!(
                                self.kind(dst),
                                Kind::Optional {
                                    niche: Niche::Flag { .. },
                                    ..
                                }
                            ) =>
                    {
                        let Kind::Optional {
                            niche: Niche::Flag { flag, at },
                            ..
                        } = *self.kind(dst)
                        else {
                            unreachable!("an optional integer")
                        };
                        let shape = ((flag as i64) << 32) | at as i64;
                        let size = self.size(dst) as i64;
                        let x = self.addr_in(a[0]);
                        let d = self.addr_out(dst);
                        let shape = self.iconst(shape);
                        let size = self.iconst(size);
                        self.call_kernel(K::IntegerOf, &[d, x, shape, size]);
                        self.reload(dst);
                    }
                    _ => return self.kernel_apart(i, f, dst, args),
                }
            }
            Inst::Index { dst, list, at } => {
                let b = self.get(list);
                let n = self.b.ins().load(I64, mem(), b, LIST_LEN as i32);
                let k = self.get(at);
                let k0 = self.b.ins().iadd_imm_s(k, -1);
                let ok = self.b.ins().icmp(IntCC::UnsignedLessThan, k0, n);
                self.check(ok, fail::INDEX, k, n);
                self.item(dst, b, k0);
            }
            Inst::ItemAt { dst, list, at } => {
                let b = self.get(list);
                let k = self.get(at);
                self.item(dst, b, k);
            }
            Inst::Call { dst, call } => self.call(dst, call),
            Inst::TableGet { dst, table, key } => {
                let types = (i64::from(self.ty(table).0) << 32) | i64::from(self.ty(dst).0);
                let t = self.iconst(types);
                let b = self.get(table);
                let k = self.addr_in(key);
                let d = self.addr_out(dst);
                self.call_kernel(K::TableGet, &[self.ctx, t, b, k, d]);
                self.reload(dst);
            }
            Inst::TableHas { dst, table, key } => {
                let t = self.iconst(i64::from(self.ty(table).0));
                let b = self.get(table);
                let k = self.addr_in(key);
                let r = self
                    .call_kernel(K::TableHas, &[self.ctx, t, b, k])
                    .expect("a result");
                let r = self.b.ins().ireduce(I8, r);
                self.set(dst, r);
            }
            // Holds wherever it is: the flow runs on the typed engine where
            // it would not ([`Gen::deep_on_typed`]).
            Inst::Deep { .. } => {}
            Inst::Tick { counter, msg } => {
                let n = self.get(counter);
                let n = self.b.ins().iadd_imm_s(n, 1);
                self.set(counter, n);
                let ok = self.b.ins().icmp_imm_s(
                    IntCC::UnsignedLessThanOrEqual,
                    n,
                    self.fl.tir.max_repeat as i64,
                );
                let m = self.iconst(i64::from(msg));
                self.check(ok, fail::TEXT, m, m);
            }
            Inst::Dup { src } | Inst::Drop { src } if self.chars[src as usize] => {
                // Kept in place: nothing counted.
                return;
            }
            Inst::Dup { src } => {
                let t = self.ty(src);
                self.count(t, Loc::Reg(src), true);
                return;
            }
            Inst::Drop { src } => {
                let t = self.ty(src);
                self.count(t, Loc::Reg(src), false);
                return;
            }
            Inst::DropField { src, field } => {
                let Kind::Record { body, .. } = self.kind(src) else {
                    unreachable!("a record kept in place")
                };
                if field == EXTRA {
                    let x = body.extra.expect("an `extra` word");
                    self.count_ptrs(&[Ptr::Extra(x)], Loc::Reg(src), false);
                    self.counts.inline += 1;
                } else {
                    let f = &body.fields[field as usize];
                    self.count(f.ty, Loc::In(src, f.offset as i32), false);
                }
                return;
            }
            Inst::Together { .. } => unreachable!("flows with `together` are not compiled"),
            // Run by the kernel without the flow's TIR: the registers and
            // the number of the table's name given (spec/typed.md §6.51).
            Inst::TableSet {
                table,
                key,
                val,
                name,
                once,
            } => {
                let tk = self.iconst((i64::from(key) << 32) | i64::from(table));
                let vo = self.iconst((i64::from(once) << 32) | i64::from(val));
                let name = self.iconst(i64::from(name));
                return self.through_kernel(i, K::TableSet, &[tk, vo, name]);
            }
            _ => return self.slow(i),
        }
        self.counts.inline += 1;
    }

    /// `Inst::Kernel` that machine code does not do itself: run by the
    /// kernel ([`K::Kernel`]) with its registers given, so that the flow's
    /// TIR is not needed (spec/typed.md §6.51); through [`Gen::slow`] when
    /// they do not fit in a word.
    fn kernel_apart(&mut self, i: &Inst, f: KFn, dst: Reg, args: u32) {
        let a = &self.fl.tir.lists[args as usize];
        if a.len() > super::KERNEL_ARGS || a.iter().any(|&r| r > 0xffff) {
            return self.slow(i);
        }
        let mut packed = (a.len() as u64) << 48;
        for (k, &r) in a.iter().enumerate() {
            packed |= u64::from(r) << (16 * k);
        }
        let (code, n) = crate::runtime::tir::keep::kfn_code(f);
        let f = self.iconst((i64::from(n) << 8) | i64::from(code));
        let dst = self.iconst(i64::from(dst));
        let packed = self.iconst(packed as i64);
        self.through_kernel(i, K::Kernel, &[f, dst, packed]);
    }

    /// `dst = consts[k]`.
    fn konst(&mut self, dst: Reg, k: u32) {
        let ty = self.ty(dst);
        let kind = &self.l.get(ty).kind;
        match (&self.fl.tir.consts[k as usize], kind) {
            (Konst::Int(n), Kind::Integer) => {
                let v = self.iconst(*n);
                self.set(dst, v);
            }
            (Konst::Int(n), Kind::Number) => self.words(dst, &[u64::from(NUMBER_WHOLE), *n as u64]),
            (Konst::Num(x), Kind::Number) => {
                self.words(dst, &[u64::from(NUMBER_FRACTION), x.to_bits()])
            }
            (Konst::Bool(b), _) => {
                let v = self.b.ins().iconst(I8, i64::from(*b));
                self.set(dst, v);
            }
            (Konst::Option(o), _) => {
                let v = self.iconst(((i64::from(*o)) << 1) | 1);
                self.set(dst, v);
            }
            (Konst::EmptyList, _) => {
                let v = self.b.ins().load(I64, mem(), self.ctx, CTX_EMPTY_LIST);
                self.set(dst, v);
            }
            (Konst::Text(t), _) if t.words().is_some() => {
                let [a, b] = t.words().expect("kept in place");
                self.words(dst, &[a, b, 0]);
            }
            (Konst::Missing, Kind::Unit) | (Konst::Nothing, _) => {}
            (Konst::Missing, Kind::Dyn) | (Konst::Text(_), _) | (Konst::Dyn(_), _) => {
                // Words of the flow's pool: a view of the constant.
                let (from, n) = self.pool.at[k as usize].expect("in the pool");
                let pool = self.b.ins().load(I64, mem(), self.env, ENV_POOL);
                for w in 0..n {
                    let x = self.b.ins().load(I64, mem(), pool, ((from + w) * 8) as i32);
                    self.fstore_at(x, dst, (w * 8) as i32);
                }
            }
            (Konst::Missing, _) => {
                let n = self.size(dst);
                let mut room = vec![0u64; n.div_ceil(8)];
                // SAFETY: zeroed room for a value of the type.
                unsafe { self.l.missing_at(ty, room.as_mut_ptr() as *mut u8) };
                match self.var(dst) {
                    Some((_, t)) => {
                        let w = if t == I8 {
                            (room[0] & 0xff) as i64
                        } else {
                            room[0] as i64
                        };
                        let v = self.b.ins().iconst(t, w);
                        self.set(dst, v);
                    }
                    None => self.store_words(Loc::Reg(dst), &room, n),
                }
            }
            (Konst::EmptyTable, _) => {
                let t = self.call_kernel(K::TableNew, &[]).expect("a table");
                self.set(dst, t);
            }
            (c, kind) => unreachable!("constant {c:?} in a register of {kind:?}"),
        }
        self.counts.inline += 1;
    }

    /// Writes words into register `dst`.
    fn words(&mut self, dst: Reg, ws: &[u64]) {
        let n = self.size(dst);
        self.store_words(Loc::Reg(dst), ws, n);
    }

    /// Stores `size` bytes of `ws` at `loc`.
    fn store_words(&mut self, loc: Loc, ws: &[u64], size: usize) {
        let bytes: Vec<u8> = ws.iter().flat_map(|w| w.to_ne_bytes()).collect();
        let off = Self::offset(loc);
        let mut parts = vec![];
        for (k, ty) in pieces(off, off, size) {
            let n = ty.bytes() as usize;
            let k0 = k as usize;
            let mut w = [0u8; 8];
            w[..n].copy_from_slice(&bytes[k0..k0 + n]);
            let x = self.b.ins().iconst(ty, i64::from_ne_bytes(w));
            parts.push((k, x));
        }
        self.write(loc, &parts);
    }

    /// Whether optional register `src` is `missing` (an `I8` 0 or 1), when
    /// its niche can be told inline.
    fn is_missing(&mut self, src: Reg) -> Option<V> {
        let Kind::Optional { niche, .. } = self.kind(src) else {
            return None;
        };
        Some(match *niche {
            Niche::Null => {
                let w = self.get(src);
                self.b.ins().icmp_imm_s(IntCC::Equal, w, 0)
            }
            Niche::Text => {
                let d = self.fload(I64, src, TEXT_DATA_AT as i32);
                self.b.ins().icmp_imm_s(IntCC::Equal, d, 1)
            }
            Niche::Byte(b) => {
                let x = match self.var(src) {
                    Some(_) => self.get(src),
                    None => self.fload(I8, src, 0),
                };
                self.b.ins().icmp_imm_s(IntCC::Equal, x, i64::from(b))
            }
            Niche::Flag { flag, .. } => {
                let x = self.fload(I8, src, flag as i32);
                self.b.ins().icmp_imm_s(IntCC::Equal, x, 1)
            }
            Niche::Same => return None,
        })
    }

    /// Whether the texts in registers `a` and `b` are the same: two words
    /// when both are kept in place, else the kernel.
    fn text_eq(&mut self, a: Reg, b: Reg) -> V {
        let known = |g: &Self, r: Reg| g.const_texts[r as usize];
        let (x, words) = match (known(self, a), known(self, b)) {
            (_, Some(w)) => (a, w),
            (Some(w), None) => (b, w),
            (None, None) => return self.texts_eq(a, b),
        };
        // One is a constant kept in place: the other is the same when it
        // is kept in place too, with the same words; a longer text is
        // looked at by the kernel.
        if self.chars[x as usize] {
            // One character or none: its first word alone, the constant's
            // second word zero (else they differ).
            let x0 = self.fload(I64, x, 0);
            return match words[1] {
                0 => self.b.ins().icmp_imm_s(IntCC::Equal, x0, words[0] as i64),
                _ => self.b.ins().iconst(I8, 0),
            };
        }
        let dx = self.fload(I64, x, TEXT_DATA_AT as i32);
        let short = self.b.create_block();
        let long = self.b.create_block();
        let done = self.b.create_block();
        self.b.append_block_param(done, I8);
        self.b.ins().brif(dx, long, &[], short, &[]);
        self.b.switch_to_block(short);
        let x0 = self.fload(I64, x, 0);
        let x1 = self.fload(I64, x, 8);
        let x0 = self.b.ins().bxor_imm_s(x0, words[0] as i64);
        let x1 = self.b.ins().bxor_imm_s(x1, words[1] as i64);
        let x = self.b.ins().bor(x0, x1);
        let eq = self.b.ins().icmp_imm_s(IntCC::Equal, x, 0);
        self.b.ins().jump(done, &[eq.into()]);
        self.b.switch_to_block(long);
        let (pa, pb) = (self.addr_in(a), self.addr_in(b));
        let r = self.call_kernel(K::TextEq, &[pa, pb]).expect("a result");
        let r = self.b.ins().ireduce(I8, r);
        self.b.ins().jump(done, &[r.into()]);
        self.b.switch_to_block(done);
        self.b.block_params(done)[0]
    }

    /// The comparison of two integers as numbers (not `exact`) that ends
    /// block `bi`, when its branch alone reads it and the block is not the
    /// head of a loop laid out by [`Gen::term`]: the operation and the
    /// integers.
    fn int_number_test(&self, bi: BlockId) -> Option<(CmpOp, Reg, Reg)> {
        let block = &self.fl.tir.blocks[bi as usize];
        let Term::Br { cond, .. } = block.end else {
            return None;
        };
        let (op, dst, a, b) = match block.code.last() {
            Some(&Inst::ICmp {
                op,
                exact: false,
                dst,
                a,
                b,
            }) => (op, dst, a, b),
            Some(&Inst::Eq { dst, a, b, ne }) if matches!(self.kind(a), Kind::Integer) => {
                (if ne { CmpOp::Ne } else { CmpOp::Eq }, dst, a, b)
            }
            _ => return None,
        };
        let fits = dst == cond
            && self.uses[dst as usize] == 1
            && a != dst
            && b != dst
            && self.loop_heads[bi as usize].is_none();
        fits.then_some((op, a, b))
    }

    /// Goes to `t` when integers `a` and `b` compared as numbers (`f64`,
    /// as every engine compares them unless they are known to be exact)
    /// with `op` give yes, else to `f`. The conversion to `f64` never goes
    /// down as its integer goes up, so the integers compared as integers
    /// settle one side: when `a < b` is not true of the integers it is not
    /// of their numbers (`a <= b` true is true of the numbers, `a = b`
    /// true is, `a != b` not true is not true). Only the other side
    /// compares the numbers, on a path of its own, where two integers of
    /// 2^53 or more may round to one number.
    fn int_branch(&mut self, op: CmpOp, a: Reg, b: Reg, t: Block, f: Block) {
        let (x, y) = (self.get(a), self.get(b));
        let c = self.b.ins().icmp(int_cc(op), x, y);
        let numbers = self.b.create_block();
        match op {
            CmpOp::Lt | CmpOp::Gt | CmpOp::Ne => self.b.ins().brif(c, numbers, &[], f, &[]),
            CmpOp::Le | CmpOp::Ge | CmpOp::Eq => self.b.ins().brif(c, t, &[], numbers, &[]),
        };
        self.b.switch_to_block(numbers);
        let fx = self.b.ins().fcvt_from_sint(types::F64, x);
        let fy = self.b.ins().fcvt_from_sint(types::F64, y);
        let fc = self.b.ins().fcmp(float_cc(op), fx, fy);
        self.b.ins().brif(fc, t, &[], f, &[]);
    }

    /// The comparison of two texts that ends block `bi`, when its branch
    /// alone reads it, the block is not the head of a loop laid out by
    /// [`Gen::term`], and it is not part of a range test: its texts and
    /// whether it is `is not`.
    fn text_test(&self, bi: BlockId) -> Option<(Reg, Reg, bool)> {
        let block = &self.fl.tir.blocks[bi as usize];
        let Term::Br { cond, .. } = block.end else {
            return None;
        };
        let Some(&Inst::Eq { dst, a, b, ne }) = block.code.last() else {
            return None;
        };
        let fits = dst == cond
            && self.uses[dst as usize] == 1
            && a != dst
            && b != dst
            && matches!(self.kind(a), Kind::Text)
            && self.loop_heads[bi as usize].is_none();
        fits.then_some((a, b, ne))
    }

    /// Goes to `t` when texts `a` and `b` are the same, else to `f`: as
    /// [`Gen::text_eq`], each of its paths branching there itself, with no
    /// yes/no made and tested again where they meet.
    fn text_branch(&mut self, a: Reg, b: Reg, t: Block, f: Block) {
        let known = |g: &Self, r: Reg| g.const_texts[r as usize];
        let one_char = match (known(self, a), known(self, b)) {
            (_, Some(w)) if self.chars[a as usize] => Some((a, w)),
            (Some(w), None) if self.chars[b as usize] => Some((b, w)),
            _ => None,
        };
        if let Some((x, words)) = one_char {
            // [`Gen::text_eq`]: its first word alone.
            if words[1] != 0 {
                self.b.ins().jump(f, &[]);
            } else {
                let x0 = self.fload(I64, x, 0);
                let x0 = self.b.ins().bxor_imm_s(x0, words[0] as i64);
                self.b.ins().brif(x0, f, &[], t, &[]);
            }
            return;
        }
        let short = self.b.create_block();
        let long = self.b.create_block();
        match (known(self, a), known(self, b)) {
            (Some(_), _) | (_, Some(_)) => {
                let (x, words) = match (known(self, a), known(self, b)) {
                    (_, Some(w)) => (a, w),
                    (Some(w), None) => (b, w),
                    (None, None) => unreachable!("one is known"),
                };
                let dx = self.fload(I64, x, TEXT_DATA_AT as i32);
                self.b.ins().brif(dx, long, &[], short, &[]);
                self.b.switch_to_block(short);
                let x0 = self.fload(I64, x, 0);
                let x1 = self.fload(I64, x, 8);
                let x0 = self.b.ins().bxor_imm_s(x0, words[0] as i64);
                let x1 = self.b.ins().bxor_imm_s(x1, words[1] as i64);
                let x = self.b.ins().bor(x0, x1);
                self.b.ins().brif(x, f, &[], t, &[]);
            }
            (None, None) => {
                let da = self.fload(I64, a, TEXT_DATA_AT as i32);
                let db = self.fload(I64, b, TEXT_DATA_AT as i32);
                let both = self.b.ins().bor(da, db);
                self.b.ins().brif(both, long, &[], short, &[]);
                self.b.switch_to_block(short);
                let a0 = self.fload(I64, a, 0);
                let b0 = self.fload(I64, b, 0);
                let a1 = self.fload(I64, a, 8);
                let b1 = self.fload(I64, b, 8);
                let x0 = self.b.ins().bxor(a0, b0);
                let x1 = self.b.ins().bxor(a1, b1);
                let x = self.b.ins().bor(x0, x1);
                self.b.ins().brif(x, f, &[], t, &[]);
            }
        }
        self.b.switch_to_block(long);
        let (pa, pb) = (self.addr_in(a), self.addr_in(b));
        let r = self.call_kernel(K::TextEq, &[pa, pb]).expect("a result");
        let r = self.b.ins().ireduce(I8, r);
        self.b.ins().brif(r, t, &[], f, &[]);
    }

    /// [`Gen::text_eq`] of two registers neither of which is known.
    fn texts_eq(&mut self, a: Reg, b: Reg) -> V {
        let da = self.fload(I64, a, TEXT_DATA_AT as i32);
        let db = self.fload(I64, b, TEXT_DATA_AT as i32);
        let both = self.b.ins().bor(da, db);
        let short = self.b.create_block();
        let long = self.b.create_block();
        let done = self.b.create_block();
        self.b.append_block_param(done, I8);
        self.b.ins().brif(both, long, &[], short, &[]);
        self.b.switch_to_block(short);
        let a0 = self.fload(I64, a, 0);
        let b0 = self.fload(I64, b, 0);
        let a1 = self.fload(I64, a, 8);
        let b1 = self.fload(I64, b, 8);
        let x0 = self.b.ins().bxor(a0, b0);
        let x1 = self.b.ins().bxor(a1, b1);
        let x = self.b.ins().bor(x0, x1);
        let eq = self.b.ins().icmp_imm_s(IntCC::Equal, x, 0);
        self.b.ins().jump(done, &[eq.into()]);
        self.b.switch_to_block(long);
        let (pa, pb) = (self.addr_in(a), self.addr_in(b));
        let r = self.call_kernel(K::TextEq, &[pa, pb]).expect("a result");
        let r = self.b.ins().ireduce(I8, r);
        self.b.ins().jump(done, &[r.into()]);
        self.b.switch_to_block(done);
        self.b.block_params(done)[0]
    }

    /// How many characters the text in register `t` has.
    fn text_len(&mut self, t: Reg) -> V {
        if self.chars[t as usize] {
            // Kept in place ([`one_char_regs`]).
            let n = self.fload(I8, t, 1);
            return self.b.ins().uextend(I64, n);
        }
        let d = self.fload(I64, t, TEXT_DATA_AT as i32);
        let short = self.b.create_block();
        let long = self.b.create_block();
        let done = self.b.create_block();
        self.b.append_block_param(done, I64);
        self.b.ins().brif(d, long, &[], short, &[]);
        self.b.switch_to_block(short);
        let n = self.fload(I8, t, 1);
        let n = self.b.ins().uextend(I64, n);
        self.b.ins().jump(done, &[n.into()]);
        // A view: `char_end - char_start`, the two `u32`s of its second
        // word (`Text::char_len`).
        self.b.switch_to_block(long);
        let w1 = self.fload(I64, t, 8);
        let cs = self.b.ins().band_imm_s(w1, 0xffff_ffff);
        let ce = self.b.ins().ushr_imm_u(w1, 32);
        let n = self.b.ins().isub(ce, cs);
        self.b.ins().jump(done, &[n.into()]);
        self.b.switch_to_block(done);
        self.b.block_params(done)[0]
    }

    /// `x + y` of two lists into `dst`. When one of them is empty (the
    /// lexer's `problems + read.problems`, once a line), the other one,
    /// shared, as the kernel gives it (lists never change while held
    /// twice): one more count of its block. Else the kernel.
    fn list_concat(&mut self, i: &Inst, dst: Reg, x: Reg, y: Reg) {
        let (bx, by) = (self.get(x), self.get(y));
        let nx = self.b.ins().load(I64, mem(), bx, LIST_LEN as i32);
        let ny = self.b.ins().load(I64, mem(), by, LIST_LEN as i32);
        let take = self.b.create_block();
        let other = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.b.create_block();
        self.b.append_block_param(take, I64);
        // `y` empty: `x`; else `x` empty: `y`.
        self.b.ins().brif(ny, other, &[], take, &[bx.into()]);
        self.b.switch_to_block(other);
        self.b.ins().brif(nx, slow, &[], take, &[by.into()]);
        self.b.switch_to_block(take);
        let b = self.b.block_params(take)[0];
        self.retain_at(b);
        self.set(dst, b);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        self.slow(i);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.counts.inline += 1;
    }

    /// `first(list)` or `last(list)` (`f`) into `dst`: the item copied and
    /// counted once more, as the kernel does; an empty list fails in the
    /// kernel.
    fn end_item(&mut self, i: &Inst, f: KFn, dst: Reg, list: Reg) {
        let b = self.get(list);
        let n = self.b.ins().load(I64, mem(), b, LIST_LEN as i32);
        let some = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.b.create_block();
        self.b.ins().brif(n, some, &[], slow, &[]);
        self.b.switch_to_block(some);
        let k = match f {
            KFn::First => self.iconst(0),
            _ => self.b.ins().iadd_imm_s(n, -1),
        };
        self.item(dst, b, k);
        let t = self.ty(dst);
        self.count(t, Loc::Reg(dst), true);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        self.slow(i);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.counts.inline += 1;
    }

    /// Item `k` (from 0) of the list whose block is `b`, into `dst`.
    fn item(&mut self, dst: Reg, b: V, k: V) {
        let n = self.size(dst);
        let off = self.b.ins().imul_imm_s(k, n as i64);
        let p = self.b.ins().iadd(b, off);
        self.transfer(Loc::Reg(dst), Loc::At(p, LIST_ITEMS as i32), n);
    }

    /// A record's body at `at`: its bytes for the fields left out
    /// (`missing` and their bits) and the padding written at once, then
    /// each value given; a word the values cover whole is not written
    /// first. In memory known zeroed (`zeroed`), only the words that are
    /// not zero; else every byte of the body is written.
    fn record_body(&mut self, at: Loc, body: &Body, rec: u32, zeroed: bool) {
        let info = &self.fl.tir.records[rec as usize];
        let size = body.size;
        let mut room = vec![0u64; size.div_ceil(8).max(1)];
        let base = room.as_mut_ptr() as *mut u8;
        for (f, v) in body.fields.iter().zip(info.values.iter()) {
            if v.is_none() {
                // SAFETY: inside the zeroed room of the body.
                unsafe {
                    self.l.missing_at(f.ty, base.add(f.offset));
                    Layouts::put_bit(base.add(body.absent), f.bit.expect("optional"), true);
                }
            }
        }
        // The values first: one may be a view of what the record holds.
        let o = Self::offset(at);
        let mut parts: Vec<(i32, Vec<(i32, V)>)> = vec![];
        for (f, v) in body.fields.iter().zip(info.values.iter()) {
            if let Some(r) = *v {
                let n = self.size(r);
                let ps = match self.var(r) {
                    Some((_, ty)) => vec![(0, ty)],
                    None => pieces(0, o + f.offset as i32, n),
                };
                let bytes = self.read(Loc::Reg(r), &ps);
                parts.push((f.offset as i32, bytes));
            }
        }
        // The words the values given cover whole need nothing else.
        let mut covered = vec![0u8; room.len() * 8];
        for (off, bytes) in &parts {
            for (k, x) in bytes {
                let n = self.b.func.dfg.value_type(*x).bytes() as usize;
                let from = (*off + *k) as usize;
                covered[from..from + n].fill(1);
            }
        }
        // A word that holds values narrower than itself (a yes/no, the
        // bytes of a field left out) is put together in a machine register
        // and written once: written as a word, then a byte over it, it
        // would be read back whole when the record is copied (given back,
        // put in a list) before the byte reached the cache, and a load
        // that covers a narrower store still on its way waits for it
        // (spec/typed.md §6.32).
        let mut narrow: Vec<Vec<(usize, V)>> = vec![vec![]; room.len()];
        let mut whole_words = vec![false; room.len()];
        for (off, bytes) in &parts {
            for (k, x) in bytes {
                let from = (*off + *k) as usize;
                if self.b.func.dfg.value_type(*x) == I64 {
                    whole_words[from / 8] = true;
                } else {
                    narrow[from / 8].push((from % 8, *x));
                }
            }
        }
        let merged: Vec<bool> = (0..room.len())
            .map(|k| {
                !whole_words[k]
                    && !narrow[k].is_empty()
                    && size - k * 8 >= 8
                    && (o as usize).is_multiple_of(8)
            })
            .collect();
        for (k, w) in room.iter().enumerate() {
            let n = (size - k * 8).min(8);
            if merged[k] {
                let mut word = self.b.ins().iconst(I64, *w as i64);
                for &(sh, x) in &narrow[k] {
                    let x = self.b.ins().uextend(I64, x);
                    let x = match sh {
                        0 => x,
                        _ => self.b.ins().ishl_imm_u(x, (sh * 8) as i64),
                    };
                    word = self.b.ins().bor(word, x);
                }
                self.write(shift(at, (k * 8) as i32), &[(0, word)]);
                continue;
            }
            let whole = covered[k * 8..k * 8 + n].iter().all(|&c| c == 1);
            if whole || (zeroed && *w == 0) {
                continue;
            }
            self.store_words(shift(at, (k * 8) as i32), &[*w], n);
        }
        for (off, bytes) in parts {
            let rest: Vec<(i32, V)> = bytes
                .into_iter()
                .filter(|(k, _)| !merged[(off + *k) as usize / 8])
                .collect();
            self.write(shift(at, off), &rest);
        }
    }

    /// `Widen` of `src` into `dst` by the kernel (`widen_copy`).
    fn widen_by_kernel(&mut self, dst: Reg, src: Reg) {
        let (a, b) = (self.ty(src), self.ty(dst));
        let (s, d) = (self.addr_in(src), self.addr_out(dst));
        let (a, b) = (self.iconst(i64::from(a.0)), self.iconst(i64::from(b.0)));
        self.call_kernel(K::Widen, &[self.ctx, a, b, s, d]);
        self.reload(dst);
    }

    /// When a record of type `a` kept in place widens to record type `b`
    /// by moving its fields (each declared by `b`, at the same type, not
    /// optional; the fields of `b` it lacks optional): for each field of
    /// `b`, the offset of the field of `a` that goes there, or `None` (left
    /// out).
    fn record_moves(&self, a: TypeId, b: TypeId) -> Option<Vec<Option<usize>>> {
        let (
            Kind::Record {
                body: x,
                boxed: false,
            },
            Kind::Record { body: y, .. },
        ) = (&self.l.get(a).kind, &self.l.get(b).kind)
        else {
            return None;
        };
        let all_declared = x
            .fields
            .iter()
            .all(|g| g.bit.is_none() && y.field(g.name.as_str()).is_some_and(|f| f.ty == g.ty));
        if !all_declared {
            return None;
        }
        y.fields
            .iter()
            .map(|f| match x.field(f.name.as_str()) {
                Some(g) => Some(Some(g.offset)),
                None if f.bit.is_some() => Some(None),
                None => None,
            })
            .collect()
    }

    /// `Widen` of a record kept in place by moving its fields
    /// ([`Gen::record_moves`]): what `widen_copy` then a drop of `src` make,
    /// when its `extra` word is null; else by the kernel.
    fn widen_record(&mut self, dst: Reg, src: Reg, a: TypeId, b: TypeId, moves: &[Option<usize>]) {
        let (Kind::Record { body: x, .. }, Kind::Record { body: y, boxed }) =
            (&self.l.get(a).kind, &self.l.get(b).kind)
        else {
            unreachable!("records")
        };
        // A closed record holds no extra fields (spec/typed.md §6.35): no
        // test, no slow path.
        let slow = match x.extra {
            Some(e) => {
                let extra = self.fload(I64, src, e as i32);
                let fast = self.b.create_block();
                let slow = self.b.create_block();
                self.b.ins().brif(extra, slow, &[], fast, &[]);
                self.b.switch_to_block(fast);
                Some(slow)
            }
            None => None,
        };
        // The bytes of the fields left out, then each field moved.
        let mut room = vec![0u64; y.size.div_ceil(8).max(1)];
        let base = room.as_mut_ptr() as *mut u8;
        for (f, m) in y.fields.iter().zip(moves) {
            if m.is_none() {
                // SAFETY: inside the zeroed room of the body.
                unsafe {
                    self.l.missing_at(f.ty, base.add(f.offset));
                    Layouts::put_bit(base.add(y.absent), f.bit.expect("optional"), true);
                }
            }
        }
        let mut parts = vec![];
        for (f, m) in y.fields.iter().zip(moves) {
            if let Some(off) = *m {
                let n = self.l.get(f.ty).size;
                let to = if *boxed { HEAD as i32 } else { 0 } + f.offset as i32;
                let ps = pieces(off as i32, to, n);
                let bytes = self.read(Loc::In(src, off as i32), &ps);
                parts.push((f.offset as i32, bytes));
            }
        }
        let to = if *boxed {
            let blk = self.new_block(HEAD + y.size);
            for (k, w) in room.iter().enumerate() {
                if *w != 0 {
                    let n = (y.size - k * 8).min(8);
                    self.store_words(Loc::At(blk, (HEAD + k * 8) as i32), &[*w], n);
                }
            }
            self.set(dst, blk);
            Loc::At(blk, HEAD as i32)
        } else {
            self.store_words(Loc::Reg(dst), &room, y.size);
            Loc::Reg(dst)
        };
        for (off, bytes) in parts {
            self.write(shift(to, off), &bytes);
        }
        if let Some(slow) = slow {
            let done = self.b.create_block();
            self.b.ins().jump(done, &[]);
            self.b.switch_to_block(slow);
            self.widen_by_kernel(dst, src);
            self.b.ins().jump(done, &[]);
            self.b.switch_to_block(done);
        }
    }

    /// Sets the variables of [`Gen::char_views`] for input `t`, when it has
    /// them: the address of its first byte and its length in bytes when it
    /// is a view whose bytes are its characters, else 0 and 0.
    fn char_view(&mut self, t: Reg) {
        let Some(vars) = self.char_views[t as usize] else {
            return;
        };
        let w0 = self.fload(I64, t, 0);
        let w1 = self.fload(I64, t, 8);
        let data = self.fload(I64, t, TEXT_DATA_AT as i32);
        // A view: `start`, `end`, `char_start`, `char_end`, four bytes
        // each; all ASCII when it has as many bytes as characters.
        let start = self.b.ins().band_imm_s(w0, 0xffff_ffff);
        let end = self.b.ins().ushr_imm_u(w0, 32);
        let cs = self.b.ins().band_imm_s(w1, 0xffff_ffff);
        let ce = self.b.ins().ushr_imm_u(w1, 32);
        let n = self.b.ins().isub(end, start);
        let chars = self.b.ins().isub(ce, cs);
        let ascii = self.b.ins().icmp(IntCC::Equal, n, chars);
        let view = self.b.ins().icmp_imm_s(IntCC::NotEqual, data, 0);
        let ok = self.b.ins().band(ascii, view);
        let yes = self.b.create_block();
        let done = self.b.create_block();
        for _ in 0..2 {
            self.b.append_block_param(done, I64);
        }
        let zero = self.iconst(0);
        self.b
            .ins()
            .brif(ok, yes, &[], done, &[zero.into(), zero.into()]);
        self.b.switch_to_block(yes);
        let s = self.b.ins().load(I64, mem(), data, TEXT_BYTES_AT as i32);
        let s = self.b.ins().iadd(s, start);
        self.b.ins().jump(done, &[s.into(), n.into()]);
        self.b.switch_to_block(done);
        for (k, v) in vars.into_iter().enumerate() {
            let x = self.b.block_params(done)[k];
            self.b.def_var(v, x);
        }
    }

    /// `part(t, from, to)` into `dst`. One character of an ASCII text (the
    /// lexers' `part(line, col, col)`) is read here: from a text kept in
    /// place, or from the string a view shares, whose first byte it holds
    /// at [`TEXT_BYTES_AT`]; the character is a text kept in place, as
    /// `Text::chars_range` makes it. So are a few characters of an ASCII
    /// text, at most a text kept in place (a name cut out of a line:
    /// [`Gen::part_short`]). Anything else goes to the kernel.
    fn part_text(&mut self, dst: Reg, t: Reg, from_reg: Reg, to_reg: Reg) {
        let (from, to) = (self.get(from_reg), self.get(to_reg));
        let fast = self.b.create_block();
        let inline = self.b.create_block();
        let view = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.b.create_block();
        self.b.append_block_param(fast, I64);
        // `k`, the character's place counted from 0: a register in range
        // is below the length, counted unsigned (so `from` < 1 is not).
        let k = self.b.ins().iadd_imm_s(from, -1);
        if let (Some([base, len]), true) = (self.char_views[t as usize], from_reg == to_reg) {
            // A view all ASCII, read where the flow started: a character
            // in it is its byte there.
            let (base, len) = (self.b.use_var(base), self.b.use_var(len));
            let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, k, len);
            let byte_at = self.b.create_block();
            let other = self.b.create_block();
            self.b.ins().brif(inside, byte_at, &[], other, &[]);
            self.b.switch_to_block(byte_at);
            let at = self.b.ins().iadd(base, k);
            let byte = self.b.ins().uload8(I64, mem(), at, 0);
            self.b.ins().jump(fast, &[byte.into()]);
            self.b.switch_to_block(other);
        }
        let w0 = self.fload(I64, t, 0);
        let data = self.fload(I64, t, TEXT_DATA_AT as i32);
        if from_reg != to_reg {
            // One character when the two are equal, else a few.
            let one = self.b.ins().icmp(IntCC::Equal, from, to);
            let check = self.b.create_block();
            let range = self.b.create_block();
            self.b.ins().brif(one, check, &[], range, &[]);
            self.b.switch_to_block(range);
            self.part_short(dst, t, from, to, w0, data, done, slow);
            self.b.switch_to_block(check);
        }
        self.b.ins().brif(data, view, &[], inline, &[]);

        // Kept in place: bytes and characters at 0 and 1, the bytes at 2.
        self.b.switch_to_block(inline);
        let bytes = self.b.ins().band_imm_s(w0, 0xff);
        let chars = self.b.ins().ushr_imm_u(w0, 8);
        let chars = self.b.ins().band_imm_s(chars, 0xff);
        let ascii = self.b.ins().icmp(IntCC::Equal, bytes, chars);
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, k, bytes);
        let ok = self.b.ins().band(ascii, inside);
        let byte_in = self.b.create_block();
        self.b.ins().brif(ok, byte_in, &[], slow, &[]);
        self.b.switch_to_block(byte_in);
        let byte = if self.split(t) {
            // Byte `k + 2` of the two words.
            let w1 = self.fload(I64, t, 8);
            let whole = self.b.ins().iconcat(w0, w1);
            let skip = self.b.ins().iadd_imm_s(k, 2);
            let skip = self.b.ins().ishl_imm_u(skip, 3);
            let v = self.b.ins().ushr(whole, skip);
            let v = self.b.ins().ireduce(I64, v);
            self.b.ins().band_imm_s(v, 0xff)
        } else {
            let a = self.addr(t);
            let at = self.b.ins().iadd(a, k);
            self.b.ins().uload8(I64, mem(), at, 2)
        };
        self.b.ins().jump(fast, &[byte.into()]);

        // A view: `start`, `end`, `char_start`, `char_end`, four bytes
        // each; all ASCII when it has as many bytes as characters.
        self.b.switch_to_block(view);
        let w1 = self.fload(I64, t, 8);
        let start = self.b.ins().band_imm_s(w0, 0xffff_ffff);
        let end = self.b.ins().ushr_imm_u(w0, 32);
        let cs = self.b.ins().band_imm_s(w1, 0xffff_ffff);
        let ce = self.b.ins().ushr_imm_u(w1, 32);
        let len = self.b.ins().isub(end, start);
        let chars = self.b.ins().isub(ce, cs);
        let ascii = self.b.ins().icmp(IntCC::Equal, len, chars);
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, k, len);
        let ok = self.b.ins().band(ascii, inside);
        let byte_at = self.b.create_block();
        self.b.ins().brif(ok, byte_at, &[], slow, &[]);
        self.b.switch_to_block(byte_at);
        let s = self.b.ins().load(I64, mem(), data, TEXT_BYTES_AT as i32);
        let s = self.b.ins().iadd(s, start);
        let s = self.b.ins().iadd(s, k);
        let byte = self.b.ins().uload8(I64, mem(), s, 0);
        self.b.ins().jump(fast, &[byte.into()]);

        // One byte, one character, kept in place.
        self.b.switch_to_block(fast);
        let byte = self.b.block_params(fast)[0];
        let head = self.b.ins().ishl_imm_s(byte, 16);
        let head = self.b.ins().bor_imm_s(head, 0x0101);
        let zero = self.iconst(0);
        self.fstore_at(head, dst, 0);
        self.fstore_at(zero, dst, 8);
        self.fstore_at(zero, dst, TEXT_DATA_AT as i32);
        self.b.ins().jump(done, &[]);

        self.b.switch_to_block(slow);
        let a = self.addr_in(t);
        let d = self.addr_out(dst);
        self.call_kernel(K::PartText, &[d, a, from, to]);
        self.reload(dst);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
    }

    /// `part(t, from, to)` of `from` < `to` (the text at `a`, its first
    /// word `w0` and its data word `data` loaded), when the text is all
    /// ASCII and the characters are in it and at most [`crate::value::INLINE`]
    /// of them: a text kept in place, as `Text::chars_range` makes it, its
    /// bytes after the characters zero. Jumps to `done` when made, else to
    /// `slow`.
    ///
    /// The characters are cut out of 16 bytes read at once: the two words
    /// of a text kept in place (shifted), or 16 bytes of the shared string
    /// from the first character, when the string has them (it is read up
    /// to its length, [`TEXT_SIZE_AT`], never past).
    #[allow(clippy::too_many_arguments)]
    fn part_short(
        &mut self,
        dst: Reg,
        t: Reg,
        from: V,
        to: V,
        w0: V,
        data: V,
        done: Block,
        slow: Block,
    ) {
        let i128t = types::I128;
        // `k`, the first character's place from 0, and `n`, how many: in
        // range when `k` < the length, counted unsigned (so `from` < 1 is
        // not), `n - 1` < 14 (so `to` < `from` is not), `k + n` at most the
        // length. Wrapping arithmetic: values out of range only fail these.
        let k = self.b.ins().iadd_imm_s(from, -1);
        let n = self.b.ins().isub(to, k);
        let n1 = self.b.ins().iadd_imm_s(n, -1);
        let few = self
            .b
            .ins()
            .icmp_imm_s(IntCC::UnsignedLessThan, n1, crate::value::INLINE as i64);
        let inline = self.b.create_block();
        let view = self.b.create_block();
        let cut = self.b.create_block();
        self.b.append_block_param(cut, i128t);
        let sized = self.b.create_block();
        self.b.ins().brif(few, sized, &[], slow, &[]);
        self.b.switch_to_block(sized);
        self.b.ins().brif(data, view, &[], inline, &[]);

        // Kept in place: bytes and characters at 0 and 1, the bytes at 2.
        self.b.switch_to_block(inline);
        let bytes = self.b.ins().band_imm_s(w0, 0xff);
        let chars = self.b.ins().ushr_imm_u(w0, 8);
        let chars = self.b.ins().band_imm_s(chars, 0xff);
        let ascii = self.b.ins().icmp(IntCC::Equal, bytes, chars);
        let end = self.b.ins().iadd(k, n);
        let inside = self
            .b
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, end, bytes);
        let starts = self.b.ins().icmp(IntCC::UnsignedLessThan, k, bytes);
        let ok = self.b.ins().band(ascii, inside);
        let ok = self.b.ins().band(ok, starts);
        let take = self.b.create_block();
        self.b.ins().brif(ok, take, &[], slow, &[]);
        self.b.switch_to_block(take);
        let w1 = self.fload(I64, t, 8);
        let whole = self.b.ins().iconcat(w0, w1);
        let skip = self.b.ins().iadd_imm_s(k, 2);
        let skip = self.b.ins().ishl_imm_u(skip, 3);
        let v = self.b.ins().ushr(whole, skip);
        self.b.ins().jump(cut, &[v.into()]);

        // A view: `start`, `end`, `char_start`, `char_end`, four bytes
        // each; all ASCII when it has as many bytes as characters. The
        // 16 bytes from the first character must be in the string.
        self.b.switch_to_block(view);
        let w1 = self.fload(I64, t, 8);
        let start = self.b.ins().band_imm_s(w0, 0xffff_ffff);
        let vend = self.b.ins().ushr_imm_u(w0, 32);
        let cs = self.b.ins().band_imm_s(w1, 0xffff_ffff);
        let ce = self.b.ins().ushr_imm_u(w1, 32);
        let len = self.b.ins().isub(vend, start);
        let chars = self.b.ins().isub(ce, cs);
        let ascii = self.b.ins().icmp(IntCC::Equal, len, chars);
        let end = self.b.ins().iadd(k, n);
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThanOrEqual, end, len);
        let starts = self.b.ins().icmp(IntCC::UnsignedLessThan, k, len);
        let ok = self.b.ins().band(ascii, inside);
        let ok = self.b.ins().band(ok, starts);
        let at = self.b.ins().iadd(start, k);
        let size = self.b.ins().load(I64, mem(), data, TEXT_SIZE_AT as i32);
        let last = self.b.ins().iadd_imm_s(at, 16);
        let room = self
            .b
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, last, size);
        let ok = self.b.ins().band(ok, room);
        let take = self.b.create_block();
        self.b.ins().brif(ok, take, &[], slow, &[]);
        self.b.switch_to_block(take);
        let s = self.b.ins().load(I64, mem(), data, TEXT_BYTES_AT as i32);
        let s = self.b.ins().iadd(s, at);
        // Any alignment: a character may start anywhere in the string.
        let loose = MemFlagsData::new().with_notrap();
        let lo = self.b.ins().load(I64, loose, s, 0);
        let hi = self.b.ins().load(I64, loose, s, 8);
        let v = self.b.ins().iconcat(lo, hi);
        self.b.ins().jump(cut, &[v.into()]);

        // The `n` bytes from the lowest of `v`, after the two lengths.
        self.b.switch_to_block(cut);
        let v = self.b.block_params(cut)[0];
        let zero = self.iconst(0);
        let one = self.iconst(1);
        let one = self.b.ins().iconcat(one, zero);
        let bits = self.b.ins().ishl_imm_u(n, 3);
        let mask = self.b.ins().ishl(one, bits);
        let mask = self.b.ins().isub(mask, one);
        let v = self.b.ins().band(v, mask);
        let v = self.b.ins().ishl_imm_u(v, 16);
        let lens = self.b.ins().imul_imm_s(n, 0x0101);
        let lens = self.b.ins().iconcat(lens, zero);
        let v = self.b.ins().bor(v, lens);
        let (lo, hi) = self.b.ins().isplit(v);
        self.fstore_at(lo, dst, 0);
        self.fstore_at(hi, dst, 8);
        self.fstore_at(zero, dst, TEXT_DATA_AT as i32);
        self.b.ins().jump(done, &[]);
    }

    /// `is_letter`, `is_numeric` or `is_mark` (`f`) of the text in `t`.
    fn char_test(&mut self, f: KFn, t: Reg) -> V {
        // One ASCII character kept in place, the common case, is told
        // here: its lengths (bytes, characters) are 1 and 1, its byte at 2.
        let len = self.fload(types::I16, t, 0);
        let byte = self.fload(I8, t, 2);
        let byte = self.b.ins().uextend(I64, byte);
        let one = self.b.ins().icmp_imm_s(IntCC::Equal, len, 0x0101);
        let short = match self.chars[t as usize] {
            // Always kept in place ([`one_char_regs`]).
            true => one,
            false => {
                let data = self.fload(I64, t, TEXT_DATA_AT as i32);
                let inline = self.b.ins().icmp_imm_s(IntCC::Equal, data, 0);
                self.b.ins().band(one, inline)
            }
        };
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.b.create_block();
        self.b.append_block_param(done, I8);
        self.b.ins().brif(short, fast, &[], slow, &[]);
        self.b.switch_to_block(fast);
        let v = match f {
            KFn::IsLetter => {
                let low = self.b.ins().bor_imm_s(byte, 0x20);
                let k = self.b.ins().iadd_imm_s(low, -i64::from(b'a'));
                self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, k, 26)
            }
            KFn::IsNumeric => {
                let k = self.b.ins().iadd_imm_s(byte, -i64::from(b'0'));
                self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, k, 10)
            }
            _ => self.b.ins().iconst(I8, 0),
        };
        self.b.ins().jump(done, &[v.into()]);
        self.b.switch_to_block(slow);
        let fk = self.iconst(match f {
            KFn::IsLetter => 0,
            KFn::IsNumeric => 1,
            _ => 2,
        });
        let a = self.addr_in(t);
        let r = self.call_kernel(K::CharTest, &[a, fk]).expect("a result");
        let r = self.b.ins().ireduce(I8, r);
        self.b.ins().jump(done, &[r.into()]);
        self.b.switch_to_block(done);
        self.b.block_params(done)[0]
    }

    /// `character code of t` (spec/system.md §3): one ASCII character kept
    /// in place, the common case, is its byte, read here (as
    /// [`Gen::char_test`] reads it); the kernel tells the rest, and fails
    /// for a text that is not one character.
    fn character_code(&mut self, i: &Inst, dst: Reg, t: Reg, args: u32) {
        let len = self.fload(types::I16, t, 0);
        let byte = self.fload(I8, t, 2);
        let byte = self.b.ins().uextend(I64, byte);
        let one = self.b.ins().icmp_imm_s(IntCC::Equal, len, 0x0101);
        let short = match self.chars[t as usize] {
            true => one,
            false => {
                let data = self.fload(I64, t, TEXT_DATA_AT as i32);
                let inline = self.b.ins().icmp_imm_s(IntCC::Equal, data, 0);
                self.b.ins().band(one, inline)
            }
        };
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.b.create_block();
        self.b.ins().brif(short, fast, &[], slow, &[]);
        self.b.switch_to_block(fast);
        self.set(dst, byte);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        self.kernel_apart(i, KFn::CharacterCode, dst, args);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.counts.inline += 1;
    }

    /// `byte k of b` (spec/system.md §5.3, typed.md §6.77): a bounds check
    /// and a load, from the bytes kept in place (in the register's first
    /// two words) or from the string a view shows; the kernel only for a
    /// byte that is not there, to fail with its message.
    fn byte_at(&mut self, i: &Inst, dst: Reg, b: Reg, at: Reg, args: u32) {
        let w0 = self.fload(I64, b, 0);
        let data = self.fload(I64, b, TEXT_DATA_AT as i32);
        let k = self.get(at);
        let k = self.b.ins().iadd_imm_s(k, -1);
        let inline = self.b.create_block();
        let inline_read = self.b.create_block();
        let view = self.b.create_block();
        let view_read = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.b.create_block();
        self.b.ins().brif(data, view, &[], inline, &[]);
        // In place: the length in the first byte, the bytes from the third.
        self.b.switch_to_block(inline);
        let len = self.b.ins().band_imm_s(w0, 0xff);
        let ok = self.b.ins().icmp(IntCC::UnsignedLessThan, k, len);
        self.b.ins().brif(ok, inline_read, &[], slow, &[]);
        self.b.switch_to_block(inline_read);
        let w1 = self.fload(I64, b, 8);
        let place = self.b.ins().iadd_imm_s(k, 2);
        let high = self
            .b
            .ins()
            .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, place, 8);
        let word = self.b.ins().select(high, w1, w0);
        let bit = self.b.ins().band_imm_s(place, 7);
        let bit = self.b.ins().ishl_imm_u(bit, 3);
        let x = self.b.ins().ushr(word, bit);
        let x = self.b.ins().band_imm_s(x, 0xff);
        self.set(dst, x);
        self.b.ins().jump(done, &[]);
        // A view: bytes `start..end` (the two `u32`s of the first word) of
        // the string.
        self.b.switch_to_block(view);
        let start = self.b.ins().band_imm_s(w0, 0xffff_ffff);
        let end = self.b.ins().ushr_imm_u(w0, 32);
        let len = self.b.ins().isub(end, start);
        let ok = self.b.ins().icmp(IntCC::UnsignedLessThan, k, len);
        self.b.ins().brif(ok, view_read, &[], slow, &[]);
        self.b.switch_to_block(view_read);
        let bytes = self.b.ins().load(I64, mem(), data, TEXT_BYTES_AT as i32);
        let p = self.b.ins().iadd(bytes, start);
        let p = self.b.ins().iadd(p, k);
        let x = self.b.ins().uload8(I64, mem(), p, 0);
        self.set(dst, x);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        self.kernel_apart(i, KFn::ByteAt, dst, args);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.counts.inline += 1;
    }

    /// `byte n` (spec/system.md §5.1): the one byte kept in the value, as
    /// `Text::bytes_inline` keeps it (its length twice, the byte, zeros);
    /// the kernel for `n` outside 0 to 255, which it says.
    fn byte(&mut self, i: &Inst, dst: Reg, n: Reg, args: u32) {
        let x = self.get(n);
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.b.create_block();
        let ok = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, x, 256);
        self.b.ins().brif(ok, fast, &[], slow, &[]);
        self.b.switch_to_block(fast);
        let w0 = self.b.ins().ishl_imm_u(x, 16);
        let w0 = self.b.ins().bor_imm_s(w0, 0x0101);
        let zero = self.iconst(0);
        self.fstore_at(w0, dst, 0);
        self.fstore_at(zero, dst, 8);
        self.fstore_at(zero, dst, TEXT_DATA_AT as i32);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        self.kernel_apart(i, KFn::Byte, dst, args);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.counts.inline += 1;
    }

    /// `<kind> at k of b` for an integer kind (spec/system.md §5.4,
    /// typed.md §6.77): from a view, a bounds check and one load of the
    /// kind's width (any alignment), its bytes turned round for big
    /// endian, extended by its sign; the kernel for bytes kept in place,
    /// bytes that are not there and an `unsigned 64 bit` above the largest
    /// integer.
    fn int_at(&mut self, i: &Inst, dst: Reg, code: u32, b: Reg, at: Reg, args: u32) {
        let k = crate::runtime::bytes::IntKind::of_code(code).expect("a kind the TIR names");
        let w = i64::from(k.width);
        let w0 = self.fload(I64, b, 0);
        let data = self.fload(I64, b, TEXT_DATA_AT as i32);
        let at = self.get(at);
        let at = self.b.ins().iadd_imm_s(at, -1);
        let view = self.b.create_block();
        let read = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.b.create_block();
        self.b.ins().brif(data, view, &[], slow, &[]);
        self.b.switch_to_block(view);
        let start = self.b.ins().band_imm_s(w0, 0xffff_ffff);
        let end = self.b.ins().ushr_imm_u(w0, 32);
        let len = self.b.ins().isub(end, start);
        // `at` from 0 and its last byte inside: `at < len` (which a
        // negative `at` fails, unsigned) and `at + w <= len`.
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, at, len);
        let last = self.b.ins().iadd_imm_s(at, w);
        let fits = self.b.ins().icmp(IntCC::UnsignedLessThanOrEqual, last, len);
        let ok = self.b.ins().band(inside, fits);
        self.b.ins().brif(ok, read, &[], slow, &[]);
        self.b.switch_to_block(read);
        let bytes = self.b.ins().load(I64, mem(), data, TEXT_BYTES_AT as i32);
        let p = self.b.ins().iadd(bytes, start);
        let p = self.b.ins().iadd(p, at);
        let loose = MemFlagsData::new().with_notrap();
        let ty = match k.width {
            1 => I8,
            2 => types::I16,
            4 => types::I32,
            _ => I64,
        };
        let mut x = self.b.ins().load(ty, loose, p, 0);
        if k.big && k.width > 1 {
            x = self.b.ins().bswap(x);
        }
        if k.width < 8 {
            x = match k.signed {
                true => self.b.ins().sextend(I64, x),
                false => self.b.ins().uextend(I64, x),
            };
        } else if !k.signed {
            // Above the largest integer: the kernel says so.
            let read_ok = self.b.create_block();
            let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, x, 0);
            self.b.ins().brif(neg, slow, &[], read_ok, &[]);
            self.b.switch_to_block(read_ok);
        }
        self.set(dst, x);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        self.kernel_apart(i, KFn::IntAt(code), dst, args);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.counts.inline += 1;
    }

    /// `set <kind> at k of buf to n` for an integer kind (spec/system.md
    /// §5.4, typed.md §6.84): written over the bytes of `buf` in place
    /// when they are a whole string held once, the bytes are there and `n`
    /// fits, then `buf` (handed over) moved to `dst`; otherwise by the
    /// kernel, which copies the bytes or says why the write fails.
    #[allow(clippy::too_many_arguments)]
    fn set_int_at(&mut self, i: &Inst, dst: Reg, code: u32, buf: Reg, at: Reg, n: Reg, args: u32) {
        let k = crate::runtime::bytes::IntKind::of_code(code).expect("a kind the TIR names");
        let w = i64::from(k.width);
        let w0 = self.fload(I64, buf, 0);
        let data = self.fload(I64, buf, TEXT_DATA_AT as i32);
        let at = self.get(at);
        let at = self.b.ins().iadd_imm_s(at, -1);
        let n = self.get(n);
        let view = self.b.create_block();
        let write = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.b.create_block();
        self.b.ins().brif(data, view, &[], slow, &[]);
        self.b.switch_to_block(view);
        // The whole string (from 0 to its size), held once (its count 1,
        // or -1 shared between threads: read as an acquire, as
        // `count::held_once` does), all ASCII.
        let start = self.b.ins().band_imm_s(w0, 0xffff_ffff);
        let end = self.b.ins().ushr_imm_u(w0, 32);
        let size = self.b.ins().load(I64, mem(), data, TEXT_SIZE_AT as i32);
        let count = self.b.ins().atomic_load(I64, MemFlagsData::trusted(), data);
        let ascii = self.b.ins().load(I8, mem(), data, TEXT_ASCII_AT as i32);
        let from0 = self.b.ins().icmp_imm_s(IntCC::Equal, start, 0);
        let whole = self.b.ins().icmp(IntCC::Equal, end, size);
        let one = self.b.ins().icmp_imm_s(IntCC::Equal, count, 1);
        let shared_one = self.b.ins().icmp_imm_s(IntCC::Equal, count, -1);
        let once = self.b.ins().bor(one, shared_one);
        let ascii = self.b.ins().icmp_imm_s(IntCC::NotEqual, ascii, 0);
        // `at` from 0 and its last byte inside, as `int_at` reads.
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, at, end);
        let last = self.b.ins().iadd_imm_s(at, w);
        let fits_in = self.b.ins().icmp(IntCC::UnsignedLessThanOrEqual, last, end);
        let ty = match k.width {
            1 => I8,
            2 => types::I16,
            4 => types::I32,
            _ => I64,
        };
        // `n` kept whole by the kind.
        let fits = if k.width < 8 {
            let x = self.b.ins().ireduce(ty, n);
            let back = match k.signed {
                true => self.b.ins().sextend(I64, x),
                false => self.b.ins().uextend(I64, x),
            };
            self.b.ins().icmp(IntCC::Equal, back, n)
        } else if k.signed {
            self.b.ins().iconst(I8, 1)
        } else {
            self.b
                .ins()
                .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, n, 0)
        };
        let mut ok = from0;
        for c in [whole, once, ascii, inside, fits_in, fits] {
            ok = self.b.ins().band(ok, c);
        }
        self.b.ins().brif(ok, write, &[], slow, &[]);
        self.b.switch_to_block(write);
        let bytes = self.b.ins().load(I64, mem(), data, TEXT_BYTES_AT as i32);
        let p = self.b.ins().iadd(bytes, at);
        let mut x = match k.width {
            8 => n,
            _ => self.b.ins().ireduce(ty, n),
        };
        if k.big && k.width > 1 {
            x = self.b.ins().bswap(x);
        }
        let loose = MemFlagsData::new().with_notrap();
        self.b.ins().store(loose, x, p, 0);
        if dst != buf {
            self.transfer(Loc::Reg(dst), Loc::Reg(buf), size_of::<Text>());
        }
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        self.kernel_apart(i, KFn::SetIntAt(code), dst, args);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.counts.inline += 1;
    }

    /// Whether the items of list `list` are copied as bytes (integers,
    /// numbers, yes/no, choices): nothing to count when one is replaced.
    fn plain_items(&self, list: Reg) -> bool {
        match *self.kind(list) {
            Kind::List { item } => self.l.get(item).pointers.is_empty(),
            _ => false,
        }
    }

    /// `set item k of xs to v` for items copied as bytes (spec/typed.md
    /// §6.85): `v` written over item `k` of `xs` in place when the list is
    /// held once and `k` inside it, then `xs` (handed over) moved to
    /// `dst`; otherwise by the kernel, which copies the list or says why
    /// the number is outside it.
    fn set_item(&mut self, i: &Inst, dst: Reg, list: Reg, at: Reg, v: Reg, args: u32) {
        let size = self.size(v);
        let b = self.get(list);
        let n = self.b.ins().load(I64, mem(), b, LIST_LEN as i32);
        let k = self.get(at);
        let k0 = self.b.ins().iadd_imm_s(k, -1);
        let write = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.b.create_block();
        // Inside the list (none is inside the empty list, whose block is
        // shared), which is held once (its count 1, or -1 shared between
        // threads: read as an acquire, as `count::held_once` does).
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, k0, n);
        let count = self.b.ins().atomic_load(I64, MemFlagsData::trusted(), b);
        let one = self.b.ins().icmp_imm_s(IntCC::Equal, count, 1);
        let shared_one = self.b.ins().icmp_imm_s(IntCC::Equal, count, -1);
        let once = self.b.ins().bor(one, shared_one);
        let ok = self.b.ins().band(inside, once);
        self.b.ins().brif(ok, write, &[], slow, &[]);
        self.b.switch_to_block(write);
        let off = self.b.ins().imul_imm_s(k0, size as i64);
        let p = self.b.ins().iadd(b, off);
        self.transfer(Loc::At(p, LIST_ITEMS as i32), Loc::Reg(v), size);
        if dst != list {
            self.set(dst, b);
        }
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        self.kernel_apart(i, KFn::SetItem, dst, args);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.counts.inline += 1;
    }

    /// Whether loop `k` of [`Gen::roomy`] can run its copy whose `add`s
    /// check nothing: each of its lists held once, with room for the most
    /// items the loop can add to it. The loop goes on while its counter
    /// (`ctr`, one more each round) is below (or at most) `bnd`: it runs at
    /// most `bnd - ctr` rounds (one more when at most), each adding at most
    /// as many items to a list as it has `add`s to it ([`roomy_loops`]).
    /// Computed without overflow: a count that would overflow is no.
    fn roomy_test(&mut self, k: usize) -> V {
        let (ctr, bnd, le) = (self.roomy[k].ctr, self.roomy[k].bnd, self.roomy[k].le);
        let lists = self.roomy[k].lists.clone();
        // The values the loop never writes, as it starts.
        let vars: Vec<(Variable, bool)> = (self.roomy[k].fixed_regs.iter())
            .filter(|&&(r, _)| self.const_ints[r as usize].is_none())
            .filter_map(|&(r, read)| self.var(r).map(|(v, _)| (v, read)))
            .collect();
        let fixed: Vec<(Variable, V, bool)> = (vars.into_iter())
            .map(|(v, read)| (v, self.b.use_var(v), read))
            .collect();
        self.roomy[k].fixed = fixed;
        let c = self.get(ctr);
        let n = self.get(bnd);
        let (d, o1) = self.b.ins().ssub_overflow(n, c);
        let (rounds, bad) = match le {
            true => {
                let one = self.iconst(1);
                let (d, o2) = self.b.ins().sadd_overflow(d, one);
                (d, self.b.ins().bor(o1, o2))
            }
            false => (d, o1),
        };
        let mut ok = self.b.ins().icmp_imm_s(IntCC::Equal, bad, 0);
        for (list, adds) in lists {
            let b = self.get(list);
            let count = self.b.ins().load(I64, mem(), b, 0);
            let len = self.b.ins().load(I64, mem(), b, LIST_LEN as i32);
            let cap = self.b.ins().load(I64, mem(), b, (LIST_LEN + 8) as i32);
            let room = self.b.ins().isub(cap, len);
            let a = self.iconst(i64::from(adds));
            let (need, o) = self.b.ins().smul_overflow(rounds, a);
            let fits = self.b.ins().icmp(IntCC::SignedLessThanOrEqual, need, room);
            let once = self.b.ins().icmp_imm_s(IntCC::Equal, count, 1);
            let not_o = self.b.ins().icmp_imm_s(IntCC::Equal, o, 0);
            let all = self.b.ins().band(fits, once);
            let all = self.b.ins().band(all, not_o);
            ok = self.b.ins().band(ok, all);
        }
        ok
    }

    /// `add val to list`: in place when the list's block is held once and
    /// has room, else through the typed engine (which copies or grows it).
    fn push(&mut self, i: &Inst, list: Reg, val: Reg) {
        let Kind::List { item } = self.kind(list) else {
            unreachable!("a list")
        };
        let size = self.l.get(*item).size;
        let b = self.get(list);
        let len = self.b.ins().load(I64, mem(), b, LIST_LEN as i32);
        let cap = self.b.ins().load(I64, mem(), b, (LIST_LEN + 8) as i32);
        // Two branches, each fused with its comparison, the slow path the
        // one taken (and cold) so that the fast one is laid out next. The
        // count is read whatever TIR's `once` says (`push_item`).
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.b.create_block();
        let has_room = self.b.create_block();
        let c = self.b.ins().load(I64, mem(), b, 0);
        let shared = self.b.ins().icmp_imm_s(IntCC::NotEqual, c, 1);
        self.b.ins().brif(shared, slow, &[], has_room, &[]);
        self.b.switch_to_block(has_room);
        let full = self
            .b
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, len, cap);
        self.b.ins().brif(full, slow, &[], fast, &[]);
        self.b.switch_to_block(fast);
        let off = self.b.ins().imul_imm_s(len, size as i64);
        let p = self.b.ins().iadd(b, off);
        self.transfer(Loc::At(p, LIST_ITEMS as i32), Loc::Reg(val), size);
        let len1 = self.b.ins().iadd_imm_s(len, 1);
        self.b.ins().store(mem(), len1, b, LIST_LEN as i32);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        let _ = i;
        let t = self.iconst(i64::from(self.ty(list).0));
        let (va, vo) = self.place(Loc::Reg(val));
        let vp = self.b.ins().iadd_imm_s(va, i64::from(vo));
        self.spill(list);
        let lp = self.addr(list);
        self.call_kernel(K::Push, &[self.ctx, t, lp, vp]);
        self.reload(list);
        self.counts.kernel += 1;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
    }

    /// Room for the `n` `add`s of a run to `list` ([`push_runs`]): the list
    /// held once with room for `n` more items, else
    /// made so by the kernel ([`K::Room`]), on a cold path. The `add`s are
    /// then [`Gen::push_in_run`]s.
    fn room(&mut self, list: Reg, n: u32) {
        let b = self.get(list);
        let len = self.b.ins().load(I64, mem(), b, LIST_LEN as i32);
        let cap = self.b.ins().load(I64, mem(), b, (LIST_LEN + 8) as i32);
        let left = self.b.ins().isub(cap, len);
        let short = self
            .b
            .ins()
            .icmp_imm_s(IntCC::UnsignedLessThan, left, i64::from(n));
        let slow = self.b.create_block();
        let done = self.b.create_block();
        let c = self.b.ins().load(I64, mem(), b, 0);
        let shared = self.b.ins().icmp_imm_s(IntCC::NotEqual, c, 1);
        let short = self.b.ins().bor(short, shared);
        self.b.ins().brif(short, slow, &[], done, &[]);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        let t = self.iconst(i64::from(self.ty(list).0));
        let n = self.iconst(i64::from(n));
        self.spill(list);
        let lp = self.addr(list);
        self.call_kernel(K::Room, &[self.ctx, t, lp, n]);
        self.reload(list);
        self.counts.kernel += 1;
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
    }

    /// `add val to list` in a run whose room was made ([`Gen::room`]): the
    /// item written after the others, the length one more.
    fn push_in_run(&mut self, list: Reg, val: Reg) {
        let Kind::List { item } = self.kind(list) else {
            unreachable!("a list")
        };
        let size = self.l.get(*item).size;
        let b = self.get(list);
        let len = self.b.ins().load(I64, mem(), b, LIST_LEN as i32);
        let off = self.b.ins().imul_imm_s(len, size as i64);
        let p = self.b.ins().iadd(b, off);
        self.transfer(Loc::At(p, LIST_ITEMS as i32), Loc::Reg(val), size);
        let len1 = self.b.ins().iadd_imm_s(len, 1);
        self.b.ins().store(mem(), len1, b, LIST_LEN as i32);
        self.counts.inline += 1;
    }

    /// `add val to list` in the copy of a loop whose `add`s check nothing
    /// ([`roomy_loops`]): the list's length kept in variable `len` all
    /// through the loop (it alone changes it), written to the list too.
    fn push_known(&mut self, list: Reg, val: Reg, len: Variable) {
        let Kind::List { item } = self.kind(list) else {
            unreachable!("a list")
        };
        let size = self.l.get(*item).size;
        let b = self.get(list);
        let n = self.b.use_var(len);
        let off = self.b.ins().imul_imm_s(n, size as i64);
        let p = self.b.ins().iadd(b, off);
        self.transfer(Loc::At(p, LIST_ITEMS as i32), Loc::Reg(val), size);
        let n1 = self.b.ins().iadd_imm_s(n, 1);
        self.b.ins().store(mem(), n1, b, LIST_LEN as i32);
        self.b.def_var(len, n1);
        self.counts.inline += 1;
    }

    /// `dst = src with field: val` on a boxed record: in place when its block
    /// is held once, else through the typed engine (which copies it).
    fn with_boxed(&mut self, i: &Inst, dst: Reg, src: Reg, body: &Body, field: u32, val: Reg) {
        let f = &body.fields[field as usize];
        let b = self.get(src);
        let c = self.b.ins().load(I64, mem(), b, 0);
        let once = self.b.ins().icmp_imm_s(IntCC::Equal, c, 1);
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.b.create_block();
        self.b.ins().brif(once, fast, &[], slow, &[]);
        self.b.switch_to_block(fast);
        let n = self.size(val);
        let at = (HEAD + f.offset) as i32;
        // The value first (it may be a view inside the old one).
        let keep = self.read_value(val, at, n);
        self.count(f.ty, Loc::At(b, at), false);
        self.write(Loc::At(b, at), &keep);
        if let Some(bit) = f.bit {
            let at = (HEAD + body.absent + bit as usize / 8) as i32;
            let x = self.b.ins().load(I8, mem(), b, at);
            let x = self.b.ins().band_imm_s(x, i64::from(!(1u8 << (bit % 8))));
            self.b.ins().store(mem(), x, b, at);
        }
        self.set(dst, b);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        self.slow(i);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
    }

    /// `dst = src with field: val` on a record kept in place.
    fn with_in_place(&mut self, dst: Reg, src: Reg, body: &Body, field: u32, val: Reg) {
        let f = &body.fields[field as usize];
        let n = self.size(val);
        let off = f.offset as i32;
        // The value first (it may be a view inside the old one).
        let keep = self.read_value(val, off, n);
        if dst != src {
            let size = self.size(dst);
            self.transfer(Loc::Reg(dst), Loc::Reg(src), size);
        }
        self.count(f.ty, Loc::In(dst, off), false);
        self.write(Loc::In(dst, off), &keep);
        if let Some(bit) = f.bit {
            let at = (body.absent + bit as usize / 8) as i32;
            let x = self.fload(I8, dst, at);
            let x = self.b.ins().band_imm_s(x, i64::from(!(1u8 << (bit % 8))));
            self.fstore_at(x, dst, at);
        }
    }

    /// The bytes of register `r` (`n` of them), in pieces to be written at
    /// offset `to`.
    fn read_value(&mut self, r: Reg, to: i32, n: usize) -> Vec<(i32, V)> {
        let ps = match self.var(r) {
            Some((_, ty)) => vec![(0, ty)],
            None => pieces(0, to, n),
        };
        self.read(Loc::Reg(r), &ps)
    }

    /// `Call` (spec/typed.md §6.20): the callee's code called through its
    /// `Env` with the values given in machine registers ([`passes`]) and
    /// this flow's depth; what it gives returned in one, or written through
    /// `out` when it is not a word; a failure told in the context.
    fn call(&mut self, dst: Reg, call: u32) {
        let callee = &self.prog.flows[self.fl.callees[call as usize] as usize];
        let c = &self.fl.tir.calls[call as usize];
        let (passes, arity) = passes(self.l, callee);
        let word = gives_word(self.l, callee);
        let callees = self.b.ins().load(I64, mem(), self.env, ENV_CALLEES);
        let cenv = self.b.ins().load(I64, mem(), callees, (call * 8) as i32);
        let code = self.b.ins().load(I64, mem(), cenv, ENV_CODE);
        let out = match word {
            true => self.iconst(0),
            false => self.addr_out(dst),
        };
        // The callee's depth: one more than this flow's, or more for a call
        // made below its own level (a flow put in place in itself).
        let level = match c.more {
            0 => self.level,
            m => self.b.ins().iadd_imm_s(self.level, i64::from(m)),
        };
        let mut args = vec![self.ctx, cenv, level, out];
        let mut over = vec![];
        for (k, &r) in c.args.iter().enumerate() {
            match passes[k] {
                Pass::Word => {
                    let x = self.get(r);
                    let x = match self.size(r) {
                        1 => self.b.ins().uextend(I64, x),
                        _ => x,
                    };
                    args.push(x);
                }
                Pass::Words(n) => {
                    let ws = self.words_of(r, n as usize);
                    args.extend(ws);
                }
                Pass::At => {
                    let a = self.address(Loc::Reg(r));
                    args.push(a);
                }
                Pass::Over(_) => {
                    let a = self.address(Loc::Reg(r));
                    over.push(a);
                }
            }
        }
        if !over.is_empty() {
            let slot = self.b.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (over.len() * 8) as u32,
                3,
            ));
            for (j, &a) in over.iter().enumerate() {
                self.b.ins().stack_store(I64, a, slot, (j * 8) as i32);
            }
            let at = self.b.ins().stack_addr(I64, slot, 0);
            args.push(at);
        }
        debug_assert_eq!(args.len(), 4 + arity, "the callee's arity");
        let sig = self.flow_sig(arity);
        let inst = self.b.ins().call_indirect(sig, code, &args);
        let v = self.b.inst_results(inst)[0];
        let failed = self.b.ins().load(I64, mem(), self.ctx, CTX_FAILED);
        self.on_status(failed);
        match word {
            true => {
                let v = match self.size(dst) {
                    1 => self.b.ins().ireduce(I8, v),
                    _ => v,
                };
                self.set(dst, v);
            }
            false => self.reload(dst),
        }
    }

    /// The signature of a flow's code of `arity` words of arguments.
    fn flow_sig(&mut self, arity: usize) -> SigRef {
        if let Some(s) = self.flow_sigs.get(&arity) {
            return *s;
        }
        let s = self.b.import_signature(flow_signature(self.cc, arity));
        self.flow_sigs.insert(arity, s);
        s
    }

    /// The bytes of register `r` as `n` words (the last one's bytes past
    /// its size zero, or as they are in its machine words).
    fn words_of(&mut self, r: Reg, n: usize) -> Vec<V> {
        if self.split(r) {
            return (0..n)
                .map(|k| self.word_get(r, 8 * k as i32, I64))
                .collect();
        }
        let mut ws: Vec<Option<V>> = vec![None; n];
        let size = self.size(r);
        for (k, ty) in pieces(0, 0, size) {
            let x = self.fload(ty, r, k);
            let x = match ty == I64 {
                true => x,
                false => self.b.ins().uextend(I64, x),
            };
            let (wk, sh) = ((k / 8) as usize, k % 8);
            let x = match sh {
                0 => x,
                _ => self.b.ins().ishl_imm_u(x, i64::from(sh * 8)),
            };
            ws[wk] = Some(match ws[wk] {
                Some(w) => self.b.ins().bor(w, x),
                None => x,
            });
        }
        ws.into_iter()
            .map(|w| w.unwrap_or_else(|| self.b.ins().iconst(I64, 0)))
            .collect()
    }

    // ----- ends of blocks -----

    fn term(&mut self, bi: BlockId) {
        let tir = &self.fl.tir;
        match tir.blocks[bi as usize].end {
            Term::Jmp(t) => {
                let to = self.blocks[t as usize];
                match self.roomy_pre[bi as usize] {
                    Some(k) => {
                        let ok = self.roomy_test(k);
                        let fast = self.roomy[k].fast[t as usize].expect("the loop's head");
                        // The copy entered through a block of its own, the
                        // values its loop reads given to it anew: held
                        // where that loop wants them, apart from where
                        // the other copy, which calls the kernel, holds
                        // them.
                        let enter = self.b.create_block();
                        let mut args = vec![];
                        for f in self.roomy[k].fixed.iter_mut().filter(|f| f.2) {
                            let ty = self.b.func.dfg.value_type(f.1);
                            args.push(f.1.into());
                            f.1 = self.b.append_block_param(enter, ty);
                        }
                        self.b.ins().brif(ok, enter, &args, to, &[]);
                        self.b.switch_to_block(enter);
                        for j in 0..self.roomy[k].lists.len() {
                            let (l, v) = (self.roomy[k].lists[j].0, self.roomy[k].lens[j]);
                            let b = self.get(l);
                            let n = self.b.ins().load(I64, mem(), b, LIST_LEN as i32);
                            self.b.def_var(v, n);
                        }
                        self.b.ins().jump(fast, &[]);
                    }
                    None => {
                        self.b.ins().jump(to, &[]);
                    }
                }
            }
            Term::Br { cond, t, f } => {
                if let Some((x, lo, hi, inside, outside)) = self.range_test(bi) {
                    // One unsigned comparison: `x` in `lo..=hi` exactly
                    // when `x - lo` (wrapping) is at most `hi - lo`.
                    let x = self.get(x);
                    let d = match lo {
                        0 => x,
                        _ => self.b.ins().iadd_imm_s(x, lo.wrapping_neg()),
                    };
                    let c = self.b.ins().icmp_imm_s(
                        IntCC::UnsignedLessThanOrEqual,
                        d,
                        hi.wrapping_sub(lo),
                    );
                    let (t, f) = (self.blocks[inside as usize], self.blocks[outside as usize]);
                    self.b.ins().brif(c, t, &[], f, &[]);
                    return;
                }
                if let Some((a, b, ne)) = self.fused.take() {
                    let (t, f) = (self.blocks[t as usize], self.blocks[f as usize]);
                    let (t, f) = if ne { (f, t) } else { (t, f) };
                    self.text_branch(a, b, t, f);
                    return;
                }
                if let Some((op, a, b)) = self.int_fused.take() {
                    let (t, f) = (self.blocks[t as usize], self.blocks[f as usize]);
                    self.int_branch(op, a, b, t, f);
                    return;
                }
                let c = self.get(cond);
                if self.loop_heads[bi as usize] == Some(t) {
                    // The head of a loop going on into its body when true:
                    // the branch is taken to leave it, so that the body is
                    // laid out next (Cranelift lays out a branch's second
                    // target after it, unless the first reaches it), and a
                    // round takes one branch, the jump back, not two. The
                    // comparison is inverted by Cranelift's optimizations
                    // (`speed`), not made again.
                    let nc = self.b.ins().icmp_imm_s(IntCC::Equal, c, 0);
                    let (t, f) = (self.blocks[t as usize], self.blocks[f as usize]);
                    self.b.ins().brif(nc, f, &[], t, &[]);
                    return;
                }
                let (t, f) = (self.blocks[t as usize], self.blocks[f as usize]);
                self.b.ins().brif(c, t, &[], f, &[]);
            }
            Term::Switch { src, table } => self.switch(src, table),
            Term::Ret { src } | Term::Yield { src } => {
                let v = match gives_word(self.l, self.fl) {
                    true => {
                        let v = self.get(src);
                        match self.size(src) {
                            1 => self.b.ins().uextend(I64, v),
                            _ => v,
                        }
                    }
                    false => {
                        // Made in `out` already: the record given back by
                        // the block's last instruction, or the register
                        // kept there.
                        if !std::mem::take(&mut self.built_out) && self.home != Some(src) {
                            let n = self.l.get(tir.gives).size;
                            let out = self.out;
                            self.transfer(Loc::At(out, 0), Loc::Reg(src), n);
                        }
                        self.iconst(0)
                    }
                };
                self.leave();
                self.b.ins().return_(&[v]);
            }
            Term::Stop { src } | Term::NoMatch { src } => {
                self.spill_frame(src);
                self.end(bi)
            }
            Term::Fail { .. } => self.end(bi),
        }
    }

    /// Two exact comparisons of one integer register with constants, the
    /// second alone in the block the first goes to on one side, both
    /// going to one block on that side (`x < 0 or x > 10000`, `x >= 0 and
    /// x <= 9`): the range of `x` that leads to the other block, when it
    /// is one interval, for [`Gen::term`] to test with one unsigned
    /// comparison, skipping the second block on that path. Gives `x`, the
    /// interval's ends (`lo..=hi`), the block `x` goes to when in it and
    /// the one when not.
    fn range_test(&self, bi: BlockId) -> Option<(Reg, i64, i64, BlockId, BlockId)> {
        let tir = &self.fl.tir;
        let a = &tir.blocks[bi as usize];
        let Term::Br { cond, t, f } = a.end else {
            return None;
        };
        let (x, p1) = self.int_test(a.code.last()?, cond)?;
        // `or`: the second test where the first is false, both true to `t`;
        // `and`: the second where the first is true, both false to `f`.
        for or in [true, false] {
            let next = if or { f } else { t };
            if next == bi {
                continue;
            }
            let b = &tir.blocks[next as usize];
            let Term::Br {
                cond: c2,
                t: t2,
                f: f2,
            } = b.end
            else {
                continue;
            };
            if (or && t2 != t) || (!or && f2 != f) {
                continue;
            }
            // The second block: its test, after maybe the constant it
            // compares with, nothing else; what it writes read nowhere
            // else (it is not run on the path made here).
            let (k, last) = match b.code.as_slice() {
                [last] => (None, last),
                [Inst::Const { dst, .. }, last] => (Some(*dst), last),
                _ => continue,
            };
            let Some((x2, p2)) = self.int_test(last, c2) else {
                continue;
            };
            if x2 != x || Some(x) == k || self.uses[c2 as usize] != 1 {
                continue;
            }
            if let Some(k) = k
                && (self.uses[k as usize] != 1 || self.const_ints[k as usize].is_none())
            {
                continue;
            }
            // The interval of `x` that goes to the one side.
            let (lo, hi) = if or {
                // To `f2` when both are false.
                let (l1, h1) = not_interval(p1)?;
                let (l2, h2) = not_interval(p2)?;
                (l1.max(l2), h1.min(h2))
            } else {
                // To `t2` when both are true.
                let (l1, h1) = p1;
                let (l2, h2) = p2;
                (l1.max(l2), h1.min(h2))
            };
            if lo > hi {
                continue;
            }
            return Some(match or {
                true => (x, lo, hi, f2, t),
                false => (x, lo, hi, t2, f),
            });
        }
        None
    }

    /// `i`, when it writes `cond` with an exact comparison of an integer
    /// register with a constant: the register, and the interval of it
    /// that makes `cond` true (`None` when that is not one interval:
    /// `!=`).
    fn int_test(&self, i: &Inst, cond: Reg) -> Option<(Reg, (i64, i64))> {
        let Inst::ICmp {
            op,
            exact: true,
            dst,
            a,
            b,
        } = *i
        else {
            return None;
        };
        if dst != cond || a == dst || b == dst {
            return None;
        }
        let ints = &self.const_ints;
        let (x, c, op) = match (ints[a as usize], ints[b as usize]) {
            (None, Some(c)) => (a, c, op),
            (Some(c), None) => (
                b,
                c,
                match op {
                    CmpOp::Lt => CmpOp::Gt,
                    CmpOp::Le => CmpOp::Ge,
                    CmpOp::Gt => CmpOp::Lt,
                    CmpOp::Ge => CmpOp::Le,
                    o => o,
                },
            ),
            _ => return None,
        };
        if !matches!(self.kind(x), Kind::Integer) || self.var(x).is_none() {
            return None;
        }
        let r = match op {
            CmpOp::Eq => (c, c),
            CmpOp::Ne => return None,
            CmpOp::Lt => (i64::MIN, c.checked_sub(1)?),
            CmpOp::Le => (i64::MIN, c),
            CmpOp::Gt => (c.checked_add(1)?, i64::MAX),
            CmpOp::Ge => (c, i64::MAX),
        };
        Some((x, r))
    }

    /// A block that ends the flow with a failure: the kernel makes it
    /// (nothing to unwind: the flow gave what it held to the end).
    fn end(&mut self, bi: BlockId) {
        let b = self.iconst(i64::from(bi));
        let fr = self.fr();
        self.call_kernel(K::End, &[self.ctx, self.env, fr, b]);
        let failed = self.failed;
        self.b.ins().jump(failed, &[]);
    }

    fn switch(&mut self, src: Reg, table: u32) {
        let s = &self.fl.tir.switches[table as usize];
        let options_only = s.cases.iter().all(|(c, _)| matches!(c, Case::Option(_)));
        let default = self.blocks[s.default as usize];
        let mut sw = Switch::new();
        let mut seen = std::collections::HashSet::new();
        let choice_word = match self.kind(src) {
            Kind::Choice { .. } => true,
            // In place, the option word is a choice's, first.
            Kind::Variant(v) => v.in_place,
            _ => false,
        };
        match self.kind(src) {
            _ if choice_word && options_only => {
                for (c, b) in s.cases.iter() {
                    let Case::Option(o) = c else { unreachable!() };
                    let key = (u128::from(*o) << 1) | 1;
                    if seen.insert(key) {
                        sw.set_entry(key, self.blocks[*b as usize]);
                    }
                }
                // An option is an odd word; an answer outside the list (the
                // address of a block) goes to the default.
                let w = self.get(src);
                let odd = self.b.ins().band_imm_s(w, 1);
                let options = self.b.create_block();
                self.b.ins().brif(odd, options, &[], default, &[]);
                self.b.switch_to_block(options);
                sw.emit(self.b, w, default);
            }
            Kind::Variant(_) if options_only => {
                for (c, b) in s.cases.iter() {
                    let Case::Option(o) = c else { unreachable!() };
                    if seen.insert(u128::from(*o)) {
                        sw.set_entry(u128::from(*o), self.blocks[*b as usize]);
                    }
                }
                let p = self.get(src);
                let o = self.b.ins().load(I64, mem(), p, VARIANT_FIELDS as i32);
                sw.emit(self.b, o, default);
            }
            Kind::Text if s.cases.iter().all(|(c, _)| matches!(c, Case::Text(_))) => {
                // A text kept in place is a case when its two words are
                // the case's (a longer case is never kept in place, so it
                // is never one); a shared text is looked at by the kernel.
                // One character or none ([`one_char_regs`]) is always kept
                // in place, its second word zero.
                let one_char = self.chars[src as usize];
                let inline = self.b.create_block();
                let shared = self.b.create_block();
                if one_char {
                    self.b.ins().jump(inline, &[]);
                } else {
                    let data = self.fload(I64, src, TEXT_DATA_AT as i32);
                    self.b.ins().brif(data, shared, &[], inline, &[]);
                }
                self.b.switch_to_block(inline);
                let w0 = self.fload(I64, src, 0);
                let w1 = self.fload(I64, src, 8);
                // The cases by their first word (the lengths and the first
                // six bytes), in the order they are written; the first of
                // two equal cases is the one taken.
                let mut done = std::collections::HashSet::new();
                let mut by_first: Vec<(u64, Vec<(u64, BlockId)>)> = vec![];
                for (c, b) in s.cases.iter() {
                    let Case::Text(t) = c else { unreachable!() };
                    let Some([c0, c1]) = t.words() else { continue };
                    if !done.insert((c0, c1)) {
                        continue;
                    }
                    match by_first.iter_mut().find(|(f, _)| *f == c0) {
                        Some((_, second)) => second.push((c1, *b)),
                        None => by_first.push((c0, vec![(c1, *b)])),
                    }
                }
                // Each group: its second words compared one by one.
                let group = |g: &mut Self, second: &[(u64, BlockId)]| {
                    for &(c1, b) in second {
                        if one_char {
                            // Its second word zero: only such a case.
                            if c1 == 0 {
                                g.b.ins().jump(g.blocks[b as usize], &[]);
                                return;
                            }
                            continue;
                        }
                        let x1 = g.b.ins().bxor_imm_s(w1, c1 as i64);
                        let next = g.b.create_block();
                        let to = g.blocks[b as usize];
                        g.b.ins().brif(x1, next, &[], to, &[]);
                        g.b.switch_to_block(next);
                    }
                    g.b.ins().jump(default, &[]);
                };
                if by_first.len() <= 4 {
                    // A few cases: compared one by one.
                    for (c0, second) in &by_first {
                        let x0 = self.b.ins().bxor_imm_s(w0, *c0 as i64);
                        let here = self.b.create_block();
                        let next = self.b.create_block();
                        self.b.ins().brif(x0, next, &[], here, &[]);
                        self.b.switch_to_block(here);
                        group(self, second);
                        self.b.switch_to_block(next);
                    }
                    self.b.ins().jump(default, &[]);
                } else {
                    // Many: the first word found by a search Cranelift
                    // builds (a tree of comparisons), then the second.
                    let mut groups = vec![];
                    for (c0, second) in &by_first {
                        let here = self.b.create_block();
                        sw.set_entry(u128::from(*c0), here);
                        groups.push((here, second));
                    }
                    sw.emit(self.b, w0, default);
                    for (here, second) in groups {
                        self.b.switch_to_block(here);
                        group(self, second);
                    }
                }
                self.b.switch_to_block(shared);
                if one_char {
                    // Never reached.
                    self.b.ins().jump(default, &[]);
                } else {
                    self.switch_by_kernel(src, table);
                }
            }
            _ => self.switch_by_kernel(src, table),
        }
    }

    /// A `Switch` whose case the kernel finds: its block is the answer.
    fn switch_by_kernel(&mut self, src: Reg, table: u32) {
        let s = &self.fl.tir.switches[table as usize];
        let default = self.blocks[s.default as usize];
        let mut sw = Switch::new();
        {
            {
                self.spill_frame(src);
                let r = self.iconst(i64::from(src));
                let t = self.iconst(i64::from(table));
                let fr = self.fr();
                let to = self
                    .call_kernel(K::Switch, &[self.ctx, self.env, fr, r, t])
                    .expect("a block");
                let mut targets: Vec<BlockId> = s.cases.iter().map(|(_, b)| *b).collect();
                targets.sort_unstable();
                targets.dedup();
                for b in targets {
                    sw.set_entry(u128::from(b), self.blocks[b as usize]);
                }
                sw.emit(self.b, to, default);
            }
        }
    }
}

/// The pieces a value of `size` bytes is read and written in, each at its
/// offset from the value's start: 8, 4, 2 or 1 bytes, each aligned to its
/// size both where the value is read (`a` from an aligned start) and
/// where it is written (`b`). So a piece never crosses a word of a
/// register held in machine words.
fn pieces(a: i32, b: i32, size: usize) -> Vec<(i32, Type)> {
    let mut out = vec![];
    let mut k = 0usize;
    while k < size {
        let (x, y) = (a as usize + k, b as usize + k);
        let n = [8usize, 4, 2, 1]
            .into_iter()
            .find(|&n| n <= size - k && x % n == 0 && y % n == 0)
            .expect("one byte always fits");
        let ty = match n {
            8 => I64,
            4 => types::I32,
            2 => types::I16,
            _ => I8,
        };
        out.push((k as i32, ty));
        k += n;
    }
    out
}

/// `loc` moved `d` bytes on.
fn shift(loc: Loc, d: i32) -> Loc {
    match loc {
        Loc::Reg(r) => Loc::In(r, d),
        Loc::In(r, o) => Loc::In(r, o + d),
        Loc::At(a, o) => Loc::At(a, o + d),
    }
}

/// The most bytes of a register held in machine words.
const WORDS_MAX: usize = 80;

/// Whether a register of type `t` may be held in machine words: a text, an
/// optional text, a record or a choice with fields kept in place, or an
/// optional one beside its flag, of more than a word and at most
/// [`WORDS_MAX`] bytes, holding no `dyn` value (which only the kernel
/// counts).
fn in_words(l: &Layouts, t: TypeId) -> bool {
    let lay = l.get(t);
    let kind = match &lay.kind {
        Kind::Optional {
            inner,
            niche: Niche::Flag { .. },
        } => &l.get(*inner).kind,
        k => k,
    };
    let fits = lay.size > 8 && lay.size <= WORDS_MAX;
    let shape = matches!(
        kind,
        Kind::Text
            | Kind::Optional {
                niche: Niche::Text,
                ..
            }
            | Kind::Record { boxed: false, .. }
    ) || matches!(kind, Kind::Variant(v) if v.in_place);
    fn no_dyn(l: &Layouts, ptrs: &[Ptr]) -> bool {
        ptrs.iter().all(|p| match *p {
            Ptr::Dyn(_) => false,
            Ptr::Guarded { inner, .. } => no_dyn(l, &l.get(inner).pointers),
            _ => true,
        })
    }
    fits && shape && no_dyn(l, &lay.pointers)
}

/// Which registers of `fl` are held in machine words (a Cranelift variable
/// for each 8 bytes) rather than in the frame ([`in_words`]; spec/typed.md
/// §6.18). The frame is what the kernel's functions, the typed engine (an
/// instruction not compiled), the unwinds and the ends of the flow read
/// and write; a register held in words is written there just before one
/// of them reads it, and read back after one writes it ([`Gen::spill`],
/// [`Gen::reload`]). That is right whichever registers are chosen; the
/// choice is only of where it pays:
///
/// - a register more of whose instructions hand it to the kernel or the
///   typed engine than not stays in the frame, where it would be written
///   each time anyway; one that reaches them only on a rare path (a shared
///   text compared by the kernel, a message made on a failure) is held in
///   words, and written to the frame on that path;
/// - an input given by its address ([`Pass::At`]) that the flow never
///   writes stays in the frame, where it is copied: read there where it
///   is used, rather than held through the whole flow. One given in
///   machine words ([`Pass::Words`]) is held by the same rule as the
///   others (spec/typed.md §6.20).
fn held_in_words(fl: &Flow, l: &Layouts) -> Vec<bool> {
    let tir = &fl.tir;
    let kind = |r: Reg| &l.get(fl.slots[r as usize].ty).kind;
    let mut held: Vec<bool> = fl.slots.iter().map(|s| in_words(l, s.ty)).collect();
    // For each register, the instructions that hand it to the kernel or
    // the typed engine, and the others.
    let uses = std::cell::RefCell::new(vec![(0u32, 0u32); held.len()]);
    for i in tir.blocks.iter().flat_map(|b| b.code.iter()) {
        // The instructions compiled to code that reads and writes the
        // registers' bytes itself (a function of the kernel only on a
        // rare path).
        let native = match *i {
            Inst::Const { .. }
            | Inst::Copy { .. }
            | Inst::Move { .. }
            | Inst::Record { .. }
            | Inst::Field { .. }
            | Inst::Take { .. }
            | Inst::Lift { .. }
            | Inst::OptionField { .. }
            | Inst::List { .. }
            | Inst::Push { .. }
            | Inst::Reserve { .. }
            | Inst::Index { .. }
            | Inst::ItemAt { .. }
            | Inst::Call { .. }
            | Inst::Dup { .. }
            | Inst::Drop { .. }
            | Inst::DropField { .. } => true,
            Inst::Convert { how, .. } => !matches!(how, Conv::Widen),
            Inst::Eq { a, .. } => matches!(kind(a), Kind::Text | Kind::Integer | Kind::YesNo),
            Inst::Narrow { src, .. } | Inst::IsMissing { src, .. } => !matches!(
                kind(src),
                Kind::Optional {
                    niche: Niche::Same,
                    ..
                }
            ),
            Inst::Len { src, .. } => {
                matches!(kind(src), Kind::Text | Kind::Bytes | Kind::List { .. })
            }
            Inst::With { src, .. } => matches!(kind(src), Kind::Record { .. }),
            Inst::Kernel { f, .. } => matches!(
                f,
                KFn::PartText
                    | KFn::Normalize
                    | KFn::IsLetter
                    | KFn::IsNumeric
                    | KFn::IsMark
                    | KFn::CharacterCode
                    | KFn::ByteAt
                    | KFn::IntAt(_)
            ),
            _ => false,
        };
        let count = |r: Reg| {
            let u = &mut uses.borrow_mut()[r as usize];
            match native {
                true => u.1 += 1,
                false => u.0 += 1,
            }
        };
        tir.defs_uses(i, &mut { count }, &mut { count });
    }
    for (r, (frame, words)) in uses.into_inner().into_iter().enumerate() {
        if frame > words {
            held[r] = false;
        }
    }
    let written = std::cell::RefCell::new(vec![false; held.len()]);
    for i in tir.blocks.iter().flat_map(|b| b.code.iter()) {
        tir.defs_uses(i, &mut |_| {}, &mut |r| {
            written.borrow_mut()[r as usize] = true
        });
        if let Inst::Lift { src, .. } | Inst::With { src, .. } = *i {
            written.borrow_mut()[src as usize] = true;
        }
    }
    let written = written.into_inner();
    let (passes, _) = passes(l, fl);
    for (&r, p) in tir.inputs.iter().zip(passes) {
        if !written[r as usize] && matches!(p, Pass::At | Pass::Over(_)) {
            held[r as usize] = false;
        }
    }
    // The result, when it is a record of four words or more kept in
    // place, is written where the caller asked for it (`out`, see
    // [`home_reg`]) rather than held in words and copied there at the
    // end: as a record given by its address ([`by_address`]), it is
    // mostly read a field or two at a time (spec/typed.md §6.35).
    if by_address(l, tir.gives)
        && !tir
            .blocks
            .iter()
            .any(|b| matches!(b.end, Term::Yield { .. }))
    {
        for b in &tir.blocks {
            if let Term::Ret { src } = b.end
                && !tir.inputs.contains(&src)
            {
                held[src as usize] = false;
            }
        }
    }
    held
}

/// The register of `fl` kept where the caller asked for the result
/// (`out`) instead of in the frame (spec/typed.md §6.34): of the type the
/// flow gives, in memory (not an input, not a word, not held in machine
/// words), given back by the most `finish with`s, at least one; none for a
/// flow whose result is a word, or that runs `together` (its branches give
/// their values apart).
///
/// This is sound because nothing reads `out` but the flow, until it ends:
/// the caller's register given as `out` holds nothing while the call runs
/// (it is being written), the inputs given at an address are copied to
/// the frame when the flow starts, before anything is written, and a flow
/// that fails leaves `out` to nobody (the caller unwinds without its
/// register). A `finish with` another register writes over it: by then it
/// holds nothing (the flow gives one value and drops the rest), and the
/// value given is read whole before it is written.
pub(crate) fn home_reg(fl: &Flow, l: &Layouts) -> Option<Reg> {
    let tir = &fl.tir;
    if gives_word(l, fl) {
        return None;
    }
    let held = held_in_words(fl, l);
    let mut rets = vec![0u32; fl.slots.len()];
    for b in &tir.blocks {
        match b.end {
            Term::Ret { src } => rets[src as usize] += 1,
            Term::Yield { .. } => return None,
            _ => {}
        }
        if b.code.iter().any(|i| matches!(i, Inst::Together { .. })) {
            return None;
        }
    }
    let gives = l.get(tir.gives).size;
    (0..fl.slots.len())
        .filter(|&r| {
            let s = fl.slots[r];
            rets[r] > 0
                && s.ty == tir.gives
                && s.size as usize == gives
                && !matches!(s.size, 1 | 8)
                && !held[r]
                && !tir.inputs.contains(&(r as Reg))
        })
        .max_by_key(|&r| (rets[r], std::cmp::Reverse(r)))
        .map(|r| r as Reg)
}

/// [`push_runs`]: an `add` of a run after its first.
const IN_RUN: u32 = u32::MAX;

/// For each instruction of block `bi` of `fl`: the `add`s to one list in a
/// run (spec/typed.md §6.34), the first of each run of two or more marked
/// with the run's length, the others with [`IN_RUN`]; 0 for the rest. A
/// run is the `add`s to one list with nothing between them reading or
/// writing that list (other instructions, and `add`s to other lists, may
/// come between): its room is made once, at its first, and none of them
/// looks at the list's count or room again. Nothing between them changes
/// the list's block or its count, and each `add` sets the length as it
/// goes, so a failure between two of them unwinds the list as it is.
fn push_runs(fl: &Flow, bi: BlockId) -> Vec<u32> {
    let tir = &fl.tir;
    let code = &tir.blocks[bi as usize].code;
    let mut out = vec![0u32; code.len()];
    // The run going on of each list: the positions of its `add`s.
    let mut open: HashMap<Reg, Vec<usize>> = HashMap::new();
    let close = |out: &mut Vec<u32>, run: Vec<usize>| {
        if run.len() >= 2 {
            out[run[0]] = run.len() as u32;
            for &k in &run[1..] {
                out[k] = IN_RUN;
            }
        }
    };
    for (k, i) in code.iter().enumerate() {
        let own = match *i {
            Inst::Push { list, .. } => Some(list),
            _ => None,
        };
        let regs = std::cell::RefCell::new(vec![]);
        tir.defs_uses(i, &mut |r| regs.borrow_mut().push(r), &mut |r| {
            regs.borrow_mut().push(r)
        });
        for r in regs.into_inner() {
            if Some(r) != own
                && let Some(run) = open.remove(&r)
            {
                close(&mut out, run);
            }
        }
        if let Some(list) = own {
            open.entry(list).or_default().push(k);
        }
    }
    for (_, run) in open {
        close(&mut out, run);
    }
    out
}

/// For each register of `fl`, the constant that is all it is ever written
/// (not an input, one `Const` and no other write, never read before it),
/// else `None`.
fn const_regs(fl: &Flow) -> Vec<Option<&Konst>> {
    let tir = &fl.tir;
    let mut writes = vec![0u32; tir.regs.len()];
    let mut known = vec![None; tir.regs.len()];
    for &r in &tir.inputs {
        writes[r as usize] += 1;
    }
    for i in tir.blocks.iter().flat_map(|b| b.code.iter()) {
        tir.defs_uses(i, &mut |_| {}, &mut |r| writes[r as usize] += 1);
        // Registers changed in place, which `defs_uses` does not count as
        // written: a `repeat while`'s count of rounds, a list or table.
        if let Inst::Tick { counter: r, .. }
        | Inst::Push { list: r, .. }
        | Inst::Reserve { list: r, .. }
        | Inst::TableSet { table: r, .. }
        | Inst::TableRemove { table: r, .. } = *i
        {
            writes[r as usize] += 2;
        }
        if let Inst::Const { dst, k } = *i {
            known[dst as usize] = Some(&tir.consts[k as usize]);
        }
    }
    // A register some path may read before it is written (its frame
    // bytes zeroed at the start) is not known either.
    let zeroed = |r: usize| {
        let at = fl.slots[r].at;
        fl.zero().iter().any(|&(from, to)| from <= at && at < to)
    };
    known
        .into_iter()
        .zip(writes)
        .enumerate()
        .map(|(r, (k, n))| k.filter(|_| n == 1 && !zeroed(r)))
        .collect()
}

/// For each register of `fl`, the words of the constant text kept in place
/// that is all it is ever written ([`const_regs`]), else `None`
/// ([`Gen::const_texts`]).
fn const_texts(fl: &Flow) -> Vec<Option<[u64; 2]>> {
    const_regs(fl)
        .into_iter()
        .map(|k| match k {
            Some(Konst::Text(t)) => t.words(),
            _ => None,
        })
        .collect()
}

/// For each register of `fl`, whether it is a text held in machine words
/// ([`held_in_words`]) that is only ever one character or none: not an
/// input, and written only by `part(t, i, i)` (one register both ends),
/// which gives at most one character, a text kept in place (at most four
/// bytes: `Text::chars_range`, `part_range`). Its second word and its data
/// word are then zero wherever it is read (a register read before it is
/// written is zeroed), so only its first word is held ([`Gen::chars`]):
/// the lexers' `part(line, col, col)`, tested by `is_letter` and compared
/// with `"_"` (spec/typed.md §6.48).
fn one_char_regs(fl: &Flow, held: &[bool]) -> Vec<bool> {
    let tir = &fl.tir;
    let mut ok: Vec<bool> = held.to_vec();
    let mut written = vec![false; ok.len()];
    for &r in &tir.inputs {
        ok[r as usize] = false;
    }
    for i in tir.blocks.iter().flat_map(|b| b.code.iter()) {
        let (_, writes) = touched(tir, i);
        let one = match *i {
            Inst::Kernel {
                f: KFn::PartText,
                dst,
                args,
            } => {
                let a = &tir.lists[args as usize];
                (a[1] == a[2]).then_some(dst)
            }
            _ => None,
        };
        for r in writes {
            written[r as usize] = true;
            if one != Some(r) {
                ok[r as usize] = false;
            }
        }
        if let Inst::Lift { src, .. } | Inst::With { src, .. } = *i {
            ok[src as usize] = false;
        }
    }
    ok.iter().zip(&written).map(|(&o, &w)| o && w).collect()
}

/// For each register of `fl`, whether it has [`Gen::char_views`]: an
/// input text held in machine words, never written, that some `part(t, i,
/// i)` reads one character of.
fn char_view_regs(fl: &Flow, held: &[bool]) -> Vec<bool> {
    let tir = &fl.tir;
    let mut read = vec![false; held.len()];
    let mut written = vec![false; held.len()];
    for i in tir.blocks.iter().flat_map(|b| b.code.iter()) {
        let (_, writes) = touched(tir, i);
        for r in writes {
            written[r as usize] = true;
        }
        if let Inst::Lift { src, .. } | Inst::With { src, .. } = *i {
            written[src as usize] = true;
        }
        if let Inst::Kernel {
            f: KFn::PartText,
            args,
            ..
        } = *i
        {
            let a = &tir.lists[args as usize];
            if a[1] == a[2] {
                read[a[0] as usize] = true;
            }
        }
    }
    (0..held.len())
        .map(|r| {
            held[r]
                && read[r]
                && !written[r]
                && tir.inputs.contains(&(r as Reg))
                && matches!(fl.slots[r].size, 24)
        })
        .collect()
}

/// For each block of the flow that is the head of a loop (a block jumped
/// back to from a block after it) and ends in a branch with one side in the
/// loop and the other out of it: the side in the loop.
fn loop_heads(fl: &Flow) -> Vec<Option<BlockId>> {
    let tir = &fl.tir;
    let n = tir.blocks.len();
    let succs = |b: usize| -> Vec<usize> {
        match tir.blocks[b].end {
            Term::Jmp(t) => vec![t as usize],
            Term::Br { t, f, .. } => vec![t as usize, f as usize],
            Term::Switch { table, .. } => tir.switches[table as usize]
                .cases
                .iter()
                .map(|c| c.1 as usize)
                .chain(std::iter::once(
                    tir.switches[table as usize].default as usize,
                ))
                .collect(),
            _ => vec![],
        }
    };
    let mut preds = vec![vec![]; n];
    for b in 0..n {
        for s in succs(b) {
            preds[s].push(b);
        }
    }
    let mut heads = vec![None; n];
    for h in 0..n {
        let Term::Br { t, f, .. } = tir.blocks[h].end else {
            continue;
        };
        let latches: Vec<usize> = preds[h].iter().copied().filter(|&p| p >= h).collect();
        if latches.is_empty() {
            continue;
        }
        // The loop: the blocks that reach a latch without going through
        // the head.
        let mut body = vec![false; n];
        body[h] = true;
        let mut work = latches;
        while let Some(b) = work.pop() {
            if std::mem::replace(&mut body[b], true) {
                continue;
            }
            work.extend(preds[b].iter().copied());
        }
        if body[t as usize] && t as usize != h && !body[f as usize] {
            heads[h] = Some(t);
        }
    }
    heads
}

/// A loop whose `add`s to some lists have their room made before it
/// ([`roomy_loops`]).
#[derive(Clone)]
struct Roomy {
    /// The block before the loop, which makes the room and goes to its
    /// head.
    pre: BlockId,
    /// The loop's counter and bound: it goes on while `ctr < bnd` (or `ctr
    /// <= bnd`, `le`).
    ctr: Reg,
    bnd: Reg,
    le: bool,
    /// The lists, each with how many `add`s to it the loop has.
    lists: Vec<(Reg, u32)>,
    /// The loop's blocks.
    body: Vec<bool>,
    /// The registers the loop never writes, each with whether it reads
    /// it (its lists' are written only by its `add`s, which in its copy
    /// write the list's block, never the register).
    fixed_regs: Vec<(Reg, bool)>,
    /// Their values as the loop starts, those held in machine registers,
    /// with whether the loop reads them ([`Gen::roomy_test`]).
    fixed: Vec<(Variable, V, bool)>,
    /// The copy of each of the loop's blocks ([`Gen::new`]).
    fast: Vec<Option<Block>>,
    /// For each list, the variable holding its length in that copy.
    lens: Vec<Variable>,
}

/// The successors of block `b` of `fl`.
fn successors(fl: &Flow, b: usize) -> Vec<usize> {
    let tir = &fl.tir;
    match tir.blocks[b].end {
        Term::Jmp(t) => vec![t as usize],
        Term::Br { t, f, .. } => vec![t as usize, f as usize],
        Term::Switch { table, .. } => tir.switches[table as usize]
            .cases
            .iter()
            .map(|c| c.1 as usize)
            .chain(std::iter::once(
                tir.switches[table as usize].default as usize,
            ))
            .collect(),
        _ => vec![],
    }
}

/// The registers instruction `i` reads, and those it writes (those it
/// changes in place too).
fn touched(tir: &Tir, i: &Inst) -> (Vec<Reg>, Vec<Reg>) {
    let (used, written) = (
        std::cell::RefCell::new(vec![]),
        std::cell::RefCell::new(vec![]),
    );
    tir.defs_uses(i, &mut |r| used.borrow_mut().push(r), &mut |r| {
        written.borrow_mut().push(r)
    });
    let mut written = written.into_inner();
    if let Inst::Tick { counter: r, .. }
    | Inst::Push { list: r, .. }
    | Inst::Reserve { list: r, .. }
    | Inst::TableSet { table: r, .. }
    | Inst::TableRemove { table: r, .. } = *i
    {
        written.push(r);
    }
    (used.into_inner(), written)
}

/// The loops whose `add`s can check nothing (spec/typed.md §6.45): a loop
/// that lowering gave room before it (`Reserve`, §6.26), whose `add`s to a
/// list are all the loop does with that list. Each such loop is compiled
/// twice ([`Gen::flow`]): its copy, entered when [`Gen::roomy_test`] finds
/// the room there, adds without looking at the list's count or room.
///
/// That copy is right when, as checked here:
///
/// - the block before the loop ends with the `Reserve`s, then goes to the
///   loop's head, which is entered from nowhere else, and each other block
///   of the loop only from the loop;
/// - the head compares the counter with the bound (`ctr < bnd` or `ctr <=
///   bnd`, as integers) and goes on into the loop when it holds;
/// - the bound is written nowhere in the loop, and the counter only by one
///   `Step` of one (no overflow: lowering made it), in a block every way
///   back to the head goes through;
/// - no block runs twice in a round (the loop holds no loop);
/// - the loop reads and writes a list only to add to it (`add x to list`,
///   `x` another register).
///
/// Then a round adds at most as many items to a list as the loop has
/// `add`s to it, the loop runs at most as many rounds as the counter has
/// steps to the bound, and the list held once stays held once.
fn roomy_loops(fl: &Flow, const_ints: &[Option<i64>]) -> Vec<Roomy> {
    let tir = &fl.tir;
    let n = tir.blocks.len();
    let mut preds = vec![vec![]; n];
    for b in 0..n {
        for s in successors(fl, b) {
            preds[s].push(b);
        }
    }
    let mut out = vec![];
    for pre in 0..n {
        let Term::Jmp(h) = tir.blocks[pre].end else {
            continue;
        };
        let h = h as usize;
        let reserved: Vec<Reg> = (tir.blocks[pre].code.iter().rev())
            .map_while(|i| match *i {
                Inst::Reserve { list, .. } => Some(list),
                _ => None,
            })
            .collect();
        if reserved.is_empty() || h <= pre {
            continue;
        }
        let head = &tir.blocks[h];
        let (
            &[
                Inst::ICmp {
                    op,
                    exact: true,
                    dst,
                    a: ctr,
                    b: bnd,
                },
            ],
            Term::Br { cond, t, f },
        ) = (&head.code[..], head.end)
        else {
            continue;
        };
        let le = match op {
            CmpOp::Lt => false,
            CmpOp::Le => true,
            _ => continue,
        };
        let (t, f) = (t as usize, f as usize);
        if cond != dst || ctr == bnd || t == h {
            continue;
        }
        let latches: Vec<usize> = preds[h].iter().copied().filter(|&p| p >= h).collect();
        if latches.is_empty() {
            continue;
        }
        let mut body = vec![false; n];
        body[h] = true;
        let mut work = latches.clone();
        while let Some(b) = work.pop() {
            if std::mem::replace(&mut body[b], true) {
                continue;
            }
            work.extend(preds[b].iter().copied());
        }
        if !body[t] || body[f] || body[pre] {
            continue;
        }
        // Entered at its head, from `pre` alone.
        let outside = |b: usize, p: usize| !body[p] && !(b == h && p == pre);
        if (0..n).any(|b| body[b] && preds[b].iter().any(|&p| outside(b, p))) {
            continue;
        }
        // No block twice in a round: no cycle once the ways back to the
        // head are taken away.
        let mut state = vec![0u8; n];
        let mut cyclic = false;
        let mut stack = vec![(t, 0usize)];
        state[t] = 1;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            let ss = successors(fl, b);
            if k == ss.len() {
                state[b] = 2;
                stack.pop();
                continue;
            }
            top.1 += 1;
            let s = ss[k];
            if s == h || !body[s] {
                continue;
            }
            match state[s] {
                0 => {
                    state[s] = 1;
                    stack.push((s, 0));
                }
                1 => {
                    cyclic = true;
                    break;
                }
                _ => {}
            }
        }
        if cyclic {
            continue;
        }
        // The counter's one step, the bound never written, and what the
        // loop does with each list.
        let mut step = None;
        let mut sound = true;
        let mut adds: Vec<(Reg, u32)> = reserved.iter().map(|&l| (l, 0)).collect();
        let (mut reads, mut writes) = (vec![false; tir.regs.len()], vec![false; tir.regs.len()]);
        for b in (0..n).filter(|&b| body[b]) {
            tir.term_uses(&tir.blocks[b].end, &mut |r| reads[r as usize] = true);
            for i in &tir.blocks[b].code {
                let (used, written) = touched(tir, i);
                used.iter().for_each(|&r| reads[r as usize] = true);
                written.iter().for_each(|&r| writes[r as usize] = true);
                if written.contains(&bnd) {
                    sound = false;
                }
                if written.contains(&ctr) {
                    match *i {
                        Inst::Int {
                            op: IntOp::Step,
                            dst,
                            a,
                            b: one,
                        } if dst == ctr
                            && a == ctr
                            && const_ints[one as usize] == Some(1)
                            && step.is_none() =>
                        {
                            step = Some(b)
                        }
                        _ => sound = false,
                    }
                }
                for (l, k) in adds.iter_mut() {
                    if !used.contains(l) && !written.contains(l) {
                        continue;
                    }
                    match *i {
                        Inst::Push { list, val, .. } if list == *l && val != *l => {
                            *k = k.saturating_add(1)
                        }
                        // Read or written otherwise: not this list.
                        _ => *k = u32::MAX,
                    }
                }
            }
            tir.term_uses(&tir.blocks[b].end, &mut |r| {
                for (l, k) in adds.iter_mut() {
                    if *l == r {
                        *k = u32::MAX;
                    }
                }
            });
        }
        let (Some(s), true) = (step, sound) else {
            continue;
        };
        // Every way from the loop's first block back to its head goes
        // through the step.
        let mut seen = vec![false; n];
        let mut work = vec![t];
        let mut around = false;
        while let Some(b) = work.pop() {
            if b == s || std::mem::replace(&mut seen[b], true) {
                continue;
            }
            if latches.contains(&b) {
                around = true;
                break;
            }
            work.extend(successors(fl, b).into_iter().filter(|&x| body[x] && x != h));
        }
        if around {
            continue;
        }
        let lists: Vec<(Reg, u32)> = adds
            .into_iter()
            .filter(|&(l, k)| k != 0 && k != u32::MAX && l != ctr && l != bnd)
            .collect();
        if lists.is_empty() {
            continue;
        }
        let fixed_regs = (0..tir.regs.len() as Reg)
            .filter(|&r| !writes[r as usize] || lists.iter().any(|l| l.0 == r))
            .map(|r| (r, reads[r as usize]))
            .collect();
        out.push(Roomy {
            pre: pre as BlockId,
            ctr,
            bnd,
            le,
            lists,
            body,
            fixed_regs,
            fixed: vec![],
            fast: vec![],
            lens: vec![],
        });
    }
    out
}

/// For each register of the flow, how many instructions and ends of blocks
/// read it.
fn reg_uses(fl: &Flow) -> Vec<u32> {
    let tir = &fl.tir;
    let uses = std::cell::RefCell::new(vec![0u32; tir.regs.len()]);
    for b in &tir.blocks {
        for i in &b.code {
            tir.defs_uses(i, &mut |r| uses.borrow_mut()[r as usize] += 1, &mut |_| {});
        }
        tir.term_uses(&b.end, &mut |r| uses.borrow_mut()[r as usize] += 1);
    }
    uses.into_inner()
}

/// For each register of `fl`, the integer that is all it is ever written
/// ([`const_regs`]), else `None` ([`Gen::const_ints`]).
fn const_ints(fl: &Flow) -> Vec<Option<i64>> {
    const_regs(fl)
        .into_iter()
        .map(|k| match k {
            Some(Konst::Int(n)) => Some(*n),
            _ => None,
        })
        .collect()
}

/// The complement of the interval `lo..=hi` of integers, when it is one
/// interval (the interval reaches one end of the integers).
fn not_interval((lo, hi): (i64, i64)) -> Option<(i64, i64)> {
    match (lo == i64::MIN, hi == i64::MAX) {
        (true, false) => Some((hi + 1, i64::MAX)),
        (false, true) => Some((i64::MIN, lo - 1)),
        _ => None,
    }
}

fn int_cc(op: CmpOp) -> IntCC {
    match op {
        CmpOp::Eq => IntCC::Equal,
        CmpOp::Ne => IntCC::NotEqual,
        CmpOp::Lt => IntCC::SignedLessThan,
        CmpOp::Le => IntCC::SignedLessThanOrEqual,
        CmpOp::Gt => IntCC::SignedGreaterThan,
        CmpOp::Ge => IntCC::SignedGreaterThanOrEqual,
    }
}

fn float_cc(op: CmpOp) -> FloatCC {
    match op {
        CmpOp::Eq => FloatCC::Equal,
        CmpOp::Ne => FloatCC::NotEqual,
        CmpOp::Lt => FloatCC::LessThan,
        CmpOp::Le => FloatCC::LessThanOrEqual,
        CmpOp::Gt => FloatCC::GreaterThan,
        CmpOp::Ge => FloatCC::GreaterThanOrEqual,
    }
}

/// The words of the flow's constants that are not plain bytes (a long
/// text, a `dyn` value, `missing` as a `dyn`): views of the TIR's
/// constants, made again where the code runs (they hold its addresses).
/// Whether constant `c` is in its flow's pool ([`pool_of`]): one whose
/// words hold a pointer.
pub(super) fn pooled(c: &Konst) -> bool {
    match c {
        Konst::Text(t) => t.words().is_none(),
        Konst::Dyn(_) | Konst::Missing => true,
        _ => false,
    }
}

pub(super) fn pool_of(consts: &[Konst]) -> Pool {
    let mut words = vec![];
    let at = pool_into(consts, &mut words);
    Pool { words, at }
}

/// [`pool_of`], the words appended to `words` (for the pools of several
/// flows in one block, spec/typed.md §6.53); where each constant's words
/// start there, and how many.
pub(super) fn pool_into(
    consts: &[Konst],
    words: &mut Vec<std::mem::MaybeUninit<u64>>,
) -> Vec<Option<(usize, usize)>> {
    let mut at = vec![None; consts.len()];
    let missing = Value::Missing;
    for (k, c) in consts.iter().enumerate() {
        let (p, size): (*const u8, usize) = match c {
            Konst::Text(t) if t.words().is_none() => (t as *const Text as *const u8, 24),
            Konst::Dyn(v) => (v as *const Value as *const u8, 32),
            Konst::Missing => (&missing as *const Value as *const u8, 32),
            _ => continue,
        };
        let (from, n) = (words.len(), size.div_ceil(8));
        words.resize(from + n, std::mem::MaybeUninit::new(0));
        // SAFETY: the bytes of a value, a view (the TIR keeps it), into
        // words just made for them.
        unsafe {
            std::ptr::copy_nonoverlapping(p, words[from..].as_mut_ptr() as *mut u8, size);
        }
        at[k] = Some((from, n));
    }
    at
}

/// `a + c` (a [`KFn::Concat`] into `dst`) whose next instruction drops
/// `a`: then `a`'s text is handed to the concatenation, which appends to
/// it in place when nothing else holds its string (`set line to line +
/// ","`, the parts of `a + b + c`), and the drop is left out. `dst`, `a`
/// and `c` are then three registers.
fn concat_taking(
    tir: &crate::runtime::tvm::Tir,
    i: &Inst,
    next: Option<&Inst>,
) -> Option<(Reg, Reg, Reg)> {
    let Inst::Kernel {
        f: KFn::Concat,
        dst,
        args,
    } = *i
    else {
        return None;
    };
    let &[a, c] = &tir.lists[args as usize][..] else {
        return None;
    };
    match next {
        Some(&Inst::Drop { src }) if src == a && a != c && a != dst && c != dst => {
            Some((dst, a, c))
        }
        _ => None,
    }
}
