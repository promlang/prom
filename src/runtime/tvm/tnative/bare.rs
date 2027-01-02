//! The machine code of an `exported` flow (spec/system.md §14.3): a
//! function C (and generated code, through the kernel's table) calls by
//! name, with the C calling convention, its inputs and what it gives
//! machine types (held as integers).
//!
//! A flow's usual code takes the run's context, its `Env`, its depth and a
//! place for what it gives; a kernel function has none of them. So an
//! exported flow is compiled here, apart, from its TIR, and only a flow
//! that needs none of them can be: its values integers and yes/no, its
//! instructions arithmetic, comparisons, branches, the loads, stores and
//! atomics of raw memory, and the runs of other such flows and of
//! `foreign` flows, its end a `finish`. What would fail in a run (an `add`
//! that overflows, a value that does not fit the kind it is stored as, an
//! unsigned 64-bit value above the largest integer) stops the process with
//! a trap: kernel code has no run to fail. Anything else is refused when
//! prom is built (the flow is then not exported, and the Rust function it
//! would replace is used).
//!
//! A run of another flow is put in place (Cranelift's inliner, on the
//! flow's function made here too), or, past [`INLINE_MOST`], a direct call
//! to its code; a run of a `foreign` flow is a direct call to a stub that
//! jumps to the C function, which `build.rs` writes after the code (the
//! linker finds the function: prom's own, `prom_kernel_*`, or the C
//! library's). Each call is a place in the code to fill in ([`Fixup`]),
//! which [`link`] fills once every function has its offset. Integers are
//! compared exactly ([`Bare::compare`]). `PROM_BARE_WHY=1` when prom is
//! built says why a flow cannot be kernel code, `PROM_BARE_DISASM=1`
//! prints the code made.

use super::super::{Flow, Program};
use crate::runtime::raw::{Order, Raw, Signature};
use crate::runtime::tir::{CmpOp, Inst, IntOp, KFn, Konst, Reg, Term};
use crate::typed::Kind;
use cranelift_codegen::Context;
use cranelift_codegen::RelocTarget;
use cranelift_codegen::binemit::Reloc;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::inline::{Inline, InlineCommand};
use cranelift_codegen::ir::Function;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    AbiParam, ExtFuncData, ExternalName, InstBuilder, MemFlagsData, Signature as Sig, TrapCode,
    Type, UserExternalName, UserFuncName, Value as V, types,
};
use cranelift_codegen::isa::TargetIsa;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use std::borrow::Cow;
use std::collections::HashMap;

const I64: Type = types::I64;
const I8: Type = types::I8;

/// The namespaces of the names a call in kernel code gives its callee:
/// another flow (by its number), or the stub of a `foreign` flow's C
/// function (by its place in the names [`link`] gathers).
const FLOW: u32 = 2;
const IMPORT: u32 = 3;
/// A call that is not one: an atomic or a fence in an order Cranelift has
/// no instruction for (it makes every atomic sequentially consistent),
/// compiled as a call so that no load or store moves across it, whose
/// instruction [`machine_code`] writes in its place ([`Ordered`]).
const ORDERED: u32 = 4;

/// What an [`ORDERED`] call is replaced with: the machine's own
/// instruction for an atomic add (on `n` in the first register, the
/// address in the second, the old value to the first, as the call would
/// give it) or a fence in the order written (spec/system.md §14.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ordered {
    /// `ldadd` (relaxed), `ldadda` (acquire), `ldaddl` (release) on
    /// arm64 with the large-system extensions; its word.
    Arm64(u32),
    /// A fence that is no instruction, only a place no load or store
    /// moves across (acquire, release, and both, on x86_64).
    Nothing,
}

impl Ordered {
    /// The number the call is named with.
    fn index(self) -> u32 {
        match self {
            Ordered::Arm64(w) => w,
            Ordered::Nothing => 0,
        }
    }

    fn of_index(n: u32) -> Ordered {
        match n {
            0 => Ordered::Nothing,
            w => Ordered::Arm64(w),
        }
    }

    /// For `isa`: the instruction of an atomic add of 64 bits in order
    /// `o`, when Cranelift's (sequentially consistent: `ldaddal`, or
    /// `lock xadd`, which is every order on x86_64) is not it.
    fn add(isa: &dyn TargetIsa, o: Order) -> Option<Ordered> {
        // `ldadd{,a,l} x0, x0, [x1]`: the A bit is 23, the R bit 22.
        let w = match o {
            Order::Relaxed => 0xf820_0020,
            Order::Acquire => 0xf8a0_0020,
            Order::Release => 0xf860_0020,
            Order::SeqCst | Order::AcqRel => return None,
        };
        (arm64_lse(isa)).then_some(Ordered::Arm64(w))
    }

    /// For `isa`: the instruction of a fence in order `o`, when it is not
    /// Cranelift's full fence (`dmb ish`, `mfence`).
    fn fence(isa: &dyn TargetIsa, o: Order) -> Option<Ordered> {
        match (isa.name(), o) {
            (_, Order::SeqCst | Order::Relaxed) => None,
            // `dmb ishld`; release is the full `dmb ish`, as Rust makes it.
            ("aarch64", Order::Acquire) => Some(Ordered::Arm64(0xd503_39bf)),
            ("x64", _) => Some(Ordered::Nothing),
            _ => None,
        }
    }
}

