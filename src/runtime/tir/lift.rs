//! Fields lifted out of boxed records held once, and out of records kept
//! in place (spec/typed.md §4.8, §6.13).
//!
//! The selfhost checker threads its state through flows as boxed records,
//! and changes one of their lists or tables this way:
//!
//! ```prom
//! flow with_var w as walk and name as text and var as variable, gives walk:
//!     set vars to w.vars
//!     set vars[name] to var
//!     finish with w with vars: vars
//! ```
//!
//! Once ownership is explicit, `w.vars` is a field read then a `Dup`: the
//! table is held twice when `set vars[name]` changes it, so it is copied
//! whole, every time. When nothing reads `w` between (but its other fields)
//! until `with vars:` sets the field again, the table can be handed over
//! instead, when `w`'s block is held once ([`Inst::Lift`]): the field is
//! left zero bytes, which dropping frees nothing for, and `with` puts the
//! table back in place. As far as counts go, a lift is a field read and a
//! `Dup` (the verifier checks it so); that nothing sees the field while it
//! is empty is what this pass makes sure of.
//!
//! A record kept in place (`set where to w.where; set made to
//! where.made; ...; w with where: (where with made: made)`) is lifted from
//! the same way: its register alone holds it, so its field is always
//! handed over.

use super::*;
use std::collections::{HashMap, HashSet};

/// Lifts the fields of `tir` where it can. Runs on a flow whose ownership
/// is explicit.
pub(super) fn lift(tir: &mut Tir, layouts: &Layouts) {
    if !tir.owned {
        return;
    }
    let together = tir
        .blocks
        .iter()
        .any(|b| b.code.iter().any(|i| matches!(i, Inst::Together { .. })));
    if together {
        return;
    }
    // A boxed record, or one kept in place (which its register alone
    // holds: its field is always handed over).
    let record = |tir: &Tir, r: Reg| {
        matches!(layouts.get(tir.ty(r)).kind, Kind::Record { .. })
            && tir.regs[r as usize].own == Own::Owned
    };
    // Registers a view of the whole record may be made of (a copy, a
    // conversion that does not move): their fields may be read through it.
    let mut viewed = vec![false; tir.regs.len()];
    // How many times each field of each register is read.
    let mut reads: HashMap<(Reg, u32), usize> = HashMap::new();
    for b in &tir.blocks {
        for i in &b.code {
            match *i {
                Inst::Copy { src, .. }
                | Inst::Convert { src, mv: false, .. }
                | Inst::Narrow { src, mv: false, .. } => viewed[src as usize] = true,
                Inst::Field { src, field, .. } => *reads.entry((src, field)).or_default() += 1,
                _ => {}
            }
        }
    }
    let mut uses = vec![0usize; tir.regs.len()];
    for b in &tir.blocks {
        for i in &b.code {
            tir.defs_uses(i, &mut |r| uses[r as usize] += 1, &mut |_| {});
        }
        tir.term_uses(&b.end, &mut |r| uses[r as usize] += 1);
    }
    // Each place found: the block, the field read, the `Dup` of what is
    // kept (right after it, or after a copy of it: `set x to w.f`).
    let mut found = vec![];
    for (bi, b) in tir.blocks.iter().enumerate() {
        for k in 1..b.code.len() {
            let Inst::Dup { src: d } = b.code[k] else {
                continue;
            };
            let (j, src, field) = match b.code[k - 1] {
                Inst::Field { dst, src, field } if dst == d => (k - 1, src, field),
                Inst::Copy { dst, src: x } if dst == d && uses[x as usize] == 1 => {
                    let Some(j) = (0..k - 1)
                        .rev()
                        .find(|&j| matches!(b.code[j], Inst::Field { dst, .. } if dst == x))
                    else {
                        continue;
                    };
                    let Inst::Field { src, field, .. } = b.code[j] else {
                        unreachable!("a field read")
                    };
                    // Nothing between touches the record, the view or what
                    // it is copied to.
                    let quiet = b.code[j + 1..k - 1].iter().all(|i| {
                        let touches = std::cell::Cell::new(false);
                        let t = |r: Reg| touches.set(touches.get() | [src, x, d].contains(&r));
                        tir.defs_uses(i, &mut |r| t(r), &mut |r| t(r));
                        !touches.get()
                    });
                    if !quiet {
                        continue;
                    }
                    (j, src, field)
                }
                _ => continue,
            };
            if !record(tir, src)
                || viewed[src as usize]
                || reads.get(&(src, field)) != Some(&1)
                || !unseen(tir, bi, k + 1, src, field)
            {
                continue;
            }
            // Places of one block that do not overlap, so that taking
            // instructions out of one leaves the others where they are.
            if found
                .last()
                .is_some_and(|&(b, _, k0): &(usize, usize, usize)| b == bi && k0 >= j)
            {
                continue;
            }
            found.push((bi, j, k));
        }
    }
    // From the last, so that the places found stay right.
    for &(bi, j, k) in found.iter().rev() {
        let b = &mut tir.blocks[bi];
        let Inst::Dup { src: d } = b.code[k] else {
            unreachable!("a dup")
        };
        let Inst::Field { src, field, .. } = b.code[j] else {
            unreachable!("a field read")
        };
        // `Field x; ...; Copy d, x; Dup d` or `Field d; Dup d` becomes
        // `...; Lift d`.
        b.code.remove(k);
        b.unwind.remove(k);
        b.code[k - 1] = Inst::Lift { dst: d, src, field };
        if j != k - 1 {
            b.code.remove(j);
            b.unwind.remove(j);
        }
    }
}

