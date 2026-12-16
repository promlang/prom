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

use super::own::{Def, Few, Regions, Slots, effects, konst_kind, may_fail, term_effects};
use super::*;
use std::collections::HashMap;

/// What a part of a register is, at a point of the flow.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum St {
    /// Holds nothing to count: never set, or a value without pointers or
    /// an immortal one. Reading, copying, giving or dropping it does
    /// nothing.
    #[default]
    Zero,
    /// Moved or dropped, or a view of something dropped: must not be read.
    Dead,
    /// The flow holds this many counts of it.
    Held(u32),
    /// A view of the parts listed (empty: of something that outlives the
    /// flow, or the branch): valid while they are held. The list is kept
    /// once by the checker (`Checker::lists`); 0 is the empty one.
    Lent(u32),
}

impl St {
    /// `self` as one word (the tag in the two low bits, the number above
    /// them), so that two states are compared as words.
    fn code(self) -> u64 {
        match self {
            St::Zero => 0,
            St::Dead => 1,
            St::Held(n) => (u64::from(n) << 2) | 2,
            St::Lent(l) => (u64::from(l) << 2) | 3,
        }
    }

    /// The state of [`St::code`] `c`.
    fn of(c: u64) -> St {
        match c & 3 {
            0 => St::Zero,
            1 => St::Dead,
            2 => St::Held((c >> 2) as u32),
            _ => St::Lent((c >> 2) as u32),
        }
    }
}

/// The state of every part ([`St::code`]), with the parts held and the
/// views of other parts as sets of bits, so that what scans them looks at
/// those only: in one vector (a state is made for each block), the states
/// of the parts (`State::v`), then the parts `Held` (`State::held`), then
/// the parts `Lent` with parts listed (`State::views`).
struct State {
    words: Vec<u64>,
    /// How many parts.
    n: usize,
}

impl Clone for State {
    fn clone(&self) -> State {
        State {
            words: self.words.clone(),
            n: self.n,
        }
    }

    /// Reuses `self`'s room: a block's state is made from where it
    /// starts once for each time the block is run.
    fn clone_from(&mut self, from: &State) {
        self.words.clone_from(&from.words);
        self.n = from.n;
    }
}

/// The states of the parts of a register (most have one or a few).
type Sts = Few<St, 4>;

/// `n` parts, each `x`.
fn same(x: St, n: usize) -> Sts {
    let mut v = Sts::default();
    v.extend(std::iter::repeat_n(x, n));
    v
}

/// The members of a set of bits, in order.
fn members(bits: &[u64]) -> impl Iterator<Item = usize> + '_ {
    bits.iter().enumerate().flat_map(|(w, &b)| {
        let mut b = b;
        std::iter::from_fn(move || {
            (b != 0).then(|| {
                let k = b.trailing_zeros() as usize;
                b &= b - 1;
                w * 64 + k
            })
        })
    })
}

impl State {
    fn new(v: Vec<St>) -> State {
        let n = v.len();
        let mut st = State {
            words: vec![0; n + 2 * n.div_ceil(64)],
            n,
        };
        for (k, x) in v.into_iter().enumerate() {
            st.set(k, x);
        }
        st
    }

    fn empty() -> State {
        State {
            words: vec![],
            n: 0,
        }
    }

    /// The state of each part ([`St::code`]).
    fn v(&self) -> &[u64] {
        &self.words[..self.n]
    }

    /// The parts `Held`, as a set of bits.
    fn held(&self) -> &[u64] {
        let w = self.n.div_ceil(64);
        &self.words[self.n..self.n + w]
    }

    /// The parts `Lent` with parts listed, as a set of bits.
    fn views(&self) -> &[u64] {
        let w = self.n.div_ceil(64);
        &self.words[self.n + w..]
    }

    fn set(&mut self, k: usize, x: St) {
        let (w, bit) = (k / 64, 1u64 << (k % 64));
        let (held, views) = (self.n + w, self.n + self.n.div_ceil(64) + w);
        match &x {
            St::Held(_) => self.words[held] |= bit,
            _ => self.words[held] &= !bit,
        }
        match &x {
            St::Lent(roots) if *roots != 0 => self.words[views] |= bit,
            _ => self.words[views] &= !bit,
        }
        self.words[k] = x.code();
    }

    /// The state of part `k`.
    fn at(&self, k: usize) -> St {
        St::of(self.words[k])
    }
}

struct Checker<'t> {
    tir: &'t Tir,
    slots: Slots,
    regions: Regions,
    /// The lists of parts views are of ([`St::Lent`]), each kept once.
    lists: std::cell::RefCell<Lists>,
}

/// Lists of parts, each kept once, by number: 0 is the empty list.
struct Lists {
    all: Vec<Box<[u32]>>,
    known: HashMap<Box<[u32]>, u32>,
    /// The number of the list of each part alone, once made (else
    /// `u32::MAX`).
    single: Vec<u32>,
}

