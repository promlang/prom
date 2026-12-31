//! The machine code of an `exported` flow (spec/system.md §14.3): a
//! function C (and generated code, through the kernel's table) calls by
//! name, with the C calling convention, its inputs and what it gives
//! machine types (held as integers).
//!
//! A flow's usual code takes the run's context, its `Env`, its depth and a
//! place for what it gives; a kernel function has none of them. So an
//! exported flow is compiled here, apart, from its TIR, and only a flow
//! that needs none of them can be: its values integers and yes/no, its
//! instructions arithmetic, comparisons, branches and the loads and stores
//! of raw memory, its end a `finish`. What would fail in a run (an `add`
//! that overflows, a value that does not fit the kind it is stored as, an
//! unsigned 64-bit value above the largest integer) stops the process with
//! a trap: kernel code has no run to fail. Anything else is refused when
//! prom is built (the flow is then not exported, and the Rust function it
//! would replace is used).

use super::super::{Flow, Program};
use crate::runtime::raw::Raw;
use crate::runtime::tir::{CmpOp, Inst, IntOp, KFn, Konst, Reg, Term};
use crate::typed::Kind;
use cranelift_codegen::Context;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, InstBuilder, MemFlagsData, Signature, TrapCode, Type, UserFuncName, Value as V, types,
};
use cranelift_codegen::isa::TargetIsa;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};

const I64: Type = types::I64;
const I8: Type = types::I8;

/// What a failure in kernel code traps with.
fn failed() -> TrapCode {
    TrapCode::user(1).expect("a code of the user's")
}