/// Whether `isa` is arm64 with the atomics of the large-system extensions
/// (`ldadd`): else an atomic is Cranelift's, a loop of exclusive loads
/// and stores, sequentially consistent.
fn arm64_lse(isa: &dyn TargetIsa) -> bool {
    isa.name() == "aarch64"
        && isa
            .isa_flags()
            .iter()
            .any(|f| f.name == "has_lse" && f.as_bool() == Some(true))
}

/// What kernel code calls at a [`Fixup`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Callee {
    /// Another flow's code, compiled here.
    Flow(usize),
    /// The C function of this name, through a stub.
    Import(String),
}

/// A call in kernel code whose target is filled in by [`link`]: at byte
/// `at` of the function's code, a relocation of kind `kind` to `to`, with
/// Cranelift's `addend`.
#[derive(Clone, Debug)]
pub(crate) struct Fixup {
    pub at: u32,
    pub kind: Reloc,
    pub to: Callee,
    pub addend: i64,
}

/// The machine code of a flow compiled here.
pub(crate) struct Code {
    pub bytes: Vec<u8>,
    pub align: u64,
    pub fixups: Vec<Fixup>,
}

/// What kernel code traps with.
fn failed() -> TrapCode {
    TrapCode::user(1).expect("a code of the user's")
}

/// How a value of register `r` of flow `fl` is held in kernel code: an
/// integer, a yes/no, or nothing; an error for anything else.
fn word_of(prog: &Program, fl: &Flow, r: Reg) -> Result<Option<Type>, String> {
    let l = prog.layouts.get(fl.ty(r));
    match l.kind {
        Kind::Integer => Ok(Some(I64)),
        Kind::YesNo => Ok(Some(I8)),
        _ if l.size == 0 => Ok(None),
        ref k => Err(format!(
            "an exported flow holds only integers and yes/no (`{}`: {k:?} in {r})",
            fl.tir.name
        )),
    }
}

/// The signature of flow `k` as kernel code calls it: its inputs and what
/// it gives, integers or yes/no (only integers when it is `exported`, a C
/// function).
fn signature_of(
    isa: &dyn TargetIsa,
    prog: &Program,
    k: usize,
    exported: bool,
) -> Result<(Sig, Option<Type>), String> {
    let fl = &prog.flows[k];
    let tir = &fl.tir;
    let mut sig = Sig::new(isa.default_call_conv());
    for &r in &tir.inputs {
        match word_of(prog, fl, r)? {
            Some(I64) => sig.params.push(AbiParam::new(I64)),
            Some(I8) if !exported => sig.params.push(AbiParam::new(I8)),
            _ => {
                return Err(format!(
                    "exported flow `{}`: an input that is not an integer",
                    tir.name
                ));
            }
        }
    }
    let gives = match prog.layouts.get(tir.gives).kind {
        Kind::Integer => Some(I64),
        Kind::YesNo if !exported => Some(I8),
        _ if prog.layouts.get(tir.gives).size == 0 => None,
        _ => {
            return Err(format!(
                "exported flow `{}` gives what is not an integer",
                tir.name
            ));
        }
    };
    if let Some(ty) = gives {
        sig.returns.push(AbiParam::new(ty));
    }
    Ok((sig, gives))
}

/// The signature of the C function a `foreign` call with arguments
/// `args` (a list of `tir`) calls: its first argument, a constant text.
fn signature_in(tir: &crate::runtime::tir::Tir, args: u32) -> Option<Signature> {
    let want = *tir.lists[args as usize].first()?;
    tir.blocks
        .iter()
        .flat_map(|b| &b.code)
        .find_map(|i| match *i {
            Inst::Const { dst, k } if dst == want => match &tir.consts[k as usize] {
                Konst::Text(t) => Signature::read(t.as_str()),
                _ => None,
            },
            _ => None,
        })
}

/// Whether instruction `i` is a `foreign` call.
fn is_foreign(i: &Inst) -> bool {
    matches!(*i, Inst::Kernel { f: KFn::Raw(code), .. } if matches!(Raw::of_code(code), Some(Raw::Foreign(_))))
}

/// The signature of flow `k` when it is a `foreign` flow: one block, the
/// call `foreign` on its signature (a constant text) and its inputs, and
/// nothing else but constants and copies.
pub(crate) fn foreign_of(prog: &Program, k: usize) -> Option<Signature> {
    let tir = &prog.flows[k].tir;
    let [block] = &tir.blocks[..] else {
        return None;
    };
    let mut found = None;
    for i in &block.code {
        match *i {
            Inst::Kernel { args, .. } if is_foreign(i) && found.is_none() => {
                found = Some(signature_in(tir, args)?);
            }
            Inst::Const { .. } | Inst::Copy { .. } | Inst::Move { .. } | Inst::Deep { .. } => {}
            _ => return None,
        }
    }
    found
}

/// For each register of `tir`, whether it holds the signature of a
/// `foreign` call (a text, which kernel code does not hold: the call is
/// made to its C function).
fn signatures(tir: &crate::runtime::tir::Tir) -> Vec<bool> {
    let mut out = vec![false; tir.regs.len()];
    for i in tir.blocks.iter().flat_map(|b| &b.code) {
        if let Inst::Kernel { args, .. } = *i
            && is_foreign(i)
            && let Some(&r) = tir.lists[args as usize].first()
        {
            out[r as usize] = true;
        }
    }
    out
}

