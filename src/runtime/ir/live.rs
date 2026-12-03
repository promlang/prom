//! Which registers are read again: a variable read for the last time is
//! moved ([`Op::Move`]) instead of copied.
//!
//! Values are shared and copied on write, so a copy costs a shared count
//! up and down, and keeps the value shared: a change to it (`with`, `add`,
//! `+`, `set t[k] to`) must then copy the whole list, record or table. A
//! variable that nothing reads again before it is set (`set w to run f
//! with w: w`, `finish with w`, `set now to now with ...`) can give its
//! value away instead, so the value stays held by one name and the next
//! change is made in place.
//!
//! The analysis is the usual backward liveness over the instructions of a
//! flow, on every register (variables, inputs and loop items, and the
//! registers of flows run in place). It is conservative: an instruction
//! that may or may not set a register is taken not to, and a flow with
//! `together` (whose branches read a copy of the frame) is left as it is.

use super::*;

/// A set of registers for each instruction, `words` words of 64 bits each,
/// in one list: no list of its own per instruction, so the fixed point
/// below allocates nothing as it goes round.
struct Regs {
    words: usize,
    bits: Vec<u64>,
}

impl Regs {
    fn new(sets: usize, regs: usize) -> Regs {
        let words = regs.div_ceil(64);
        Regs {
            words,
            bits: vec![0; sets * words],
        }
    }

    fn of(&self, i: usize) -> &[u64] {
        &self.bits[i * self.words..(i + 1) * self.words]
    }

    fn has(&self, i: usize, r: Reg) -> bool {
        (r as usize / 64) < self.words && self.of(i)[r as usize / 64] & (1 << (r % 64)) != 0
    }
}

/// Adds or removes register `r` in the set `set` (a register past the end
/// is in no set).
fn add(set: &mut [u64], r: Reg) {
    if let Some(w) = set.get_mut(r as usize / 64) {
        *w |= 1 << (r % 64);
    }
}

fn remove(set: &mut [u64], r: Reg) {
    if let Some(w) = set.get_mut(r as usize / 64) {
        *w &= !(1 << (r % 64));
    }
}

/// What an instruction reads and writes.
#[derive(Default)]
struct Effect {
    /// Each register read, once for each time it is read.
    reads: Vec<Reg>,
    /// The registers it surely sets (to a value or to none), after it has
    /// read what it reads: `x = x + 1` reads `x`, then sets it.
    sets: Vec<Reg>,
    /// It reads every register (`together`).
    reads_all: bool,
}

