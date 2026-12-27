//! Integer comparisons made exact where they give the same answer
//! (spec/typed.md §6.17).
//!
//! The language compares integers as numbers: `a < b` is `f64(a) <
//! f64(b)`, so two integers past 2^53 that round to the same number are
//! equal. Converting both and comparing them as numbers costs more than
//! comparing the integers, and gives the same answer whenever one of the
//! two is known to be strictly between -2^53 and 2^53:
//!
//! - such a `b` is a number exactly (`f64(b) = b`), and no other integer
//!   rounds to it (an integer of more than 2^53 rounds to 2^53 or more);
//! - so `f64(a) = f64(b)` exactly when `a = b`, and, the conversion never
//!   going down as its integer goes up, `f64(a) < f64(b)` exactly when
//!   `a < b`.
//!
//! The pass bounds each register of integers: how large its value can be,
//! whatever path the flow takes. A constant is as large as it is; a length
//! or count is below [`LEN_BOUND`] (2^48: no text, list or table of that
//! many characters or items fits in the memory of a machine prom runs
//! on); a sum, difference or product of bounded integers is bounded by
//! the sum or product of their bounds; a copy is as its source. Anything
//! else (an input, a field, an item, what a flow or the kernel gives) has
//! no bound. A register written more than once has the largest bound of
//! what is written to it; one that grows through a loop (`set i to i + 1`)
//! has none. Each `ICmp` with a side bounded below 2^53 is then made
//! `exact`.

use super::*;

/// What a length or count is below.
const LEN_BOUND: u128 = 1 << 48;

/// What a side of an exact comparison must be below.
const EXACT_BOUND: u128 = 1 << 53;

/// No bound.
const NONE: u128 = u128::MAX;

/// Makes the integer comparisons of `tir` exact where one side is bounded
/// below 2^53. How many it made exact.
pub(super) fn exact(tir: &mut Tir) -> usize {
    let together = tir
        .blocks
        .iter()
        .any(|b| b.code.iter().any(|i| matches!(i, Inst::Together { .. })));
    if together {
        return 0;
    }
    let bounds = bounds(tir);
    let small = |r: Reg| bounds[r as usize] < EXACT_BOUND;
    let mut made = 0;
    for b in &mut tir.blocks {
        for i in &mut b.code {
            if let Inst::ICmp { exact, a, b, .. } = i
                && !*exact
                && (small(*a) || small(*b))
            {
                *exact = true;
                made += 1;
            }
        }
    }
    made
}

/// For each register, a bound of the magnitude of the integers it holds,
/// `NONE` when there is none (and for most registers of other types,
/// which nothing here reads).
fn bounds(tir: &Tir) -> Vec<u128> {
    // Each register starts at 0 (nothing written yet) and grows to the
    // largest bound of what is written to it. A register still growing
    // after a few rounds grows through a loop: it has no bound.
    let mut bound = vec![0u128; tir.regs.len()];
    for &r in &tir.inputs {
        bound[r as usize] = NONE;
    }
    const ROUNDS: usize = 4;
    for round in 0.. {
        let mut changed = false;
        for i in tir.blocks.iter().flat_map(|b| b.code.iter()) {
            let mut defs: Vec<Reg> = vec![];
            tir.defs_uses(i, &mut |_| {}, &mut |r| defs.push(r));
            if defs.is_empty() {
                continue;
            }
            let of = |r: Reg| bound[r as usize];
            let new = match *i {
                Inst::Const { k, .. } => match tir.consts[k as usize] {
                    Konst::Int(n) => u128::from(n.unsigned_abs()),
                    _ => NONE,
                },
                Inst::Len { .. } => LEN_BOUND - 1,
                Inst::Copy { src, .. } | Inst::Move { src, .. } => of(src),
                Inst::Int { op, a, b, .. } => match op {
                    IntOp::Add | IntOp::Sub | IntOp::Step => of(a).saturating_add(of(b)),
                    IntOp::Mul => of(a).saturating_mul(of(b)),
                    // A quotient is no larger than what is divided, a
                    // remainder than what it is divided by.
                    IntOp::Div => of(a),
                    IntOp::Rem => of(b),
                    // Bits: any integer.
                    _ => NONE,
                },
                Inst::Neg { a, .. } => of(a),
                _ => NONE,
            };
            for d in defs {
                let at = &mut bound[d as usize];
                if new > *at {
                    *at = if round >= ROUNDS { NONE } else { new };
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    bound
}