/// The Cranelift function of flow `k` of `prog`, made from its TIR, not
/// compiled yet, when it can be kernel code (a C function when
/// `exported`: integers in and out); an error naming what it does that
/// kernel code cannot. The C functions it calls are named by their places
/// in `imports` (the names added there as they are first met).
fn function_of(
    isa: &dyn TargetIsa,
    prog: &Program,
    k: usize,
    exported: bool,
    imports: &mut Vec<String>,
) -> Result<Function, String> {
    let fl = &prog.flows[k];
    let tir = &fl.tir;
    let (sig, gives) = signature_of(isa, prog, k, exported)?;
    let mut func = Function::with_name_signature(UserFuncName::user(FLOW, k as u32), sig);
    let mut fctx = FunctionBuilderContext::new();
    let mut b = FunctionBuilder::new(&mut func, &mut fctx);
    let mut vars = Vec::with_capacity(tir.regs.len());
    let sigs = signatures(tir);
    for (r, &sig) in sigs.iter().enumerate().take(tir.regs.len()) {
        let ty = match sig {
            true => None,
            false => word_of(prog, fl, r as Reg)?,
        };
        vars.push(ty.map(|ty| (b.declare_var(ty), ty)));
    }
    let entry = b.create_block();
    b.append_block_params_for_function_params(entry);
    b.switch_to_block(entry);
    let params = b.block_params(entry).to_vec();
    for &(v, ty) in vars.iter().flatten() {
        let z = b.ins().iconst(ty, 0);
        b.def_var(v, z);
    }
    for (&r, &p) in tir.inputs.iter().zip(&params) {
        let (v, _) = vars[r as usize].expect("an integer or a yes/no");
        b.def_var(v, p);
    }
    let blocks: Vec<_> = tir.blocks.iter().map(|_| b.create_block()).collect();
    b.ins().jump(blocks[0], &[]);
    let ints = constants(fl);
    let mut g = Bare {
        b,
        isa,
        prog,
        fl,
        vars,
        ints,
        imports,
    };
    for (bi, block) in tir.blocks.iter().enumerate() {
        g.b.switch_to_block(blocks[bi]);
        for i in &block.code {
            g.inst(i)?;
        }
        match block.end {
            Term::Jmp(to) => {
                g.b.ins().jump(blocks[to as usize], &[]);
            }
            Term::Br { cond, t, f } => {
                let c = g.get(cond)?;
                g.b.ins()
                    .brif(c, blocks[t as usize], &[], blocks[f as usize], &[]);
            }
            Term::Ret { src } => match gives {
                Some(_) => {
                    let v = g.get(src)?;
                    g.b.ins().return_(&[v]);
                }
                None => {
                    g.b.ins().return_(&[]);
                }
            },
            Term::Fail { .. } | Term::NoMatch { .. } | Term::Stop { .. } => {
                g.b.ins().trap(failed());
            }
            ref other => {
                return Err(format!("exported flow `{}`: {other:?}", tir.name));
            }
        }
    }
    g.b.seal_all_blocks();
    g.b.finalize(isa.frontend_config());
    Ok(func)
}

/// The flows function `f` calls (by their numbers).
fn callees_of(f: &Function) -> Vec<usize> {
    f.params
        .user_named_funcs()
        .values()
        .filter(|n| n.namespace == FLOW)
        .map(|n| n.index as usize)
        .collect()
}

/// Puts every call of kernel code to a flow of `bodies` in place (up to
/// [`INLINE_MOST`] of them, which a flow that runs itself would pass).
struct Inliner<'a> {
    bodies: &'a HashMap<usize, Function>,
    left: usize,
}

/// The most calls put in place in one function.
const INLINE_MOST: usize = 256;

impl Inline for Inliner<'_> {
    fn inline(
        &mut self,
        caller: &Function,
        _: cranelift_codegen::ir::Inst,
        _: cranelift_codegen::ir::Opcode,
        callee: cranelift_codegen::ir::FuncRef,
        _: &[V],
    ) -> InlineCommand<'_> {
        let ExternalName::User(n) = caller.dfg.ext_funcs[callee].name else {
            return InlineCommand::KeepCall;
        };
        let name = &caller.params.user_named_funcs()[n];
        if name.namespace != FLOW || self.left == 0 {
            return InlineCommand::KeepCall;
        }
        match self.bodies.get(&(name.index as usize)) {
            Some(body) => {
                self.left -= 1;
                InlineCommand::Inline {
                    callee: Cow::Borrowed(body),
                    visit_callee: true,
                }
            }
            None => InlineCommand::KeepCall,
        }
    }
}

