//! The count balance of a flow's TIR once ownership is explicit
//! (spec/typed.md §2.5, §4.4): on every path, every value the flow owns is
//! given away, moved or dropped exactly once; a borrowed value is never
//! dropped, nor given away without a `Dup`; nothing is read after it was
//! moved or dropped, nor a view after what it is a view of was; what an
//! instruction that may fail leaves to drop is exactly what the flow
//! holds there.
//!
//! The check runs the flow on abstract states, one per part of a register
//! ([`Slots`]): it holds nothing to count, it is dead (moved or dropped),
//! the flow holds `n` counts of it, or it is a view of other parts.

use super::own::{Def, Regions, Slots, effects, konst_kind, may_fail, term_effects};
use super::*;
use std::collections::HashMap;

/// What a part of a register is, at a point of the flow.
#[derive(Clone, Debug, PartialEq)]
enum St {
    /// Holds nothing to count: never set, or a value without pointers or
    /// an immortal one. Reading, copying, giving or dropping it does
    /// nothing.
    Zero,
    /// Moved or dropped, or a view of something dropped: must not be read.
    Dead,
    /// The flow holds this many counts of it.
    Held(u32),
    /// A view of the parts listed (empty: of something that outlives the
    /// flow, or the branch): valid while they are held.
    Lent(Vec<u32>),
}

type State = Vec<St>;

struct Checker<'t> {
    tir: &'t Tir,
    slots: Slots,
    regions: Regions,
}

/// Checks the count balance of `tir` (nothing to check before the
/// ownership pass has run).
pub(super) fn check(tir: &Tir, layouts: &Layouts) -> Result<(), String> {
    if !tir.owned {
        return Ok(());
    }
    let slots = Slots::new(tir, layouts);
    let regions = Regions::new(tir)?;
    for (b, block) in tir.blocks.iter().enumerate() {
        if block.unwind.len() != block.code.len() {
            return Err(format!("block {b}: an unwind for each instruction"));
        }
        for &u in &block.unwind {
            if u as usize >= tir.unwinds.len() {
                return Err(format!("block {b}: unwind {u}, of {}", tir.unwinds.len()));
            }
        }
    }
    for c in &tir.calls {
        if c.owned.len() != c.args.len() {
            return Err(format!("the call of `{}`: a mode for each input", c.flow));
        }
    }
    let mut st: State = vec![St::Zero; slots.len()];
    for &r in &tir.inputs {
        let info = &tir.regs[r as usize];
        for s in slots.range(r) {
            st[s] = match info.own {
                Own::Owned => St::Held(1),
                Own::Borrowed => St::Lent(vec![]),
                Own::Bytes => return Err(format!("input r{r} has pointers but no mode")),
            };
        }
    }
    let c = Checker {
        tir,
        slots,
        regions,
    };
    c.region(0, st)
}

