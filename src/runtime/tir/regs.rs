//! The registers an instruction or a block's end reads and writes.

use super::*;

/// The register an instruction writes, for those that write one.
pub(super) fn dst_of(i: &Inst) -> Option<Reg> {
    let mut i = *i;
    dst_mut(&mut i).map(|d| *d)
}

pub(super) fn dst_mut(i: &mut Inst) -> Option<&mut Reg> {
    match i {
        Inst::Const { dst, .. }
        | Inst::Copy { dst, .. }
        | Inst::Move { dst, .. }
        | Inst::Take { dst, .. }
        | Inst::Lift { dst, .. }
        | Inst::Convert { dst, .. }
        | Inst::Narrow { dst, .. }
        | Inst::ToDyn { dst, .. }
        | Inst::FromDyn { dst, .. }
        | Inst::Int { dst, .. }
        | Inst::Num { dst, .. }
        | Inst::Neg { dst, .. }
        | Inst::ICmp { dst, .. }
        | Inst::NCmp { dst, .. }
        | Inst::Eq { dst, .. }
        | Inst::Not { dst, .. }
        | Inst::IsMissing { dst, .. }
        | Inst::IsOption { dst, .. }
        | Inst::Len { dst, .. }
        | Inst::Kernel { dst, .. }
        | Inst::Record { dst, .. }
        | Inst::Field { dst, .. }
        | Inst::OptionField { dst, .. }
        | Inst::With { dst, .. }
        | Inst::List { dst, .. }
        | Inst::Index { dst, .. }
        | Inst::ItemAt { dst, .. }
        | Inst::TableGet { dst, .. }
        | Inst::TableHas { dst, .. }
        | Inst::Call { dst, .. }
        | Inst::Ask { dst, .. }
        | Inst::Dyn { dst, .. } => Some(dst),
        Inst::Push { .. }
        | Inst::Reserve { .. }
        | Inst::TableSet { .. }
        | Inst::TableRemove { .. }
        | Inst::Together { .. }
        | Inst::Tick { .. }
        | Inst::Deep { .. }
        | Inst::Dup { .. }
        | Inst::Drop { .. }
        | Inst::DropField { .. } => None,
    }
}

/// Calls `f` on every register field of `i` (not those of its tables).
pub(super) fn inst_regs(i: &mut Inst, f: &mut impl FnMut(&mut Reg)) {
    match i {
        Inst::Const { dst, .. }
        | Inst::Kernel { dst, .. }
        | Inst::Record { dst, .. }
        | Inst::List { dst, .. }
        | Inst::Call { dst, .. }
        | Inst::Ask { dst, .. }
        | Inst::Dyn { dst, .. } => f(dst),
        Inst::Copy { dst, src }
        | Inst::Move { dst, src }
        | Inst::Take { dst, src, .. }
        | Inst::Lift { dst, src, .. }
        | Inst::Convert { dst, src, .. }
        | Inst::Narrow { dst, src, .. }
        | Inst::ToDyn { dst, src }
        | Inst::FromDyn { dst, src, .. }
        | Inst::IsMissing { dst, src }
        | Inst::IsOption { dst, src, .. }
        | Inst::Len { dst, src }
        | Inst::Field { dst, src, .. }
        | Inst::OptionField { dst, src, .. } => {
            f(dst);
            f(src);
        }
        Inst::Neg { dst, a } | Inst::Not { dst, a } => {
            f(dst);
            f(a);
        }
        Inst::Int { dst, a, b, .. }
        | Inst::Num { dst, a, b, .. }
        | Inst::ICmp { dst, a, b, .. }
        | Inst::NCmp { dst, a, b, .. }
        | Inst::Eq { dst, a, b, .. } => {
            f(dst);
            f(a);
            f(b);
        }
        Inst::With { dst, src, val, .. } => {
            f(dst);
            f(src);
            f(val);
        }
        Inst::Index { dst, list, at } | Inst::ItemAt { dst, list, at } => {
            f(dst);
            f(list);
            f(at);
        }
        Inst::Push { list, val, .. } => {
            f(list);
            f(val);
        }
        Inst::Reserve { list, lo, hi, .. } => {
            f(list);
            f(lo);
            f(hi);
        }
        Inst::Dup { src } | Inst::Drop { src } | Inst::DropField { src, .. } => f(src),
        Inst::TableGet { dst, table, key } | Inst::TableHas { dst, table, key } => {
            f(dst);
            f(table);
            f(key);
        }
        Inst::TableSet {
            table, key, val, ..
        } => {
            f(table);
            f(key);
            f(val);
        }
        Inst::TableRemove { table, key, .. } => {
            f(table);
            f(key);
        }
        Inst::Tick { counter, .. } => f(counter),
        Inst::Together { .. } | Inst::Deep { .. } => {}
    }
}

pub(super) fn term_regs(t: &Term, f: &mut impl FnMut(Reg)) {
    let mut t = *t;
    term_regs_mut(&mut t, &mut |r| f(*r));
}

pub(super) fn term_regs_mut(t: &mut Term, f: &mut impl FnMut(&mut Reg)) {
    match t {
        Term::Br { cond, .. } => f(cond),
        Term::Switch { src, .. }
        | Term::Ret { src }
        | Term::Yield { src }
        | Term::Stop { src }
        | Term::NoMatch { src } => f(src),
        Term::Jmp(_) | Term::Fail { .. } => {}
    }
}