/// The machine code of `func` for `isa`, the calls to the flows of
/// `bodies` put in place first, with the alignment it needs and the calls
/// [`link`] fills in (`imports` names the C functions).
fn machine_code(
    isa: &dyn TargetIsa,
    func: Function,
    bodies: &HashMap<usize, Function>,
    imports: &[String],
) -> Result<Code, String> {
    let name = func.name.to_string();
    let mut cx = Context::for_function(func);
    cx.inline(Inliner {
        bodies,
        left: INLINE_MOST,
    })
    .map_err(|e| format!("cranelift: {e:?}"))?;
    let names = cx.func.params.user_named_funcs().clone();
    let disasm = std::env::var_os("PROM_BARE_DISASM").is_some();
    cx.set_disasm(disasm);
    let code = cx
        .compile(isa, &mut ControlPlane::default())
        .map_err(|e| format!("cranelift: {:?}", e.inner))?;
    if disasm {
        eprintln!("bare: {name}\n{}", code.vcode.as_deref().unwrap_or(""));
    }
    let mut fixups = vec![];
    let mut bytes = code.code_buffer().to_vec();
    for r in code.buffer.relocs() {
        let n = match &r.target {
            RelocTarget::ExternalName(ExternalName::User(n)) => names[*n].clone(),
            other => return Err(format!("{name}: a relocation to {other:?}")),
        };
        if n.namespace == ORDERED {
            // The call's instruction replaced with the atomic's or the
            // fence's: `bl` is a word, `call rel32` five bytes (from the
            // byte before its offset).
            let at = r.offset as usize;
            match (r.kind, Ordered::of_index(n.index)) {
                (Reloc::Arm64Call, Ordered::Arm64(w)) => {
                    bytes[at..at + 4].copy_from_slice(&w.to_le_bytes());
                }
                (Reloc::X86CallPCRel4, Ordered::Nothing) if at >= 1 && bytes[at - 1] == 0xe8 => {
                    bytes[at - 1..at + 4].copy_from_slice(&[0x0f, 0x1f, 0x44, 0x00, 0x00]);
                }
                (kind, how) => {
                    return Err(format!("{name}: {how:?} at a relocation of kind {kind:?}"));
                }
            }
            continue;
        }
        let to = match n.namespace {
            FLOW => Callee::Flow(n.index as usize),
            _ => Callee::Import(imports[n.index as usize].clone()),
        };
        match r.kind {
            Reloc::Arm64Call | Reloc::X86CallPCRel4 => {}
            other => return Err(format!("{name}: a relocation of kind {other:?}")),
        }
        fixups.push(Fixup {
            at: r.offset,
            kind: r.kind,
            to,
            addend: r.addend,
        });
    }
    let align = u64::from(code.buffer.min_alignment).max(16);
    Ok(Code {
        bytes,
        align,
        fixups,
    })
}

/// Names, each with an offset in the linked code.
pub(crate) type Symbols = Vec<(String, u64)>;

/// The kernel code of the exported flows `exports` (their symbols and
/// numbers) and of the flows they run, at any depth (put in place, or
/// called), appended to `code` (raising `align` to what they need), their
/// calls filled in: the offset of each exported flow that could be
/// compiled (one that cannot, or runs one that cannot, is left out, and
/// what it replaces stays Rust), and the C functions they call, each with
/// the offset of its stub. The stubs are after `code`, 8 bytes each, in
/// that order, `code` made a multiple of 8 long: `build.rs` writes them
/// (`stubs` says whether it can for the target; without, a flow that runs
/// a `foreign` flow is left out).
pub(crate) fn link(
    isa: &dyn TargetIsa,
    prog: &Program,
    exports: &[(String, usize)],
    stubs: bool,
    code: &mut Vec<u8>,
    align: &mut u64,
) -> (Symbols, Symbols) {
    let why = std::env::var_os("PROM_BARE_WHY").is_some();
    let exported: HashMap<usize, &str> = exports.iter().map(|(s, k)| (*k, s.as_str())).collect();
    let mut imports: Vec<String> = vec![];
    // Each flow's function, with the flows it runs, at any depth; `None`
    // for one that cannot be kernel code.
    let mut funcs: HashMap<usize, Option<Function>> = HashMap::new();
    let mut todo: Vec<usize> = exports.iter().map(|&(_, k)| k).collect();
    while let Some(k) = todo.pop() {
        if funcs.contains_key(&k) {
            continue;
        }
        let made = function_of(isa, prog, k, exported.contains_key(&k), &mut imports);
        match made {
            Ok(f) => {
                todo.extend(callees_of(&f));
                funcs.insert(k, Some(f));
            }
            Err(e) => {
                if why {
                    eprintln!("bare: {e}");
                }
                funcs.insert(k, None);
            }
        }
    }
    // Whether flow `k` and every flow it runs, at any depth, can be.
    let fine = |k: usize| {
        let mut seen = vec![k];
        let mut at = 0;
        while at < seen.len() {
            let Some(Some(f)) = funcs.get(&seen[at]) else {
                return false;
            };
            if !stubs
                && f.params
                    .user_named_funcs()
                    .values()
                    .any(|n| n.namespace == IMPORT)
            {
                return false;
            }
            for g in callees_of(f) {
                if !seen.contains(&g) {
                    seen.push(g);
                }
            }
            at += 1;
        }
        true
    };
    let bodies: HashMap<usize, Function> = funcs
        .iter()
        .filter_map(|(&k, f)| Some((k, f.clone()?)))
        .collect();
    // The code of each exported flow that can be, and of each flow a call
    // is left to (not put in place), in the order they are first needed.
    let mut made: Vec<(usize, Code)> = vec![];
    let mut want: Vec<usize> = exports
        .iter()
        .map(|&(_, k)| k)
        .filter(|&k| fine(k))
        .collect();
    let mut next = 0;
    while next < want.len() {
        let k = want[next];
        next += 1;
        match machine_code(isa, bodies[&k].clone(), &bodies, &imports) {
            Ok(c) => {
                for f in &c.fixups {
                    if let Callee::Flow(g) = f.to
                        && !want.contains(&g)
                    {
                        want.push(g);
                    }
                }
                made.push((k, c));
            }
            Err(e) => {
                if why {
                    eprintln!("bare: {e}");
                }
            }
        }
    }
    // A flow whose code, or the code of a flow it calls, could not be made
    // is left out.
    loop {
        let have: Vec<usize> = made.iter().map(|(k, _)| *k).collect();
        let before = made.len();
        made.retain(|(_, c)| {
            c.fixups
                .iter()
                .all(|f| !matches!(f.to, Callee::Flow(g) if !have.contains(&g)))
        });
        if made.len() == before {
            break;
        }
    }
    let mut at: HashMap<usize, usize> = HashMap::new();
    for (k, c) in &made {
        let o = code.len().next_multiple_of(c.align as usize);
        code.resize(o, 0);
        code.extend_from_slice(&c.bytes);
        *align = (*align).max(c.align);
        at.insert(*k, o);
    }
    let base = code.len().next_multiple_of(8);
    code.resize(base, 0);
    let mut used: Vec<String> = vec![];
    for (k, c) in &made {
        for f in &c.fixups {
            let target = match &f.to {
                Callee::Flow(g) => at[g],
                Callee::Import(name) => {
                    let n = match used.iter().position(|i| i == name) {
                        Some(n) => n,
                        None => {
                            used.push(name.clone());
                            used.len() - 1
                        }
                    };
                    base + 8 * n
                }
            };
            let place = at[k] + f.at as usize;
            let what = target as i64 + f.addend;
            match f.kind {
                Reloc::Arm64Call => {
                    let diff = (what - place as i64) >> 2;
                    assert!(diff >> 25 == 0 || diff >> 25 == -1, "a call too far");
                    let imm = (diff as u32) & 0x03ff_ffff;
                    let w = u32::from_le_bytes(code[place..place + 4].try_into().expect("4"));
                    code[place..place + 4].copy_from_slice(&(w | imm).to_le_bytes());
                }
                _ => {
                    let rel = i32::try_from(what - place as i64).expect("a call too far");
                    code[place..place + 4].copy_from_slice(&rel.to_le_bytes());
                }
            }
        }
    }
    let out = exports
        .iter()
        .filter_map(|(s, k)| Some((s.clone(), *at.get(k)? as u64)))
        .collect();
    let stubs = used
        .into_iter()
        .enumerate()
        .map(|(n, s)| (s, (base + 8 * n) as u64))
        .collect();
    (out, stubs)
}