impl Default for Lists {
    fn default() -> Lists {
        Lists {
            all: vec![Box::new([])],
            known: HashMap::from([(Box::from([]), 0)]),
            single: vec![],
        }
    }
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
    let mut st = vec![St::Zero; slots.len()];
    for &r in &tir.inputs {
        let info = &tir.regs[r as usize];
        for s in slots.range(r) {
            st[s] = match info.own {
                Own::Owned => St::Held(1),
                Own::Borrowed => St::Lent(0),
                Own::Bytes => return Err(format!("input r{r} has pointers but no mode")),
            };
        }
    }
    let c = Checker {
        tir,
        slots,
        regions,
        lists: Default::default(),
    };
    c.region(0, State::new(st))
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
        // The blocks to run, the first in reverse postorder first, each
        // once.
        let mut todo = std::collections::BinaryHeap::new();
        let mut queued = vec![false; n];
        let push = |todo: &mut std::collections::BinaryHeap<_>, queued: &mut [bool], b: usize| {
            if !std::mem::replace(&mut queued[b], true) {
                todo.push(std::cmp::Reverse((rank[b], b)));
            }
        };
        push(&mut todo, &mut queued, entry);
        let mut st = State::empty();
        while let Some(std::cmp::Reverse((_, b))) = todo.pop() {
            queued[b] = false;
            st.clone_from(ins[b].as_ref().expect("a state where the block starts"));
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
                for s in members(st.held()) {
                    if self.regions.owns(region, self.slots.of[s].reg) {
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
                            push(&mut todo, &mut queued, succ);
                        }
                    }
                    slot @ None => {
                        *slot = Some(st.clone());
                        push(&mut todo, &mut queued, succ);
                    }
                }
            }
        }
        Ok(())
    }

    /// Joins `from` into `into`; whether it changed.
    fn join(&self, into: &mut State, from: &State) -> Result<bool, String> {
        if into.v() == from.v() {
            return Ok(false);
        }
        let mut changed = false;
        for s in 0..into.n {
            if into.v()[s] == from.v()[s] {
                continue;
            }
            let (a, b) = (&into.at(s), &from.at(s));
            let new = match (a, b) {
                (St::Zero, x) | (x, St::Zero) => *x,
                (St::Dead, St::Lent(_)) | (St::Lent(_), St::Dead) => St::Dead,
                (St::Lent(x), St::Lent(y)) => St::Lent(self.union(*x, *y)),
                (x, y) => {
                    return Err(format!(
                        "{} is {} on one path and {} on another",
                        self.name(s),
                        show(x),
                        show(y)
                    ));
                }
            };
            if into.v()[s] != new.code() {
                into.set(s, new);
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Part `s` is gone: views of it are dead too.
    fn kill(&self, st: &mut State, s: usize) {
        let lists = self.lists.borrow();
        for w in 0..st.views().len() {
            let mut bits = st.views()[w];
            while bits != 0 {
                let k = w * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if matches!(st.at(k), St::Lent(roots) if lists.all[roots as usize].contains(&(s as u32)))
                {
                    st.set(k, St::Dead);
                }
            }
        }
    }

    /// The number of the list of part `k` alone.
    fn single(&self, k: usize) -> u32 {
        if let Some(&n) = self.lists.borrow().single.get(k)
            && n != u32::MAX
        {
            return n;
        }
        let n = self.list(vec![k as u32]);
        let mut lists = self.lists.borrow_mut();
        if lists.single.len() <= k {
            lists.single.resize(k + 1, u32::MAX);
        }
        lists.single[k] = n;
        n
    }

    /// The number of the list `parts` (sorted, each once).
    fn list(&self, parts: Vec<u32>) -> u32 {
        let mut lists = self.lists.borrow_mut();
        if let Some(&k) = lists.known.get(parts.as_slice()) {
            return k;
        }
        let k = lists.all.len() as u32;
        let parts: Box<[u32]> = parts.into();
        lists.all.push(parts.clone());
        lists.known.insert(parts, k);
        k
    }

    /// The number of the list of the parts of lists `a` and `b`.
    fn union(&self, a: u32, b: u32) -> u32 {
        if a == b || b == 0 {
            return a;
        }
        if a == 0 {
            return b;
        }
        let mut u = {
            let lists = self.lists.borrow();
            let mut u = lists.all[a as usize].to_vec();
            u.extend(lists.all[b as usize].iter().copied());
            u
        };
        u.sort();
        u.dedup();
        self.list(u)
    }

    fn read(&self, st: &State, r: Reg, field: u32) -> Result<(), String> {
        for s in self.slots.part(r, field) {
            if st.at(s) == St::Dead {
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
        match st.at(s) {
            St::Zero => Ok(St::Zero),
            St::Held(1) => {
                st.set(s, St::Dead);
                self.kill(st, s);
                Ok(St::Held(1))
            }
            St::Held(n) => {
                st.set(s, St::Held(n - 1));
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
                    let x = match &st.at(k) {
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
                    st.set(k, x);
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
                let init = st
                    .v()
                    .iter()
                    .map(|&x| St::of(x))
                    .enumerate()
                    .map(|(k, x)| {
                        if self.regions.owns(br, s.of[k].reg) {
                            St::Zero
                        } else {
                            match x {
                                St::Held(_) => St::Lent(0),
                                other => other,
                            }
                        }
                    })
                    .collect();
                self.region(br, State::new(init))
                    .map_err(|e| format!("in branch {n} of together {t}: {e}"))?;
            }
        }
        // What was given, before it is taken.
        let zero = |st: &State, r: Reg| s.range(r).all(|k| st.at(k) == St::Zero);
        let mut given: Few<(Reg, bool), 3> = Few::default();
        given.extend(fx.gives.iter().map(|&g| (g, zero(st, g))));
        let given_zero = |r: Reg| {
            given
                .iter()
                .find(|(g, _)| *g == r)
                .expect("a register given")
                .1
        };
        let mut with_src = Sts::default();
        if let Some((_, Def::With { src, .. })) = fx.def {
            with_src.extend(s.range(src).map(|k| st.at(k)));
        }
        for &g in &fx.gives {
            self.give(st, g)?;
        }
        let mut produced = Sts::default();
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
            let new: Sts = match def {
                Def::Made => same(St::Held(1), dst.len()),
                Def::Const(c) => {
                    let x = match konst_kind(&self.tir.consts[c as usize]) {
                        Some(true) => St::Zero,
                        Some(false) => St::Lent(0),
                        None => St::Held(1),
                    };
                    same(x, dst.len())
                }
                Def::Record(rec) => {
                    if s.in_place[d as usize] {
                        let info = &self.tir.records[rec as usize];
                        let mut v = Sts::default();
                        v.extend(s.parts(d).iter().map(|&f| match f {
                            EXTRA => St::Zero,
                            f => match info.values[f as usize] {
                                Some(r) if !given_zero(r) => St::Held(1),
                                _ => St::Zero,
                            },
                        }));
                        v
                    } else {
                        same(St::Held(1), dst.len())
                    }
                }
                Def::With { field, val, .. } => {
                    if s.in_place[d as usize] {
                        let mut v = Sts::default();
                        for (x, &f) in with_src.iter().zip(s.parts(d).iter()) {
                            v.push(if f == field {
                                if given_zero(val) {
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
                        same(St::Held(1), dst.len())
                    }
                }
                Def::View { src, field, .. } => {
                    let mut from = Sts::default();
                    for k in s.part(src, field) {
                        from.push(match &st.at(k) {
                            St::Held(_) => St::Lent(self.single(k)),
                            other => *other,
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
            self.write(region, st, d, same(St::Held(1), n))?;
        }
        Ok(())
    }

    /// The states of `d`'s parts from those of part `field` of `src`: part
    /// by part for a whole value of the same type, else each the same.
    fn map(&self, src: Reg, field: u32, d: Reg, from: Sts) -> Result<Sts, String> {
        let n = self.slots.range(d).len();
        if from.len() == n && field == WHOLE && self.tir.ty(src) == self.tir.ty(d) {
            return Ok(from);
        }
        let mut one = St::Zero;
        for &x in from.iter() {
            one = match (one, x) {
                (St::Zero, x) | (x, St::Zero) => x,
                (St::Dead, _) | (_, St::Dead) => St::Dead,
                (St::Held(_), St::Held(_)) => St::Held(1),
                (St::Lent(a), St::Lent(b)) => St::Lent(self.union(a, b)),
                (a, b) => return Err(format!("parts both {} and {}", show(&a), show(&b))),
            };
        }
        if one == St::Dead {
            return Err(format!("a view of r{src}, which was moved or dropped"));
        }
        Ok(same(one, n))
    }

    fn write(&self, region: u32, st: &mut State, d: Reg, new: Sts) -> Result<(), String> {
        let range = self.slots.range(d);
        if range.is_empty() {
            return Ok(());
        }
        if !self.regions.owns(region, d) {
            return Err(format!("writes r{d}, which this branch does not own"));
        }
        for (k, &x) in range.zip(new.iter()) {
            if let St::Held(_) = st.at(k) {
                return Err(format!(
                    "sets {} while it holds a value (a leak)",
                    self.name(k)
                ));
            }
            st.set(k, x);
        }
        Ok(())
    }

    /// That the unwind of instruction `k` of block `b` is what the flow
    /// holds there (its operands given to it taken out).
    fn unwind(&self, region: u32, b: usize, k: usize, i: &Inst, st: &State) -> Result<(), String> {
        let u = self.tir.blocks[b].unwind[k];
        let parts = &self.tir.unwinds[u as usize];
        let mut listed: Few<usize, 8> = Few::default();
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
                match st.at(s) {
                    St::Zero | St::Held(1) => listed.push(s),
                    _ => {
                        return Err(format!(
                            "unwinds {}, which is {} there",
                            self.name(s),
                            show(&st.at(s))
                        ));
                    }
                }
            }
        }
        if u != 0 && !may_fail(i) {
            return Err("an unwind on an instruction that cannot fail".into());
        }
        if may_fail(i) {
            for s in members(st.held()) {
                if self.regions.owns(region, self.slots.of[s].reg) && !listed.contains(&s) {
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