/// Whether, from instruction `k` of block `b` on, on every path, the record
/// in `src` (or the register it is moved to, or the record a `With` of
/// another field makes of it) is only read for its other fields until it is
/// given to a `With` of `field`, or dropped.
fn unseen(tir: &Tir, b: usize, k: usize, src: Reg, field: u32) -> bool {
    let mut todo = vec![(b, k, src)];
    let mut seen: HashSet<(usize, Reg)> = HashSet::new();
    while let Some((b, k, mut h)) = todo.pop() {
        let block = &tir.blocks[b];
        let mut ended = false;
        for i in &block.code[k..] {
            let touches = std::cell::Cell::new(false);
            tir.defs_uses(
                i,
                &mut |r| touches.set(touches.get() | (r == h)),
                &mut |r| touches.set(touches.get() | (r == h)),
            );
            if !touches.get() {
                continue;
            }
            match *i {
                Inst::Field { src, field: g, .. } if src == h && g != field => {}
                Inst::With {
                    dst,
                    src,
                    field: g,
                    val,
                    ..
                } if src == h && val != h && dst != h => {
                    if g == field {
                        ended = true;
                        break;
                    }
                    h = dst;
                }
                Inst::Move { dst, src } if src == h && dst != h => h = dst,
                Inst::Drop { src } if src == h => {
                    ended = true;
                    break;
                }
                _ => return false,
            }
        }
        if ended {
            continue;
        }
        let mut used = false;
        tir.term_uses(&block.end, &mut |r| used |= r == h);
        if used {
            return false;
        }
        let next: Vec<BlockId> = match block.end {
            Term::Jmp(t) => vec![t],
            Term::Br { t, f, .. } => vec![t, f],
            Term::Switch { table, .. } => {
                let s = &tir.switches[table as usize];
                s.cases.iter().map(|(_, t)| *t).chain([s.default]).collect()
            }
            // The flow ends holding the record (an end that fails drops
            // it as it is).
            Term::Ret { .. } | Term::Yield { .. } => return false,
            Term::Stop { .. } | Term::Fail { .. } | Term::NoMatch { .. } => vec![],
        };
        for t in next {
            if seen.insert((t as usize, h)) {
                todo.push((t as usize, 0, h));
            }
        }
    }
    true
}