struct Bare<'g, 'b> {
    b: FunctionBuilder<'b>,
    isa: &'g dyn TargetIsa,
    prog: &'g Program,
    fl: &'g Flow,
    vars: Vec<Option<(Variable, Type)>>,
    /// The registers that only ever hold a constant integer: that integer.
    ints: Vec<Option<i64>>,
    /// The C functions kernel code calls, by their names: a call names
    /// one by its place here.
    imports: &'g mut Vec<String>,
}

/// For each register whose one write is a constant integer, that
/// integer (a division by it needs no check).
fn constants(fl: &Flow) -> Vec<Option<i64>> {
    let tir = &fl.tir;
    let mut writes = vec![0u32; tir.regs.len()];
    let mut ints = vec![None; tir.regs.len()];
    for block in &tir.blocks {
        for i in &block.code {
            let dst = match *i {
                Inst::Const { dst, k } => {
                    if let Konst::Int(n) = tir.consts[k as usize] {
                        ints[dst as usize] = Some(n);
                    }
                    dst
                }
                Inst::Copy { dst, .. }
                | Inst::Move { dst, .. }
                | Inst::Int { dst, .. }
                | Inst::Neg { dst, .. }
                | Inst::ICmp { dst, .. }
                | Inst::Eq { dst, .. }
                | Inst::Not { dst, .. }
                | Inst::Call { dst, .. }
                | Inst::Kernel { dst, .. } => dst,
                _ => continue,
            };
            writes[dst as usize] += 1;
        }
    }
    for &r in &tir.inputs {
        writes[r as usize] += 1;
    }
    ints.iter()
        .zip(&writes)
        .map(|(&n, &w)| n.filter(|_| w == 1))
        .collect()
}

impl Bare<'_, '_> {
    fn get(&mut self, r: Reg) -> Result<V, String> {
        match self.vars[r as usize] {
            Some((v, _)) => Ok(self.b.use_var(v)),
            None => Err(format!(
                "exported flow `{}`: a value of nothing read",
                self.fl.tir.name
            )),
        }
    }

    fn set(&mut self, r: Reg, x: V) {
        if let Some((v, _)) = self.vars[r as usize] {
            self.b.def_var(v, x);
        }
    }

    fn trap_if(&mut self, c: V) {
        self.b.ins().trapnz(c, failed());
    }