/// The machine code of exported flow `k` of `prog`, for `isa`, and the
/// alignment it needs; an error naming what it does that kernel code
/// cannot.
pub(crate) fn compile(
    isa: &dyn TargetIsa,
    prog: &Program,
    k: usize,
) -> Result<(Vec<u8>, u64), String> {
    let fl = &prog.flows[k];
    let tir = &fl.tir;
    let word = |r: Reg| -> Result<Option<Type>, String> {
        let l = prog.layouts.get(fl.ty(r));
        match l.kind {
            Kind::Integer => Ok(Some(I64)),
            Kind::YesNo => Ok(Some(I8)),
            _ if l.size == 0 => Ok(None),
            _ => Err(format!(
                "an exported flow holds only integers and yes/no (`{}`)",
                tir.name
            )),
        }
    };
    let mut sig = Signature::new(isa.default_call_conv());
    for &r in &tir.inputs {
        if word(r)? != Some(I64) {
            return Err(format!(
                "exported flow `{}`: an input that is not an integer",
                tir.name
            ));
        }
        sig.params.push(AbiParam::new(I64));
    }
    let gives = match prog.layouts.get(tir.gives).kind {
        Kind::Integer => true,
        _ if prog.layouts.get(tir.gives).size == 0 => false,
        _ => {
            return Err(format!(
                "exported flow `{}` gives what is not an integer",
                tir.name
            ));
        }
    };
    if gives {
        sig.returns.push(AbiParam::new(I64));
    }
    let mut cx = Context::new();
    let mut fctx = FunctionBuilderContext::new();
    cx.func.signature = sig;
    cx.func.name = UserFuncName::user(2, k as u32);
    {
        let mut b = FunctionBuilder::new(&mut cx.func, &mut fctx);
        let mut vars = Vec::with_capacity(tir.regs.len());
        for r in 0..tir.regs.len() {
            vars.push(word(r as Reg)?.map(|ty| (b.declare_var(ty), ty)));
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
            let (v, _) = vars[r as usize].expect("an integer");
            b.def_var(v, p);
        }
        let blocks: Vec<_> = tir.blocks.iter().map(|_| b.create_block()).collect();
        b.ins().jump(blocks[0], &[]);
        let small = small_constants(fl);
        let mut g = Bare { b, fl, vars, small };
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
                    true => {
                        let v = g.get(src)?;
                        g.b.ins().return_(&[v]);
                    }
                    false => {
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
    }
    let code = cx
        .compile(isa, &mut ControlPlane::default())
        .map_err(|e| format!("cranelift: {:?}", e.inner))?;
    if !code.buffer.relocs().is_empty() {
        return Err(format!("exported flow `{}`: a relocation", tir.name));
    }
    let align = u64::from(code.buffer.min_alignment).max(16);
    Ok((code.code_buffer().to_vec(), align))
}

struct Bare<'g, 'b> {
    b: FunctionBuilder<'b>,
    fl: &'g Flow,
    vars: Vec<Option<(Variable, Type)>>,
    /// The registers that only ever hold a constant integer of at most
    /// 2^53 either way ([`small_constants`]).
    small: Vec<bool>,
}

/// For each register, whether its one write is a constant integer of at
/// most 2^53 either way: an integer compared with it as a number (as the
/// language compares integers, spec/core.md) compares as an integer, since
/// such a constant is a number exactly and the conversion of the other is
/// monotonic and exact up to 2^53, so the comparison is made exact.
fn small_constants(fl: &Flow) -> Vec<bool> {
    let tir = &fl.tir;
    let mut writes = vec![0u32; tir.regs.len()];
    let mut small = vec![false; tir.regs.len()];
    for block in &tir.blocks {
        for i in &block.code {
            let dst = match *i {
                Inst::Const { dst, k } => {
                    small[dst as usize] = matches!(
                        tir.consts[k as usize],
                        Konst::Int(n) if n.unsigned_abs() <= 1 << 53
                    );
                    dst
                }
                Inst::Copy { dst, .. }
                | Inst::Move { dst, .. }
                | Inst::Int { dst, .. }
                | Inst::ICmp { dst, .. }
                | Inst::Eq { dst, .. }
                | Inst::Not { dst, .. }
                | Inst::Kernel { dst, .. } => dst,
                _ => continue,
            };
            writes[dst as usize] += 1;
        }
    }
    for &r in &tir.inputs {
        writes[r as usize] += 1;
    }
    small
        .iter()
        .zip(&writes)
        .map(|(&s, &w)| s && w == 1)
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
                        return Err(format!("exported flow `{name}`: `div` and `rem`"));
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
                let (x, y) = (self.get(a)?, self.get(b)?);
                let exact = exact || self.small[a as usize] || self.small[b as usize];
                let c = self.compare(op, exact, x, y);
                self.set(dst, c);
            }
            Inst::Eq { dst, a, b, ne } => {
                let (x, y) = (self.get(a)?, self.get(b)?);
                let op = if ne { CmpOp::Ne } else { CmpOp::Eq };
                let exact = matches!(self.vars[a as usize], Some((_, I8)))
                    || self.small[a as usize]
                    || self.small[b as usize];
                let c = self.compare(op, exact, x, y);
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
                        let w = i64::from(k.width) * 8;
                        let bad = match (w, k.signed) {
                            (64, true) => None,
                            (64, false) => {
                                Some(self.b.ins().icmp_imm_s(IntCC::SignedLessThan, x, 0))
                            }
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
                        let m = MemFlagsData::new();
                        let ins = self.b.ins();
                        match k.width {
                            1 => ins.istore8(m, x, at, 0),
                            2 => ins.istore16(m, x, at, 0),
                            4 => ins.istore32(m, x, at, 0),
                            _ => ins.store(m, x, at, 0),
                        };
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

    /// `x op y`, as integers (`exact`, and yes/no) or as the language
    /// compares integers, as numbers.
    fn compare(&mut self, op: CmpOp, exact: bool, x: V, y: V) -> V {
        let ins = self.b.ins();
        if exact {
            let cc = match op {
                CmpOp::Eq => IntCC::Equal,
                CmpOp::Ne => IntCC::NotEqual,
                CmpOp::Lt => IntCC::SignedLessThan,
                CmpOp::Le => IntCC::SignedLessThanOrEqual,
                CmpOp::Gt => IntCC::SignedGreaterThan,
                CmpOp::Ge => IntCC::SignedGreaterThanOrEqual,
            };
            return ins.icmp(cc, x, y);
        }
        let cc = match op {
            CmpOp::Eq => FloatCC::Equal,
            CmpOp::Ne => FloatCC::NotEqual,
            CmpOp::Lt => FloatCC::LessThan,
            CmpOp::Le => FloatCC::LessThanOrEqual,
            CmpOp::Gt => FloatCC::GreaterThan,
            CmpOp::Ge => FloatCC::GreaterThanOrEqual,
        };
        let fx = ins.fcvt_from_sint(types::F64, x);
        let fy = self.b.ins().fcvt_from_sint(types::F64, y);
        self.b.ins().fcmp(cc, fx, fy)
    }
}