impl Lower<'_, '_, '_> {
    /// Turns each [`Op::Var`] read for the last time into an [`Op::Move`].
    pub(super) fn moves(&mut self) {
        if !self.togethers.is_empty() || self.code.is_empty() {
            return;
        }
        let n = self.code.len();
        let regs = self.top.max(self.slots) as usize;
        let effects: Vec<Effect> = (0..n).map(|i| self.effect(i)).collect();
        let succs: Vec<Vec<usize>> = (0..n).map(|i| self.succs(i)).collect();
        // Live after each instruction, to a fixed point.
        let mut live_out = Regs::new(n, regs);
        let mut live_in = Regs::new(n, regs);
        let words = live_out.words;
        let (mut out, mut inn) = (vec![0u64; words], vec![0u64; words]);
        loop {
            let mut changed = false;
            for i in (0..n).rev() {
                out.fill(0);
                for &s in &succs[i] {
                    if s < n {
                        for (a, b) in out.iter_mut().zip(live_in.of(s)) {
                            *a |= b;
                        }
                    }
                }
                let e = &effects[i];
                inn.copy_from_slice(&out);
                if e.reads_all {
                    inn.fill(!0);
                } else {
                    for &r in &e.sets {
                        remove(&mut inn, r);
                    }
                    for &r in &e.reads {
                        add(&mut inn, r);
                    }
                }
                let at = i * words..(i + 1) * words;
                if out[..] != live_out.bits[at.clone()] || inn[..] != live_in.bits[at.clone()] {
                    live_out.bits[at.clone()].copy_from_slice(&out);
                    live_in.bits[at].copy_from_slice(&inn);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        // A table entry (the values of a record, the values given to a
        // flow) belongs to one instruction; one used by more is left as it
        // is.
        let mut users: HashMap<(u8, u32), usize, BuildFnv> = HashMap::default();
        for ins in &self.code {
            if let Some(k) = table_of(ins) {
                *users.entry(k).or_default() += 1;
            }
        }
        for i in 0..n {
            let e = &effects[i];
            if e.reads_all {
                continue;
            }
            let once = |r: Reg| e.reads.iter().filter(|&&x| x == r).count() == 1;
            // Read once, and not read again before it is set: after this
            // instruction, or by it (after it has read what it reads).
            let dead = |r: Reg| once(r) && (!live_out.has(i, r) || e.sets.contains(&r));
            let mv = |op: &mut Op| {
                if let Op::Var(r, c) = *op
                    && dead(r)
                {
                    *op = Op::Move(r, c);
                }
            };
            let mut ins = self.code[i];
            let shared = table_of(&ins).is_some_and(|k| users[&k] > 1);
            match &mut ins {
                Ins::Mov { a, .. }
                | Ins::Drop { a }
                | Ins::Field { a, .. }
                | Ins::Neg { a, .. }
                | Ins::IsText { a, .. }
                | Ins::UpdateStart { a, .. }
                | Ins::UpdateField { a, .. }
                | Ins::Push { a, .. }
                | Ins::IterStart { a, .. }
                | Ins::Ret { a }
                | Ins::Br { a, .. }
                | Ins::BrText { a, .. }
                | Ins::BrMissing { a, .. }
                | Ins::Switch { a, .. } => mv(a),
                Ins::Index { a, b, .. }
                | Ins::Has { a, b, .. }
                | Ins::Bin { a, b, .. }
                | Ins::Add { a, b, .. }
                | Ins::AddInt { a, b, .. }
                | Ins::SubInt { a, b, .. }
                | Ins::MulInt { a, b, .. }
                | Ins::BrCmp { a, b, .. }
                | Ins::BrCmpInt { a, b, .. }
                | Ins::BrEq { a, b, .. }
                | Ins::BrIn { a, b, .. } => {
                    mv(a);
                    mv(b);
                }
                Ins::Append { a, .. } => mv(a),
                Ins::SetEntry { key, a, .. } => {
                    mv(key);
                    mv(a);
                }
                Ins::Remove { key, .. } => mv(key),
                Ins::Call { args, .. } => {
                    for a in args.iter_mut() {
                        mv(a);
                    }
                }
                Ins::CallN { args: t, .. } | Ins::List { items: t, .. } if !shared => {
                    for a in self.lists[*t as usize].iter_mut() {
                        mv(a);
                    }
                }
                Ins::Record { rec, .. } if !shared => {
                    for a in self.records[*rec as usize].values.iter_mut() {
                        mv(a);
                    }
                }
                Ins::Run { call, .. } if !shared => {
                    for a in self.calls[*call as usize].args.iter_mut() {
                        mv(a);
                    }
                }
                Ins::Ask { ask, .. } if !shared => {
                    if let AskAbout::Given(list) = &mut self.asks[*ask as usize].about {
                        for (_, a) in list.iter_mut() {
                            mv(a);
                        }
                    }
                }
                // Nothing to move: they read a register as it is, or
                // nothing.
                Ins::CallN { .. }
                | Ins::List { .. }
                | Ins::Record { .. }
                | Ins::Run { .. }
                | Ins::Ask { .. }
                | Ins::Clear { .. }
                | Ins::ClearRange { .. }
                | Ins::Copy { .. }
                | Ins::Inputs { .. }
                | Ins::Fail { .. }
                | Ins::NeedInt { .. }
                | Ins::NeedText { .. }
                | Ins::NeedRecord { .. }
                | Ins::Together { .. }
                | Ins::Jmp { .. }
                | Ins::BrSet { .. }
                | Ins::NoMatch { .. }
                | Ins::IterNext { .. }
                | Ins::RangeNext { .. }
                | Ins::Tick { .. }
                | Ins::Stop { .. } => {}
            }
            self.code[i] = ins;
        }
    }

    /// The instructions that may run after instruction `i`.
    fn succs(&self, i: usize) -> Vec<usize> {
        let mut ins = self.code[i];
        match ins {
            Ins::Jmp { to } => vec![to as usize],
            Ins::Ret { .. } | Ins::Stop { .. } | Ins::Fail { .. } | Ins::NoMatch { .. } => vec![],
            Ins::Switch { table, .. } => {
                let s = &self.switches[table as usize];
                let mut out: Vec<usize> = s.small.iter().map(|(_, l)| *l as usize).collect();
                out.extend(s.map.values().map(|l| *l as usize));
                out.push(s.default as usize);
                out
            }
            _ => {
                let mut out = vec![i + 1];
                each_target(&mut ins, &mut |l| out.push(*l as usize));
                out
            }
        }
    }

    /// What instruction `i` reads and sets.
    fn effect(&self, i: usize) -> Effect {
        let mut e = Effect::default();
        let paths = &self.paths;
        let op = |e: &mut Effect, o: Op| match o {
            Op::Tmp(r) | Op::Reg(r) | Op::Var(r, _) | Op::Move(r, _) => e.reads.push(r),
            Op::Path(p) => e.reads.push(paths[p as usize].slot),
            Op::Const(_) => {}
        };
        match self.code[i] {
            Ins::Mov { dst, a } => {
                op(&mut e, a);
                e.sets.push(dst);
            }
            Ins::Clear { dst } => e.sets.push(dst),
            Ins::ClearRange { from, to } => e.sets.extend(from..to),
            Ins::Copy { dst, src } => {
                e.reads.push(src);
                e.sets.push(dst);
            }
            Ins::Inputs { info } => {
                // Reads each input, and may give it another shape.
                e.reads
                    .extend(self.inlines[info as usize].inputs.iter().map(|i| i.0));
            }
            Ins::Drop { a }
            | Ins::NeedRecord { a }
            | Ins::NeedInt { a, .. }
            | Ins::NeedText { a, .. }
            | Ins::Ret { a }
            | Ins::Stop { a }
            | Ins::NoMatch { a }
            | Ins::Br { a, .. }
            | Ins::BrText { a, .. }
            | Ins::BrMissing { a, .. }
            | Ins::Switch { a, .. } => op(&mut e, a),
            Ins::Fail { .. } | Ins::Jmp { .. } => {}
            Ins::Field { dst, a, .. }
            | Ins::Neg { dst, a }
            | Ins::IsText { dst, a, .. }
            | Ins::UpdateStart { dst, a } => {
                op(&mut e, a);
                e.sets.push(dst);
            }
            Ins::Index { dst, a, b }
            | Ins::Has { dst, a, b }
            | Ins::Bin { dst, a, b, .. }
            | Ins::Add { dst, a, b }
            | Ins::AddInt { dst, a, b }
            | Ins::SubInt { dst, a, b }
            | Ins::MulInt { dst, a, b } => {
                op(&mut e, a);
                op(&mut e, b);
                e.sets.push(dst);
            }
            Ins::BrCmp { a, b, .. }
            | Ins::BrCmpInt { a, b, .. }
            | Ins::BrEq { a, b, .. }
            | Ins::BrIn { a, b, .. } => {
                op(&mut e, a);
                op(&mut e, b);
            }
            Ins::Append { slot, a } => {
                e.reads.push(slot);
                op(&mut e, a);
            }
            Ins::Call { f, dst, args } => {
                for a in args.iter().take(arity(f)) {
                    op(&mut e, *a);
                }
                e.sets.push(dst);
            }
            Ins::CallN { dst, args: t, .. } | Ins::List { dst, items: t } => {
                for a in self.lists[t as usize].iter() {
                    op(&mut e, *a);
                }
                e.sets.push(dst);
            }
            Ins::Record { dst, rec } => {
                for a in self.records[rec as usize].values.iter() {
                    op(&mut e, *a);
                }
                e.sets.push(dst);
            }
            Ins::UpdateField { dst, a, .. } => {
                op(&mut e, a);
                e.reads.push(dst);
            }
            Ins::Push { list, a, .. } => {
                op(&mut e, a);
                e.reads.extend(list);
            }
            Ins::SetEntry { table, key, a, .. } => {
                op(&mut e, key);
                op(&mut e, a);
                e.reads.extend(table);
            }
            Ins::Remove { table, key, .. } => {
                op(&mut e, key);
                e.reads.extend(table);
            }
            Ins::Run { dst, call } => {
                let c = &self.calls[call as usize];
                for a in c.args.iter() {
                    op(&mut e, *a);
                }
                for from in c.inputs.iter() {
                    if let From::Name(Some(r)) = from {
                        e.reads.push(*r);
                    }
                }
                e.sets.push(dst);
            }
            Ins::Ask { dst, ask } => {
                match &self.asks[ask as usize].about {
                    AskAbout::Given(list) => {
                        for (_, a) in list.iter() {
                            op(&mut e, *a);
                        }
                    }
                    AskAbout::Inputs(list) => e.reads.extend(list.iter().filter_map(|(_, r)| *r)),
                }
                e.sets.push(dst);
            }
            Ins::Together { .. } => e.reads_all = true,
            Ins::BrSet { slot, .. } => e.reads.push(slot),
            Ins::IterStart { list, at, a } => {
                op(&mut e, a);
                e.sets.push(list);
                e.sets.push(at);
            }
            // The item is set only when the loop goes on: taken as not set.
            Ins::IterNext { list, at, .. } => {
                e.reads.push(list);
                e.reads.push(at);
            }
            Ins::RangeNext { cur, end, .. } => {
                e.reads.push(cur);
                e.reads.push(end);
            }
            Ins::Tick { counter, .. } => e.reads.push(counter),
        }
        e
    }
}

/// How many of the three values of [`Ins::Call`] the built-in reads.
fn arity(f: Builtin) -> usize {
    match f {
        Builtin::Part => 3,
        Builtin::Item | Builtin::Div | Builtin::Rem | Builtin::Text(..) => 2,
        _ => 1,
    }
}

/// The table entry an instruction reads its values from, if any.
fn table_of(ins: &Ins) -> Option<(u8, u32)> {
    match *ins {
        Ins::CallN { args: t, .. } | Ins::List { items: t, .. } => Some((0, t)),
        Ins::Record { rec, .. } => Some((1, rec)),
        Ins::Run { call, .. } => Some((2, call)),
        Ins::Ask { ask, .. } => Some((3, ask)),
        _ => None,
    }
}