impl Checker<'_> {
    fn name(&self, s: usize) -> String {
        let p = self.slots.of[s];
        match p.field {
            WHOLE => format!("r{}", p.reg),
            EXTRA => format!("r{}.extra", p.reg),
            f => format!("r{}.#{f}", p.reg),
        }
    }

    /// Runs region `region` (the flow, or a branch of `together`) from its
    /// first block, in state `init`.
    fn region(&self, region: u32, init: State) -> Result<(), String> {
        let entry = self.regions.entry[region as usize] as usize;
        // Blocks in reverse postorder, so that most are run once.
        let n = self.tir.blocks.len();
        let mut rank = vec![usize::MAX; n];
        {
            let mut post = vec![];
            let mut seen = vec![false; n];
            let mut stack = vec![(entry, false)];
            while let Some((b, done)) = stack.pop() {
                if done {
                    post.push(b);
                    continue;
                }
                if std::mem::replace(&mut seen[b], true) {
                    continue;
                }
                stack.push((b, true));
                for s in term_effects(self.tir, &self.tir.blocks[b].end).succs {
                    if !seen[s as usize] {
                        stack.push((s as usize, false));
                    }
                }
            }
            for (k, b) in post.iter().rev().enumerate() {
                rank[*b] = k;
            }
        }
        let mut ins: Vec<Option<State>> = vec![None; n];
        ins[entry] = Some(init);
        let mut todo = std::collections::BTreeSet::new();
        todo.insert((rank[entry], entry));
        while let Some((_, b)) = todo.pop_first() {
            let mut st = ins[b].clone().expect("a state where the block starts");
            let block = &self.tir.blocks[b];
            for (k, i) in block.code.iter().enumerate() {
                self.step(region, b, k, i, &mut st)
                    .map_err(|e| format!("block {b}, instruction {k} ({i:?}): {e}"))?;
            }
            let t = term_effects(self.tir, &block.end);
            let at = |e: String| format!("block {b}, its end ({:?}): {e}", block.end);
            for &r in &t.reads {
                self.read(&st, r, WHOLE).map_err(at)?;
            }
            if let Some(g) = t.gives {
                self.give(&mut st, g).map_err(at)?;
            }
            if t.succs.is_empty() {
                for (s, x) in st.iter().enumerate() {
                    if matches!(x, St::Held(_)) && self.regions.owns(region, self.slots.of[s].reg) {
                        return Err(at(format!(
                            "{} is still held where the flow ends (a leak)",
                            self.name(s)
                        )));
                    }
                }
            }
            for succ in t.succs {
                let succ = succ as usize;
                match &mut ins[succ] {
                    Some(have) => {
                        if self
                            .join(have, &st)
                            .map_err(|e| format!("block {succ}, from block {b}: {e}"))?
                        {
                            todo.insert((rank[succ], succ));
                        }
                    }
                    slot @ None => {
                        *slot = Some(st.clone());
                        todo.insert((rank[succ], succ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Joins `from` into `into`; whether it changed.
    fn join(&self, into: &mut State, from: &State) -> Result<bool, String> {
        let mut changed = false;
        for (s, (a, b)) in into.iter_mut().zip(from).enumerate() {
            if a == b {
                continue;
            }
            let new = match (&*a, b) {
                (St::Zero, x) | (x, St::Zero) => x.clone(),
                (St::Dead, St::Lent(_)) | (St::Lent(_), St::Dead) => St::Dead,
                (St::Lent(x), St::Lent(y)) => {
                    let mut u = x.clone();
                    u.extend(y.iter().copied());
                    u.sort();
                    u.dedup();
                    St::Lent(u)
                }
                (x, y) => {
                    return Err(format!(
                        "{} is {} on one path and {} on another",
                        self.name(s),
                        show(x),
                        show(y)
                    ));
                }
            };
            if *a != new {
                *a = new;
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Part `s` is gone: views of it are dead too.
    fn kill(st: &mut State, s: usize) {
        for x in st.iter_mut() {
            if let St::Lent(roots) = x
                && roots.contains(&(s as u32))
            {
                *x = St::Dead;
            }
        }
    }

    fn read(&self, st: &State, r: Reg, field: u32) -> Result<(), String> {
        for s in self.slots.part(r, field) {
            if st[s] == St::Dead {
                return Err(format!(
                    "reads {} after it was moved or dropped",
                    self.name(s)
                ));
            }
        }
        Ok(())
    }

    /// One count of part `s` given away or dropped (`what`); what the
    /// receiver gets.
    fn take(&self, st: &mut State, s: usize, what: &str) -> Result<St, String> {
        match st[s].clone() {
            St::Zero => Ok(St::Zero),
            St::Held(1) => {
                st[s] = St::Dead;
                Self::kill(st, s);
                Ok(St::Held(1))
            }
            St::Held(n) => {
                st[s] = St::Held(n - 1);
                Ok(St::Held(1))
            }
            St::Lent(_) => Err(format!(
                "{what} {}, which the flow borrows, without a dup",
                self.name(s)
            )),
            St::Dead => Err(format!(
                "{what} {} after it was moved or dropped",
                self.name(s)
            )),
        }
    }

    fn give(&self, st: &mut State, r: Reg) -> Result<(), String> {
        for s in self.slots.range(r) {
            self.take(st, s, "gives")?;
        }
        Ok(())
    }

    fn step(
        &self,
        region: u32,
        b: usize,
        k: usize,
        i: &Inst,
        st: &mut State,
    ) -> Result<(), String> {
        let s = &self.slots;
        match *i {
            Inst::Dup { src } => {
                if !s.counted(src) {
                    return Err("a dup of a value without pointers".into());
                }
                for k in s.range(src) {
                    st[k] = match &st[k] {
                        St::Zero => St::Zero,
                        St::Held(n) => St::Held(n + 1),
                        St::Lent(_) => St::Held(1),
                        St::Dead => {
                            return Err(format!(
                                "copies {} after it was moved or dropped",
                                self.name(k)
                            ));
                        }
                    };
                }
                return Ok(());
            }
            Inst::Drop { src } | Inst::DropField { src, .. } => {
                let range = match *i {
                    Inst::DropField { field, .. } => {
                        let r = s.part(src, field);
                        if r.len() != 1 || field == WHOLE {
                            return Err("a drop of a field that is not a part".into());
                        }
                        r
                    }
                    _ => s.range(src),
                };
                if range.is_empty() {
                    return Err("a drop of a value without pointers".into());
                }
                if !self.regions.owns(region, src) {
                    return Err(format!("drops r{src}, which this branch does not own"));
                }
                for k in range {
                    self.take(st, k, "drops")?;
                }
                return Ok(());
            }
            _ => {}
        }
        let fx = effects(self.tir, s, i);
        for &(r, f) in &fx.reads {
            self.read(st, r, f)?;
        }
        if let Some(t) = fx.together {
            for n in 0..self.tir.togethers[t as usize].len() {
                let br = self.regions.branches[t as usize][n];
                let init: State = st
                    .iter()
                    .enumerate()
                    .map(|(k, x)| {
                        if self.regions.owns(br, s.of[k].reg) {
                            St::Zero
                        } else {
                            match x {
                                St::Held(_) => St::Lent(vec![]),
                                other => other.clone(),
                            }
                        }
                    })
                    .collect();
                self.region(br, init)
                    .map_err(|e| format!("in branch {n} of together {t}: {e}"))?;
            }
        }
        // What was given, before it is taken.
        let zero = |st: &State, r: Reg| s.range(r).all(|k| st[k] == St::Zero);
        let given_zero: HashMap<Reg, bool> = fx.gives.iter().map(|&g| (g, zero(st, g))).collect();
        let with_src: Vec<St> = match fx.def {
            Some((_, Def::With { src, .. })) => s.range(src).map(|k| st[k].clone()).collect(),
            _ => vec![],
        };
        for &g in &fx.gives {
            self.give(st, g)?;
        }
        let mut produced = vec![];
        if let Some((_, Def::Moved { src, field })) = fx.def {
            if !self.regions.owns(region, src) && s.counted(src) {
                return Err(format!("moves r{src}, which this branch does not own"));
            }
            for k in s.part(src, field) {
                produced.push(self.take(st, k, "moves")?);
            }
        }
        self.unwind(region, b, k, i, st)?;
        if let Some((d, def)) = fx.def {
            let dst = s.range(d);
            let new: Vec<St> = match def {
                Def::Made => vec![St::Held(1); dst.len()],
                Def::Const(c) => {
                    let x = match konst_kind(&self.tir.consts[c as usize]) {
                        Some(true) => St::Zero,
                        Some(false) => St::Lent(vec![]),
                        None => St::Held(1),
                    };
                    vec![x; dst.len()]
                }
                Def::Record(rec) => {
                    if s.in_place[d as usize] {
                        let info = &self.tir.records[rec as usize];
                        s.parts[d as usize]
                            .iter()
                            .map(|&f| match f {
                                EXTRA => St::Zero,
                                f => match info.values[f as usize] {
                                    Some(r) if !given_zero[&r] => St::Held(1),
                                    _ => St::Zero,
                                },
                            })
                            .collect()
                    } else {
                        vec![St::Held(1); dst.len()]
                    }
                }
                Def::With { field, val, .. } => {
                    if s.in_place[d as usize] {
                        let mut v = vec![];
                        for (x, &f) in with_src.iter().zip(s.parts[d as usize].iter()) {
                            v.push(if f == field {
                                if given_zero[&val] {
                                    St::Zero
                                } else {
                                    St::Held(1)
                                }
                            } else {
                                match x {
                                    St::Zero => St::Zero,
                                    _ => St::Held(1),
                                }
                            });
                        }
                        v
                    } else {
                        vec![St::Held(1); dst.len()]
                    }
                }
                Def::View { src, field, .. } => {
                    let mut from = vec![];
                    for k in s.part(src, field) {
                        from.push(match &st[k] {
                            St::Held(_) => St::Lent(vec![k as u32]),
                            other => other.clone(),
                        });
                    }
                    self.map(src, field, d, from)?
                }
                Def::Moved { src, field } => self.map(src, field, d, produced)?,
            };
            self.write(region, st, d, new)?;
        }
        for &d in &fx.more_defs {
            let n = s.range(d).len();
            self.write(region, st, d, vec![St::Held(1); n])?;
        }
        Ok(())
    }

    /// The states of `d`'s parts from those of part `field` of `src`: part
    /// by part for a whole value of the same type, else each the same.
    fn map(&self, src: Reg, field: u32, d: Reg, from: Vec<St>) -> Result<Vec<St>, String> {
        let n = self.slots.range(d).len();
        if from.len() == n && field == WHOLE && self.tir.ty(src) == self.tir.ty(d) {
            return Ok(from);
        }
        let mut one = St::Zero;
        for x in from {
            one = match (one, x) {
                (St::Zero, x) | (x, St::Zero) => x,
                (St::Dead, _) | (_, St::Dead) => St::Dead,
                (St::Held(_), St::Held(_)) => St::Held(1),
                (St::Lent(mut a), St::Lent(b)) => {
                    a.extend(b);
                    a.sort();
                    a.dedup();
                    St::Lent(a)
                }
                (a, b) => return Err(format!("parts both {} and {}", show(&a), show(&b))),
            };
        }
        if one == St::Dead {
            return Err(format!("a view of r{src}, which was moved or dropped"));
        }
        Ok(vec![one; n])
    }

    fn write(&self, region: u32, st: &mut State, d: Reg, new: Vec<St>) -> Result<(), String> {
        let range = self.slots.range(d);
        if range.is_empty() {
            return Ok(());
        }
        if !self.regions.owns(region, d) {
            return Err(format!("writes r{d}, which this branch does not own"));
        }
        for (k, x) in range.zip(new) {
            if let St::Held(_) = st[k] {
                return Err(format!(
                    "sets {} while it holds a value (a leak)",
                    self.name(k)
                ));
            }
            st[k] = x;
        }
        Ok(())
    }

    /// That the unwind of instruction `k` of block `b` is what the flow
    /// holds there (its operands given to it taken out).
    fn unwind(&self, region: u32, b: usize, k: usize, i: &Inst, st: &State) -> Result<(), String> {
        let u = self.tir.blocks[b].unwind[k];
        let parts = &self.tir.unwinds[u as usize];
        let mut listed = vec![];
        for p in parts.iter() {
            if !self.regions.owns(region, p.reg) {
                return Err(format!(
                    "unwinds r{}, which this branch does not own",
                    p.reg
                ));
            }
            let range = self.slots.part(p.reg, p.field);
            if range.is_empty() {
                return Err(format!("unwinds r{}, which has no pointers", p.reg));
            }
            for s in range {
                match st[s] {
                    St::Zero | St::Held(1) => listed.push(s),
                    _ => {
                        return Err(format!(
                            "unwinds {}, which is {} there",
                            self.name(s),
                            show(&st[s])
                        ));
                    }
                }
            }
        }
        if u != 0 && !may_fail(i) {
            return Err("an unwind on an instruction that cannot fail".into());
        }
        if may_fail(i) {
            for (s, x) in st.iter().enumerate() {
                if matches!(x, St::Held(_))
                    && self.regions.owns(region, self.slots.of[s].reg)
                    && !listed.contains(&s)
                {
                    return Err(format!(
                        "may fail holding {}, which its unwind does not drop",
                        self.name(s)
                    ));
                }
            }
        }
        Ok(())
    }
}

fn show(x: &St) -> String {
    match x {
        St::Zero => "empty".into(),
        St::Dead => "moved or dropped".into(),
        St::Held(1) => "held".into(),
        St::Held(n) => format!("held {n} times"),
        St::Lent(_) => "borrowed".into(),
    }
}