    fn inst(&mut self, i: &Inst) -> Result<(), String> {
        let name = &self.fl.tir.name;
        match *i {
            Inst::Const { dst, k } => {
                match (&self.fl.tir.consts[k as usize], self.vars[dst as usize]) {
                    (Konst::Int(n), Some((_, I64))) => {
                        let x = self.b.ins().iconst(I64, *n);
                        self.set(dst, x);
                    }
                    (Konst::Bool(v), Some((_, I8))) => {
                        let x = self.b.ins().iconst(I8, i64::from(*v));
                        self.set(dst, x);
                    }
                    (_, None) => {}
                    (c, _) => return Err(format!("exported flow `{name}`: the constant {c:?}")),
                }
            }
            Inst::Copy { dst, src } | Inst::Move { dst, src } => {
                if self.vars[dst as usize].is_some() {
                    let x = self.get(src)?;
                    self.set(dst, x);
                }
            }
            Inst::Int { op, dst, a, b } => {
                let (x, y) = (self.get(a)?, self.get(b)?);
                let ins = self.b.ins();
                let v = match op {
                    IntOp::Add | IntOp::Sub | IntOp::Mul => {
                        let (v, over) = match op {
                            IntOp::Add => ins.sadd_overflow(x, y),
                            IntOp::Sub => ins.ssub_overflow(x, y),
                            _ => ins.smul_overflow(x, y),
                        };
                        self.trap_if(over);
                        v
                    }
                    IntOp::Step | IntOp::WrapAdd => ins.iadd(x, y),
                    IntOp::WrapSub => ins.isub(x, y),
                    IntOp::WrapMul => ins.imul(x, y),
                    IntOp::And => ins.band(x, y),
                    IntOp::Or => ins.bor(x, y),
                    IntOp::Xor => ins.bxor(x, y),
                    IntOp::Shl | IntOp::Shr | IntOp::Rotl | IntOp::Rotr => {
                        let far = ins.icmp_imm_u(IntCC::UnsignedGreaterThan, y, 63);
                        self.trap_if(far);
                        let ins = self.b.ins();
                        match op {
                            IntOp::Shl => ins.ishl(x, y),
                            IntOp::Shr => ins.ushr(x, y),
                            IntOp::Rotl => ins.rotl(x, y),
                            _ => ins.rotr(x, y),
                        }
                    }
                    IntOp::Div | IntOp::Rem => {
                        let v = self.div_rem(op == IntOp::Div, x, y, self.ints[b as usize]);
                        self.set(dst, v);
                        return Ok(());
                    }
                };
                self.set(dst, v);
            }
            Inst::Neg { dst, a } if matches!(self.vars[a as usize], Some((_, I64))) => {
                // The least integer has no opposite: too large.
                let x = self.get(a)?;
                let z = self.b.ins().iconst(I64, 0);
                let (v, over) = self.b.ins().ssub_overflow(z, x);
                self.trap_if(over);
                self.set(dst, v);
            }
            Inst::Call { dst, call } => self.call(dst, call)?,
            Inst::ICmp { op, dst, a, b, .. } => {
                let (x, y) = (self.get(a)?, self.get(b)?);
                let c = self.compare(op, x, y);
                self.set(dst, c);
            }
            Inst::Eq { dst, a, b, ne } => {
                let (x, y) = (self.get(a)?, self.get(b)?);
                let op = if ne { CmpOp::Ne } else { CmpOp::Eq };
                let c = self.compare(op, x, y);
                self.set(dst, c);
            }
            Inst::Not { dst, a } => {
                let x = self.get(a)?;
                let v = self.b.ins().bxor_imm_u(x, 1);
                self.set(dst, v);
            }
            // The depth of runs: kernel code runs no flow.
            Inst::Deep { .. } => {}
            Inst::Kernel {
                f: KFn::Raw(code),
                dst,
                args,
            } => {
                let a = &self.fl.tir.lists[args as usize];
                match Raw::of_code(code) {
                    Some(Raw::Load(k)) if !k.float => {
                        let at = self.get(a[0])?;
                        let m = MemFlagsData::new();
                        let ins = self.b.ins();
                        let v = match (k.width, k.signed) {
                            (1, true) => ins.sload8(I64, m, at, 0),
                            (1, false) => ins.uload8(I64, m, at, 0),
                            (2, true) => ins.sload16(I64, m, at, 0),
                            (2, false) => ins.uload16(I64, m, at, 0),
                            (4, true) => ins.sload32(m, at, 0),
                            (4, false) => ins.uload32(m, at, 0),
                            _ => ins.load(I64, m, at, 0),
                        };
                        if k.width == 8 && !k.signed {
                            let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, v, 0);
                            self.trap_if(neg);
                        }
                        self.set(dst, v);
                    }
                    Some(Raw::Store(k)) if !k.float => {
                        let (at, x) = (self.get(a[0])?, self.get(a[1])?);
                        // A value that does not fit the kind is refused.
                        self.fits(x, k);
                        let m = MemFlagsData::new();
                        let ins = self.b.ins();
                        match k.width {
                            1 => ins.istore8(m, x, at, 0),
                            2 => ins.istore16(m, x, at, 0),
                            4 => ins.istore32(m, x, at, 0),
                            _ => ins.store(m, x, at, 0),
                        };
                    }
                    Some(Raw::AtomicAdd(k, o)) if !k.float && k.width == 8 => {
                        let (n, at) = (self.get(a[0])?, self.get(a[1])?);
                        self.aligned(at, 8);
                        if let Some(how) = Ordered::add(self.isa, o) {
                            let mut sig = Sig::new(self.isa.default_call_conv());
                            sig.params = vec![AbiParam::new(I64), AbiParam::new(I64)];
                            sig.returns.push(AbiParam::new(I64));
                            let callee = UserExternalName::new(ORDERED, how.index());
                            return self.call_to(dst, sig, Some(I64), callee, vec![n, at]);
                        }
                        let m = MemFlagsData::new();
                        let v = self.b.ins().atomic_rmw(
                            I64,
                            m,
                            cranelift_codegen::ir::AtomicRmwOp::Add,
                            at,
                            n,
                        );
                        self.set(dst, v);
                    }
                    // A swap and an exchange are Cranelift's, sequentially
                    // consistent whatever order is written (which is never
                    // weaker): they are not on any fast path of the kernel.
                    Some(Raw::AtomicSwap(k, _)) if !k.float && k.width == 8 => {
                        let (x, at) = (self.get(a[0])?, self.get(a[1])?);
                        self.aligned(at, 8);
                        let m = MemFlagsData::new();
                        let v = self.b.ins().atomic_rmw(
                            I64,
                            m,
                            cranelift_codegen::ir::AtomicRmwOp::Xchg,
                            at,
                            x,
                        );
                        self.set(dst, v);
                    }
                    Some(Raw::AtomicExchange(k, _)) if !k.float && k.width == 8 => {
                        let (at, x, y) = (self.get(a[0])?, self.get(a[1])?, self.get(a[2])?);
                        self.aligned(at, 8);
                        let m = MemFlagsData::new();
                        let old = self.b.ins().atomic_cas(m, at, x, y);
                        let same = self.b.ins().icmp(IntCC::Equal, old, x);
                        self.set(dst, same);
                    }
                    Some(Raw::Fence(o)) => match Ordered::fence(self.isa, o) {
                        Some(how) => {
                            let sig = Sig::new(self.isa.default_call_conv());
                            let callee = UserExternalName::new(ORDERED, how.index());
                            return self.call_to(dst, sig, None, callee, vec![]);
                        }
                        None => {
                            self.b.ins().fence();
                        }
                    },
                    Some(Raw::Foreign(_)) => {
                        let f = signature_in(&self.fl.tir, args)
                            .ok_or_else(|| format!("exported flow `{name}`: a foreign call"))?;
                        let mut vals = Vec::with_capacity(a.len());
                        for &r in &a[1..] {
                            vals.push(self.get(r)?);
                        }
                        self.call_import(dst, &f, vals)?;
                    }
                    Some(Raw::Keep) => {}
                    other => {
                        return Err(format!(
                            "exported flow `{name}`: the raw operation {other:?}"
                        ));
                    }
                }
            }
            ref other => {
                return Err(format!(
                    "exported flow `{name}`: {}",
                    crate::runtime::tir::kind_of(other)
                ));
            }
        }
        Ok(())
    }

    /// Traps unless integer `x` fits kind `k` (as a store or a C function
    /// of that kind wants it).
    fn fits(&mut self, x: V, k: crate::runtime::bytes::IntKind) {
        let w = i64::from(k.width) * 8;
        let bad = match (w, k.signed) {
            (64, true) => None,
            (64, false) => Some(self.b.ins().icmp_imm_s(IntCC::SignedLessThan, x, 0)),
            (_, true) => {
                let up = self.b.ins().ishl_imm_u(x, 64 - w);
                let back = self.b.ins().sshr_imm_u(up, 64 - w);
                Some(self.b.ins().icmp(IntCC::NotEqual, back, x))
            }
            (_, false) => Some(self.b.ins().icmp_imm_u(
                IntCC::UnsignedGreaterThan,
                x,
                (1i64 << w) - 1,
            )),
        };
        if let Some(bad) = bad {
            self.trap_if(bad);
        }
    }

    /// Traps unless `at` is a multiple of `n`, as an atomic wants.
    fn aligned(&mut self, at: V, n: i64) {
        let low = self.b.ins().band_imm_s(at, n - 1);
        self.trap_if(low);
    }

    /// `x div y` (`div`) or `x rem y`, rounded down, as generated code
    /// makes them (`codegen`): by a constant above zero (`c`) without a
    /// check, else trapping where a run fails (by zero, or the least
    /// integer by -1).
    fn div_rem(&mut self, div: bool, x: V, y: V, c: Option<i64>) -> V {
        if let Some(c) = c.filter(|&c| c > 0) {
            if c.count_ones() == 1 {
                let ins = self.b.ins();
                return match div {
                    true => ins.sshr_imm_u(x, i64::from(c.trailing_zeros())),
                    false => ins.band_imm_s(x, c - 1),
                };
            }
            let q = self.b.ins().sdiv(x, y);
            let qc = self.b.ins().imul_imm_s(q, c);
            let r = self.b.ins().isub(x, qc);
            let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
            return match div {
                true => {
                    let q1 = self.b.ins().iadd_imm_s(q, -1);
                    self.b.ins().select(neg, q1, q)
                }
                false => {
                    let rc = self.b.ins().iadd_imm_s(r, c);
                    self.b.ins().select(neg, rc, r)
                }
            };
        }
        let zero = self.b.ins().icmp_imm_s(IntCC::Equal, y, 0);
        self.trap_if(zero);
        let least = self.b.ins().icmp_imm_s(IntCC::Equal, x, i64::MIN);
        let minus = self.b.ins().icmp_imm_s(IntCC::Equal, y, -1);
        let over = self.b.ins().band(least, minus);
        self.trap_if(over);
        let q = self.b.ins().sdiv(x, y);
        let r = self.b.ins().srem(x, y);
        let rnz = self.b.ins().icmp_imm_s(IntCC::NotEqual, r, 0);
        let signs = self.b.ins().bxor(r, y);
        let differ = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, signs, 0);
        let fix = self.b.ins().band(rnz, differ);
        let fix = self.b.ins().uextend(I64, fix);
        match div {
            true => self.b.ins().isub(q, fix),
            false => {
                let add = self.b.ins().imul(fix, y);
                self.b.ins().iadd(r, add)
            }
        }
    }

    /// `dst = ` the run of call `call`: a direct call to the callee's code,
    /// or, for a `foreign` flow, to the stub of its C function (inputs and
    /// what it gives of 64 bits, or an address; anything else is refused).
    fn call(&mut self, dst: Reg, call: u32) -> Result<(), String> {
        let c = &self.fl.tir.calls[call as usize];
        let g = self.fl.callees[call as usize] as usize;
        let mut args = Vec::with_capacity(c.args.len());
        for &r in c.args.iter() {
            args.push(self.get(r)?);
        }
        if let Some(f) = foreign_of(self.prog, g) {
            return self.call_import(dst, &f, args);
        }
        let (sig, gives) = signature_of(self.isa, self.prog, g, false)?;
        let callee = UserExternalName::new(FLOW, g as u32);
        self.call_to(dst, sig, gives, callee, args)
    }

    /// `dst = ` the C function `f` (a `foreign` flow's) of `args`, through
    /// its stub: inputs and what it gives integers of 8 to 64 bits, or
    /// addresses, from the C library or prom; anything else is refused. An
    /// input that does not fit its kind stops the process, as a store of it
    /// would; a narrower one is passed as C passes it (extended to what the
    /// calling convention wants), and what a C function gives of fewer than
    /// 64 bits is extended by its sign or with zeros.
    fn call_import(&mut self, dst: Reg, f: &Signature, mut args: Vec<V>) -> Result<(), String> {
        let name = &self.fl.tir.name;
        if !f.library.is_empty() || f.inputs.iter().chain(&f.gives).any(|k| k.float) {
            return Err(format!(
                "exported flow `{name}`: a foreign call of other than integers"
            ));
        }
        let narrow = |k: &crate::runtime::bytes::IntKind| {
            let ty = match k.width {
                1 => I8,
                2 => types::I16,
                4 => types::I32,
                _ => return AbiParam::new(I64),
            };
            match k.signed {
                true => AbiParam::new(ty).sext(),
                false => AbiParam::new(ty).uext(),
            }
        };
        if args.len() != f.inputs.len() {
            return Err(format!("exported flow `{name}`: a call of another shape"));
        }
        let mut sig = Sig::new(self.isa.default_call_conv());
        for (x, k) in args.iter_mut().zip(&f.inputs) {
            self.fits(*x, *k);
            let p = narrow(k);
            if p.value_type != I64 {
                *x = self.b.ins().ireduce(p.value_type, *x);
            }
            sig.params.push(p);
        }
        if let Some(k) = &f.gives {
            sig.returns.push(narrow(k));
        }
        let n = match self.imports.iter().position(|i| *i == f.name) {
            Some(n) => n,
            None => {
                self.imports.push(f.name.clone());
                self.imports.len() - 1
            }
        };
        let sigref = self.b.import_signature(sig);
        let user = self
            .b
            .func
            .declare_imported_user_function(UserExternalName::new(IMPORT, n as u32));
        let callee = self.b.import_function(ExtFuncData {
            name: ExternalName::user(user),
            signature: sigref,
            colocated: true,
            patchable: false,
        });
        let inst = self.b.ins().call(callee, &args);
        if let Some(k) = &f.gives {
            let v = self.b.inst_results(inst)[0];
            let v = match (self.b.func.dfg.value_type(v) == I64, k.signed) {
                (true, _) => v,
                (false, true) => self.b.ins().sextend(I64, v),
                (false, false) => self.b.ins().uextend(I64, v),
            };
            self.set(dst, v);
        }
        Ok(())
    }

    /// `dst = ` a direct call to `callee`, of signature `sig`, on `args`.
    fn call_to(
        &mut self,
        dst: Reg,
        sig: Sig,
        gives: Option<Type>,
        callee: UserExternalName,
        args: Vec<V>,
    ) -> Result<(), String> {
        let name = &self.fl.tir.name;
        if sig.params.len() != args.len() {
            return Err(format!("exported flow `{name}`: a call of another shape"));
        }
        let sigref = self.b.import_signature(sig);
        let user = self.b.func.declare_imported_user_function(callee);
        let f = self.b.import_function(ExtFuncData {
            name: ExternalName::user(user),
            signature: sigref,
            colocated: true,
            patchable: false,
        });
        let inst = self.b.ins().call(f, &args);
        if gives.is_some() {
            let v = self.b.inst_results(inst)[0];
            self.set(dst, v);
        }
        Ok(())
    }

    /// `x op y`, exactly: as machine code compares integers, where a run
    /// compares them as numbers (spec/core.md). The two differ only on
    /// integers past 2^53 that a number cannot tell apart, which kernel
    /// code, whose integers are sizes, offsets, bytes and addresses, does
    /// not compare (system.md *As built (S11)*).
    fn compare(&mut self, op: CmpOp, x: V, y: V) -> V {
        let cc = match op {
            CmpOp::Eq => IntCC::Equal,
            CmpOp::Ne => IntCC::NotEqual,
            CmpOp::Lt => IntCC::SignedLessThan,
            CmpOp::Le => IntCC::SignedLessThanOrEqual,
            CmpOp::Gt => IntCC::SignedGreaterThan,
            CmpOp::Ge => IntCC::SignedGreaterThanOrEqual,
        };
        self.b.ins().icmp(cc, x, y)
    }
}
