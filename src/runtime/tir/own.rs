//! Ownership (spec/typed.md §4, M9 T5): which registers a flow owns,
//! where a value is handed over (a move), copied (a count up, `Dup`) or
//! dropped, and what an instruction that fails leaves to drop. The pass
//! runs on the TIR of every flow of a project at once, since whether a
//! flow takes or borrows each input (§4.2) depends on the flows it runs.
//!
//! - **Parts.** Ownership follows each register with pointers as one
//!   part, or, for a record kept in place, each field with pointers and the
//!   `extra` word as parts of their own ([`Slots`]): a field can be moved
//!   out ([`Inst::Take`]) while others are still read, and the others are
//!   dropped on their own ([`Inst::DropField`]).
//! - **Owned and borrowed registers.** A register is borrowed when every
//!   value it is given is a view (a constant, a field, an item, a copy of
//!   another register, an input the flow borrows) and it is never given
//!   away; it is then never counted. Its views must not outlive what they
//!   are views of: each use of a borrowed register is a use of the owned
//!   parts it is a view of (its *roots*), so they live as long, and a
//!   borrowed register still live where one of its roots is set again is
//!   made owned instead. Every other register with pointers is owned.
//! - **Inputs** are borrowed unless the flow gives them away, sets them,
//!   copies them whole into a register it owns, or one of the above makes
//!   them owned; worked out to a fixed point over the flows of the project
//!   ([`Signatures`]).
//! - **Moves, copies, drops** from liveness over parts: an owned value
//!   given where it is read for the last time is moved, else copied (a
//!   `Dup` before); a part that dies is dropped right after its last use,
//!   or on the edge to a block where it is not live (a block is added
//!   where an edge needs one), or before a block ends the flow.
//! - **Values without counts.** A part known to hold nothing to count on
//!   every path (a constant of no pointers or immortal, `[]`, the `extra`
//!   word of a record made by the flow) is never copied or dropped.
//! - **In place.** `with`, `add`, `set t[k]` and `remove` change their
//!   value in place when it is held once; `once` marks those known to be
//!   (made by the flow and never copied since), the others test the count.
//! - **`together`.** Each branch borrows what the flow holds when it
//!   starts; what a branch makes it drops or yields.

use super::lower::{inst_regs, term_regs_mut};
use super::*;
use crate::typed::Kind;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

// ----- sets of slots -----

/// A set of slots (or registers).
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Bits(Vec<u64>);

impl Bits {
    pub fn new(n: usize) -> Bits {
        Bits(vec![0; n.div_ceil(64)])
    }

    pub fn full(n: usize) -> Bits {
        let mut b = Bits::new(n);
        for i in 0..n {
            b.set(i);
        }
        b
    }

    pub fn get(&self, i: usize) -> bool {
        self.0[i / 64] & (1 << (i % 64)) != 0
    }

    pub fn set(&mut self, i: usize) {
        self.0[i / 64] |= 1 << (i % 64);
    }

    pub fn clear(&mut self, i: usize) {
        self.0[i / 64] &= !(1 << (i % 64));
    }

    pub fn put(&mut self, i: usize, v: bool) {
        if v { self.set(i) } else { self.clear(i) }
    }

    /// Adds `o`; whether it changed.
    pub fn union(&mut self, o: &Bits) -> bool {
        let mut changed = false;
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            let n = *a | *b;
            changed |= n != *a;
            *a = n;
        }
        changed
    }

    /// Keeps what `o` has too; whether it changed.
    pub fn and(&mut self, o: &Bits) -> bool {
        let mut changed = false;
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            let n = *a & *b;
            changed |= n != *a;
            *a = n;
        }
        changed
    }

    pub fn minus(&mut self, o: &Bits) {
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            *a &= !*b;
        }
    }

    pub fn any_in(&self, r: Range<usize>) -> bool {
        r.into_iter().any(|i| self.get(i))
    }

    pub fn all_in(&self, r: Range<usize>) -> bool {
        r.into_iter().all(|i| self.get(i))
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|w| *w == 0)
    }

    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(k, &w)| {
            (0..64)
                .filter(move |b| w & (1 << b) != 0)
                .map(move |b| k * 64 + b)
        })
    }
}

// ----- parts of registers -----

/// The parts ownership follows on their own ([`Part`]), numbered: one per
/// register with pointers, or one per field with pointers and one for the
/// `extra` word of a record kept in place.
pub(super) struct Slots {
    /// Where the slots of each register start, and, last, where the slots
    /// of the last one end.
    base: Vec<u32>,
    /// The field of each slot (as in `of`), so that the parts of a
    /// register are a slice of it ([`Slots::parts`]).
    fields: Vec<u32>,
    /// Whether each register is a record kept in place.
    pub in_place: Vec<bool>,
    /// The part of each slot.
    pub of: Vec<Part>,
}

impl Slots {
    pub fn new(tir: &Tir, layouts: &Layouts) -> Slots {
        let n = tir.regs.len();
        let mut s = Slots {
            base: Vec::with_capacity(n + 1),
            fields: Vec::with_capacity(n),
            in_place: Vec::with_capacity(n),
            of: Vec::with_capacity(n),
        };
        // The parts of each register: none (no pointers), `[WHOLE]`, or
        // field numbers then [`EXTRA`].
        for (r, info) in tir.regs.iter().enumerate() {
            s.base.push(s.of.len() as u32);
            let mut part = |field: u32| {
                s.fields.push(field);
                s.of.push(Part {
                    reg: r as Reg,
                    field,
                });
            };
            let l = layouts.get(info.ty);
            let mut in_place = false;
            if !l.pointers.is_empty() {
                match &l.kind {
                    Kind::Record { body, boxed: false } => {
                        for (k, f) in body.fields.iter().enumerate() {
                            if !layouts.get(f.ty).pointers.is_empty() {
                                part(k as u32);
                            }
                        }
                        if body.extra.is_some() {
                            part(EXTRA);
                        }
                        in_place = true;
                    }
                    _ => part(WHOLE),
                }
            }
            s.in_place.push(in_place);
        }
        s.base.push(s.of.len() as u32);
        s
    }

    /// The parts of register `r`, in the order of its slots.
    pub fn parts(&self, r: Reg) -> &[u32] {
        &self.fields[self.range(r)]
    }

    pub fn len(&self) -> usize {
        self.of.len()
    }

    pub fn counted(&self, r: Reg) -> bool {
        !self.range(r).is_empty()
    }

    /// The slots of register `r`.
    pub fn range(&self, r: Reg) -> Range<usize> {
        self.base[r as usize] as usize..self.base[r as usize + 1] as usize
    }

    /// The slots of part `field` of `r`: all of them for [`WHOLE`], none
    /// for a field without pointers.
    pub fn part(&self, r: Reg, field: u32) -> Range<usize> {
        if field == WHOLE || !self.in_place[r as usize] {
            return self.range(r);
        }
        let b = self.base[r as usize] as usize;
        match self.parts(r).iter().position(|&f| f == field) {
            Some(k) => b + k..b + k + 1,
            None => b..b,
        }
    }
}

// ----- what instructions do -----

/// How an instruction writes its register.
#[derive(Clone, Copy, Debug)]
pub(super) enum Def {
    /// A new value, which the flow owns.
    Made,
    /// A constant ([`konst_kind`]).
    Const(u32),
    /// [`Inst::Record`].
    Record(u32),
    /// [`Inst::With`].
    With { src: Reg, field: u32, val: Reg },
    /// A view of part `field` of `src` (no count changes); `same`: the
    /// bytes are the part's own (a copy, a narrowing, `T` as `T,
    /// optional`, a field of a record in place), so the pass may hand the
    /// value over instead; else a value inside its block (a field of a
    /// boxed record, an item, a table's value).
    View { src: Reg, field: u32, same: bool },
    /// Part `field` of `src`, handed over.
    Moved { src: Reg, field: u32 },
}

/// A short list, kept inline up to `N` items (most instructions read or are
/// given one to three registers), so that working out an instruction's
/// effects allocates nothing most of the time.
#[derive(Clone)]
pub(super) struct Few<T: Copy + Default, const N: usize> {
    len: u32,
    inline: [T; N],
    more: Vec<T>,
}

impl<T: Copy + Default, const N: usize> Default for Few<T, N> {
    fn default() -> Self {
        Few {
            len: 0,
            inline: [T::default(); N],
            more: Vec::new(),
        }
    }
}

impl<T: Copy + Default, const N: usize> Few<T, N> {
    pub fn push(&mut self, x: T) {
        let n = self.len as usize;
        if n < N {
            self.inline[n] = x;
        } else {
            if n == N {
                self.more.extend_from_slice(&self.inline);
            }
            self.more.push(x);
        }
        self.len += 1;
    }
}

impl<T: Copy + Default, const N: usize> Extend<T> for Few<T, N> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, items: I) {
        for x in items {
            self.push(x);
        }
    }
}

impl<T: Copy + Default, const N: usize> std::ops::Deref for Few<T, N> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        let n = self.len as usize;
        if n <= N {
            &self.inline[..n]
        } else {
            &self.more
        }
    }
}

impl<T: Copy + Default + std::fmt::Debug, const N: usize> std::fmt::Debug for Few<T, N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<'a, T: Copy + Default, const N: usize> IntoIterator for &'a Few<T, N> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<T: Copy + Default, const N: usize> IntoIterator for Few<T, N> {
    type Item = T;
    type IntoIter = FewIter<T, N>;
    fn into_iter(self) -> FewIter<T, N> {
        FewIter { few: self, at: 0 }
    }
}

/// The items of a [`Few`], taken.
pub(super) struct FewIter<T: Copy + Default, const N: usize> {
    few: Few<T, N>,
    at: usize,
}

impl<T: Copy + Default, const N: usize> Iterator for FewIter<T, N> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        let x = self.few.get(self.at).copied();
        self.at += 1;
        x
    }
}

/// What an instruction reads, is given, and writes.
#[derive(Default, Debug)]
pub(super) struct Fx {
    /// Parts read (lent to the instruction for its length).
    pub reads: Few<(Reg, u32), 3>,
    /// Registers given to it (each one count of the value; a register may
    /// be given more than once).
    pub gives: Few<Reg, 3>,
    pub def: Option<(Reg, Def)>,
    /// `together`: its branches' registers.
    pub more_defs: Vec<Reg>,
    /// `together`: its number (what its branches read is worked out by
    /// liveness).
    pub together: Option<u32>,
}

/// What a constant is to ownership: `Some(true)` holds nothing to count
/// (no pointer, or an immortal block); `Some(false)` a view of the
/// constant (kept alive by the flow's constants); `None` a new value.
pub(super) fn konst_kind(k: &Konst) -> Option<bool> {
    let pointer_free = |v: &Value| match v {
        Value::Int(_) | Value::Num(_) | Value::Bool(_) | Value::Missing => true,
        Value::Text(t) | Value::Choice(t) => !t.is_shared(),
        _ => false,
    };
    match k {
        Konst::Int(_)
        | Konst::Num(_)
        | Konst::Bool(_)
        | Konst::Missing
        | Konst::Nothing
        | Konst::Option(_)
        | Konst::EmptyList => Some(true),
        Konst::Text(t) => Some(t.is_uncounted()),
        Konst::Dyn(v) => Some(pointer_free(v)),
        Konst::EmptyTable => None,
    }
}

/// Whether an instruction may fail (and so needs an unwind).
pub(super) fn may_fail(i: &Inst) -> bool {
    matches!(
        i,
        Inst::Narrow { .. }
            | Inst::FromDyn { .. }
            | Inst::Int {
                op: IntOp::Add
                    | IntOp::Sub
                    | IntOp::Mul
                    | IntOp::Div
                    | IntOp::Rem
                    | IntOp::Shl
                    | IntOp::Shr
                    | IntOp::Rotl
                    | IntOp::Rotr,
                ..
            }
            | Inst::Num { .. }
            | Inst::Neg { .. }
            | Inst::Kernel { .. }
            | Inst::OptionField { check: true, .. }
            | Inst::Index { .. }
            | Inst::TableSet { .. }
            | Inst::Call { .. }
            | Inst::Ask { .. }
            | Inst::Together { .. }
            | Inst::Tick { .. }
            | Inst::Deep { .. }
            | Inst::Dyn { .. }
    )
}

pub(super) fn effects(tir: &Tir, slots: &Slots, i: &Inst) -> Fx {
    let mut fx = Fx::default();
    let list = |k: u32| tir.lists[k as usize].iter().copied();
    match *i {
        Inst::Const { dst, k } => fx.def = Some((dst, Def::Const(k))),
        Inst::Copy { dst, src } => {
            fx.reads.push((src, WHOLE));
            fx.def = Some((
                dst,
                Def::View {
                    src,
                    field: WHOLE,
                    same: true,
                },
            ));
        }
        Inst::Move { dst, src } => {
            fx.def = Some((dst, Def::Moved { src, field: WHOLE }));
        }
        Inst::Convert { dst, src, how, mv } => match how {
            Conv::Some if mv => fx.def = Some((dst, Def::Moved { src, field: WHOLE })),
            Conv::Some => {
                fx.reads.push((src, WHOLE));
                fx.def = Some((
                    dst,
                    Def::View {
                        src,
                        field: WHOLE,
                        same: true,
                    },
                ));
            }
            Conv::IntToNum => {
                fx.reads.push((src, WHOLE));
                fx.def = Some((dst, Def::Made));
            }
            Conv::Widen => {
                fx.gives.push(src);
                fx.def = Some((dst, Def::Made));
            }
        },
        Inst::Narrow { dst, src, mv, .. } => {
            if mv {
                fx.def = Some((dst, Def::Moved { src, field: WHOLE }));
            } else {
                fx.reads.push((src, WHOLE));
                fx.def = Some((
                    dst,
                    Def::View {
                        src,
                        field: WHOLE,
                        same: true,
                    },
                ));
            }
        }
        Inst::ToDyn { dst, src }
        | Inst::FromDyn { dst, src, .. }
        | Inst::IsMissing { dst, src }
        | Inst::IsOption { dst, src, .. }
        | Inst::Len { dst, src }
        | Inst::Neg { dst, a: src }
        | Inst::Not { dst, a: src } => {
            fx.reads.push((src, WHOLE));
            fx.def = Some((dst, Def::Made));
        }
        Inst::Int { dst, a, b, .. }
        | Inst::Num { dst, a, b, .. }
        | Inst::ICmp { dst, a, b, .. }
        | Inst::NCmp { dst, a, b, .. }
        | Inst::Eq { dst, a, b, .. } => {
            fx.reads.push((a, WHOLE));
            fx.reads.push((b, WHOLE));
            fx.def = Some((dst, Def::Made));
        }
        // `add b to buf`, `set <kind> at i of buf to n` (spec/typed.md
        // §6.77), `set item i of xs to v` (§6.85): `buf` or `xs` given, as
        // `add` gives its list, so that it is changed in place when held
        // once.
        Inst::Kernel {
            f: KFn::BytesConcat | KFn::SetIntAt(_) | KFn::SetItem,
            dst,
            args,
        } => {
            let mut a = list(args);
            fx.gives.extend(a.next());
            fx.reads.extend(a.map(|r| (r, WHOLE)));
            fx.def = Some((dst, Def::Made));
        }
        Inst::Kernel { dst, args, .. } => {
            fx.reads.extend(list(args).map(|r| (r, WHOLE)));
            fx.def = Some((dst, Def::Made));
        }
        Inst::Record { dst, rec } => {
            fx.gives
                .extend(tir.records[rec as usize].values.iter().flatten().copied());
            fx.def = Some((dst, Def::Record(rec)));
        }
        Inst::Field { dst, src, field } => {
            if slots.in_place[src as usize] {
                fx.reads.push((src, field));
                fx.def = Some((
                    dst,
                    Def::View {
                        src,
                        field,
                        same: true,
                    },
                ));
            } else {
                fx.reads.push((src, WHOLE));
                fx.def = Some((
                    dst,
                    Def::View {
                        src,
                        field: WHOLE,
                        same: false,
                    },
                ));
            }
        }
        Inst::Take { dst, src, field } => fx.def = Some((dst, Def::Moved { src, field })),
        // Made after the pass: a copy of the field, owned (a `Field` then
        // a `Dup`, as far as counts go).
        Inst::Lift { dst, src, .. } => {
            fx.reads.push((src, WHOLE));
            fx.def = Some((dst, Def::Made));
        }
        Inst::OptionField { dst, src, .. } => {
            fx.reads.push((src, WHOLE));
            fx.def = Some((
                dst,
                Def::View {
                    src,
                    field: WHOLE,
                    same: false,
                },
            ));
        }
        Inst::With {
            dst,
            src,
            field,
            val,
            ..
        } => {
            fx.gives.push(src);
            fx.gives.push(val);
            fx.def = Some((dst, Def::With { src, field, val }));
        }
        Inst::List { dst, items } => {
            fx.gives.extend(list(items));
            fx.def = Some((dst, Def::Made));
        }
        Inst::Index { dst, list: l, at } | Inst::ItemAt { dst, list: l, at } => {
            fx.reads.push((l, WHOLE));
            fx.reads.push((at, WHOLE));
            fx.def = Some((
                dst,
                Def::View {
                    src: l,
                    field: WHOLE,
                    same: false,
                },
            ));
        }
        Inst::Push { list: l, val, .. } => {
            fx.gives.push(l);
            fx.gives.push(val);
            fx.def = Some((l, Def::Made));
        }
        // Changes the list in place, as `add` does.
        Inst::Reserve {
            list: l, lo, hi, ..
        } => {
            fx.reads.push((lo, WHOLE));
            fx.reads.push((hi, WHOLE));
            fx.gives.push(l);
            fx.def = Some((l, Def::Made));
        }
        Inst::TableGet { dst, table, key } => {
            fx.reads.push((table, WHOLE));
            fx.reads.push((key, WHOLE));
            fx.def = Some((
                dst,
                Def::View {
                    src: table,
                    field: WHOLE,
                    same: false,
                },
            ));
        }
        Inst::TableHas { dst, table, key } => {
            fx.reads.push((table, WHOLE));
            fx.reads.push((key, WHOLE));
            fx.def = Some((dst, Def::Made));
        }
        Inst::TableSet {
            table, key, val, ..
        } => {
            fx.gives.push(table);
            fx.reads.push((key, WHOLE));
            fx.gives.push(val);
            fx.def = Some((table, Def::Made));
        }
        Inst::TableRemove { table, key, .. } => {
            fx.gives.push(table);
            fx.reads.push((key, WHOLE));
            fx.def = Some((table, Def::Made));
        }
        Inst::Call { dst, call } => {
            let c = &tir.calls[call as usize];
            for (k, &a) in c.args.iter().enumerate() {
                if c.owned.get(k) == Some(&true) {
                    fx.gives.push(a);
                } else {
                    fx.reads.push((a, WHOLE));
                }
            }
            fx.def = Some((dst, Def::Made));
        }
        Inst::Ask { dst, ask } => {
            fx.reads.extend(
                tir.asks[ask as usize]
                    .about
                    .iter()
                    .map(|(_, r)| (*r, WHOLE)),
            );
            fx.def = Some((dst, Def::Made));
        }
        Inst::Together { t } => {
            fx.together = Some(t);
            fx.more_defs
                .extend(tir.togethers[t as usize].iter().map(|(r, _)| *r));
        }
        Inst::Tick { counter, .. } => fx.reads.push((counter, WHOLE)),
        Inst::Dyn { op, dst, args } => {
            let a: Vec<Reg> = list(args).collect();
            match op {
                DynOp::Push(_) => {
                    fx.gives.push(dst);
                    fx.gives.extend(a);
                }
                DynOp::SetEntry(_) => {
                    fx.gives.push(dst);
                    if let [k, v] = a[..] {
                        fx.reads.push((k, WHOLE));
                        fx.gives.push(v);
                    }
                }
                DynOp::Input(_) => fx.gives.push(dst),
                DynOp::Remove(_) => {
                    fx.gives.push(dst);
                    fx.reads.extend(a.iter().map(|&r| (r, WHOLE)));
                }
                DynOp::With(_) | DynOp::Record(_) | DynOp::List => fx.gives.extend(a),
                _ => fx.reads.extend(a.iter().map(|&r| (r, WHOLE))),
            }
            fx.def = Some((dst, Def::Made));
        }
        Inst::Dup { .. } | Inst::Drop { .. } | Inst::DropField { .. } | Inst::Deep { .. } => {}
    }
    fx
}

/// What a terminator reads and is given, and where it may go.
#[derive(Default, Debug, Clone)]
pub(super) struct TermFx {
    pub reads: Few<Reg, 1>,
    pub gives: Option<Reg>,
    pub succs: Few<BlockId, 2>,
}

pub(super) fn term_effects(tir: &Tir, t: &Term) -> TermFx {
    let mut fx = TermFx::default();
    match *t {
        Term::Jmp(b) => fx.succs.push(b),
        Term::Br { cond, t, f } => {
            fx.reads.push(cond);
            fx.succs.extend([t, f]);
        }
        Term::Switch { src, table } => {
            fx.reads.push(src);
            let s = &tir.switches[table as usize];
            for (_, b) in s.cases.iter() {
                if !fx.succs.contains(b) {
                    fx.succs.push(*b);
                }
            }
            if !fx.succs.contains(&s.default) {
                fx.succs.push(s.default);
            }
        }
        Term::Ret { src } | Term::Yield { src } | Term::Stop { src } | Term::NoMatch { src } => {
            fx.gives = Some(src)
        }
        Term::Fail { .. } => {}
    }
    fx
}

// ----- regions: the flow, and each branch of `together` -----

pub(super) struct Regions {
    /// The region of each block: 0 is the flow's; each branch of each
    /// `together` is one more.
    pub of_block: Vec<u32>,
    /// The block each region starts with.
    pub entry: Vec<BlockId>,
    /// The region that writes each register (inputs: the flow's).
    pub of_reg: Vec<u32>,
    /// For each `together`, each branch's region.
    pub branches: Vec<Vec<u32>>,
}

impl Regions {
    pub fn new(tir: &Tir) -> Result<Regions, String> {
        let n = tir.blocks.len();
        let mut g = Regions {
            of_block: vec![u32::MAX; n],
            entry: vec![],
            of_reg: vec![u32::MAX; tir.regs.len()],
            branches: vec![vec![]; tir.togethers.len()],
        };
        let mut todo = vec![0 as BlockId];
        while let Some(entry) = todo.pop() {
            let region = g.entry.len() as u32;
            g.entry.push(entry);
            let mut stack = vec![entry];
            while let Some(b) = stack.pop() {
                let have = g.of_block[b as usize];
                if have == region {
                    continue;
                }
                if have != u32::MAX {
                    return Err(format!("block {b} is in two regions"));
                }
                g.of_block[b as usize] = region;
                let block = &tir.blocks[b as usize];
                for i in &block.code {
                    if let Inst::Together { t } = i {
                        for &(_, e) in tir.togethers[*t as usize].iter() {
                            g.branches[*t as usize].push(u32::MAX);
                            todo.push(e);
                        }
                    }
                }
                stack.extend(term_effects(tir, &block.end).succs);
            }
        }
        // The region of each branch, by its entry.
        for (t, s) in tir.togethers.iter().enumerate() {
            g.branches[t] = s.iter().map(|&(_, e)| g.of_block[e as usize]).collect();
        }
        for &r in &tir.inputs {
            g.of_reg[r as usize] = 0;
        }
        for (b, block) in tir.blocks.iter().enumerate() {
            let region = g.of_block[b];
            if region == u32::MAX {
                continue;
            }
            for i in &block.code {
                let mut def = |d: Reg| {
                    let have = &mut g.of_reg[d as usize];
                    if *have != u32::MAX && *have != region {
                        return Err(format!(
                            "register {d} is written by two branches of `together` (or one and the flow)"
                        ));
                    }
                    *have = region;
                    Ok(())
                };
                let mut c = *i;
                if let Some(d) = lower_dst(&mut c) {
                    def(d)?;
                }
                match *i {
                    Inst::Push { list, .. } | Inst::Reserve { list, .. } => def(list)?,
                    Inst::TableSet { table, .. } | Inst::TableRemove { table, .. } => def(table)?,
                    Inst::Together { t } => {
                        for &(r, _) in tir.togethers[t as usize].iter() {
                            def(r)?;
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(g)
    }

    /// Whether region `region` owns what `r` holds (writes it).
    pub fn owns(&self, region: u32, r: Reg) -> bool {
        match self.of_reg[r as usize] {
            u32::MAX => region == 0,
            g => g == region,
        }
    }
}

/// The register an instruction writes, if any ([`super::lower`]'s view).
fn lower_dst(i: &mut Inst) -> Option<Reg> {
    let mut first = None;
    inst_regs(i, &mut |r| {
        first.get_or_insert(*r);
    });
    match i {
        Inst::Push { .. }
        | Inst::Reserve { .. }
        | Inst::TableSet { .. }
        | Inst::TableRemove { .. }
        | Inst::Together { .. }
        | Inst::Tick { .. }
        | Inst::Dup { .. }
        | Inst::Drop { .. }
        | Inst::DropField { .. } => None,
        _ => first,
    }
}

// ----- signatures -----

/// Whether each flow of a project takes each of its inputs (owned) or
/// borrows it (spec/typed.md §4.2), by module and declaration.
#[derive(Clone, Debug, Default)]
pub struct Signatures {
    pub owned: HashMap<(usize, usize), Box<[bool]>>,
}

impl Signatures {
    fn of(&self, module: usize, decl: usize, n: usize) -> Box<[bool]> {
        self.owned
            .get(&(module, decl))
            .cloned()
            .unwrap_or_else(|| vec![false; n].into())
    }
}

/// Makes ownership explicit in the TIR of every flow of a project: borrow
/// inference to a fixed point, then the pass on each flow. Gives the
/// signatures found.
pub(super) fn own_all(tirs: &mut [Tir], layouts: &Layouts) -> Signatures {
    let shared = super::SharedLayouts(layouts);
    super::par_each(tirs, |_, t| rename(t, shared.get()));
    // Every input borrowed at first; a flow is looked at again when an
    // input of a flow it runs becomes owned (inputs only ever become
    // owned, so this ends).
    let mut sigs = Signatures::default();
    let mut by_decl = HashMap::new();
    for (k, t) in tirs.iter().enumerate() {
        sigs.owned
            .insert((t.module, t.decl), vec![false; t.inputs.len()].into());
        by_decl.insert((t.module, t.decl), k);
    }
    let mut callers: Vec<Vec<usize>> = vec![vec![]; tirs.len()];
    for (k, t) in tirs.iter().enumerate() {
        for c in &t.calls {
            if let Some(&g) = by_decl.get(&(c.module, c.decl))
                && !callers[g].contains(&k)
            {
                callers[g].push(k);
            }
        }
    }
    // In rounds: the flows queued are looked at (on threads) with what is
    // known of the others, then those that run one whose inputs changed
    // are queued again.
    let mut queued = vec![true; tirs.len()];
    let found: Vec<std::sync::Mutex<Option<Box<[bool]>>>> =
        tirs.iter().map(|_| std::sync::Mutex::new(None)).collect();
    // The slots and regions of each flow, which the rounds do not change:
    // made once.
    let made: Vec<std::sync::Mutex<Option<(Slots, Regions)>>> =
        tirs.iter().map(|_| std::sync::Mutex::new(None)).collect();
    while queued.iter().any(|q| *q) {
        {
            let sigs = &sigs;
            // Only the flows queued: a small round runs on this thread.
            let mut round: Vec<(usize, &mut Tir)> = tirs
                .iter_mut()
                .enumerate()
                .filter(|(k, _)| queued[*k])
                .collect();
            super::par_each(&mut round, |_, (k, t)| {
                let k = *k;
                set_call_modes(t, sigs);
                let mut cell = made[k].lock().unwrap_or_else(|e| e.into_inner());
                let (slots, regions) = cell.get_or_insert_with(|| {
                    let slots = Slots::new(t, shared.get());
                    let regions =
                        Regions::new(t).unwrap_or_else(|e| panic!("flow `{}`: {e}", t.name));
                    (slots, regions)
                });
                let an = An::modes(t, slots, regions, None);
                let new: Box<[bool]> = t.inputs.iter().map(|&r| an.owned[r as usize]).collect();
                *found[k].lock().unwrap_or_else(|e| e.into_inner()) = Some(new);
            });
        }
        let mut next = vec![false; tirs.len()];
        for k in 0..tirs.len() {
            if !queued[k] {
                continue;
            }
            let new = found[k]
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .expect("looked at");
            let key = (tirs[k].module, tirs[k].decl);
            if sigs.owned.get(&key) != Some(&new) {
                sigs.owned.insert(key, new);
                for &c in &callers[k] {
                    next[c] = true;
                }
            }
        }
        queued = next;
    }
    super::par_each(tirs, |k, t| {
        set_call_modes(t, &sigs);
        let own = sigs.of(t.module, t.decl, t.inputs.len());
        let kept = made[k].lock().unwrap_or_else(|e| e.into_inner()).take();
        own_flow(t, shared.get(), &own, kept);
        super::lift::lift(t, shared.get());
    });
    sigs
}

fn set_call_modes(t: &mut Tir, sigs: &Signatures) {
    for c in &mut t.calls {
        c.owned = sigs.of(c.module, c.decl, c.args.len());
    }
}

/// Registers an instruction reads and also writes, as a new temporary
/// and a copy after it, so that the value read can be dropped between the
/// two (undone where nothing was put there, [`fold`]).
fn rename(tir: &mut Tir, layouts: &Layouts) {
    let slots = Slots::new(tir, layouts);
    let mut new_regs = vec![];
    let first = tir.regs.len();
    tir.renamed_from = first as u32;
    for b in 0..tir.blocks.len() {
        let code = std::mem::take(&mut tir.blocks[b].code);
        let mut out = Vec::with_capacity(code.len());
        for i in code {
            if let Inst::Copy { dst, src } = i
                && dst == src
            {
                continue;
            }
            let fx = effects(tir, &slots, &i);
            let renamed = match fx.def {
                Some((d, _)) if slots.counted(d) && !fx.gives.contains(&d) => {
                    let read = fx.reads.iter().any(|&(r, _)| r == d)
                        || matches!(fx.def, Some((_, Def::Moved { src, .. })) if src == d);
                    read.then_some(d)
                }
                _ => None,
            };
            match renamed {
                Some(d) => {
                    let tmp = (first + new_regs.len()) as Reg;
                    new_regs.push(tir.regs[d as usize].ty);
                    let mut i = i;
                    set_dst(&mut i, tmp);
                    out.push(i);
                    out.push(Inst::Copy { dst: d, src: tmp });
                }
                None => out.push(i),
            }
        }
        tir.blocks[b].code = out;
    }
    for ty in new_regs {
        let at = tir.frame;
        tir.frame += (layouts.get(ty).size as u32).div_ceil(8) * 8;
        tir.regs.push(RegInfo {
            ty,
            at,
            role: Role::Temp,
            name: None,
            own: Own::Bytes,
        });
    }
}

fn set_dst(i: &mut Inst, to: Reg) {
    let mut first = true;
    inst_regs(i, &mut |r| {
        if first {
            *r = to;
            first = false;
        }
    });
}

// ----- the analyses of one flow -----

/// The analyses of one flow's TIR before ownership is made explicit.
struct An<'t> {
    tir: &'t Tir,
    slots: &'t Slots,
    regions: &'t Regions,
    fx: Vec<Vec<Fx>>,
    tfx: Vec<TermFx>,
    /// The mode of each register (meaningful for registers with
    /// pointers): owned or borrowed.
    owned: Vec<bool>,
    /// For each borrowed register, the owned slots it is a view of.
    roots: Vec<Bits>,
    /// For each `together`, the registers of the flow its branches read.
    tog_reads: Vec<Vec<Reg>>,
    /// Liveness of slots at the start and end of each block.
    ins: Vec<Bits>,
    outs: Vec<Bits>,
}

impl<'t> An<'t> {
    fn new(tir: &'t Tir, slots: &'t Slots, regions: &'t Regions) -> An<'t> {
        let fx = tir
            .blocks
            .iter()
            .map(|b| b.code.iter().map(|i| effects(tir, slots, i)).collect())
            .collect();
        let tfx = tir
            .blocks
            .iter()
            .map(|b| term_effects(tir, &b.end))
            .collect();
        let n = slots.len();
        An {
            tir,
            slots,
            regions,
            fx,
            tfx,
            owned: vec![false; tir.regs.len()],
            roots: vec![Bits::new(n); tir.regs.len()],
            tog_reads: vec![vec![]; tir.togethers.len()],
            ins: vec![Bits::new(n); tir.blocks.len()],
            outs: vec![Bits::new(n); tir.blocks.len()],
        }
    }

    /// The modes of the registers: owned where a value is made into them
    /// or they are given away; borrowed otherwise, unless a view would
    /// outlive what it is a view of. `inputs`: the modes of the inputs, or
    /// `None` to infer them.
    fn modes(
        tir: &'t Tir,
        slots: &'t Slots,
        regions: &'t Regions,
        inputs: Option<&[bool]>,
    ) -> An<'t> {
        let mut an = An::new(tir, slots, regions);
        for b in 0..tir.blocks.len() {
            if regions.of_block[b] == u32::MAX {
                continue;
            }
            for fx in &an.fx[b] {
                for &g in &fx.gives {
                    an.owned[g as usize] = true;
                }
                match fx.def {
                    Some((_, Def::View { .. })) => {}
                    Some((d, Def::Const(k))) => {
                        if konst_kind(&tir.consts[k as usize]).is_none() {
                            an.owned[d as usize] = true;
                        }
                    }
                    Some((d, _)) => an.owned[d as usize] = true,
                    None => {}
                }
                for &d in &fx.more_defs {
                    an.owned[d as usize] = true;
                }
            }
            if let Some(g) = an.tfx[b].gives {
                an.owned[g as usize] = true;
            }
        }
        match inputs {
            Some(inputs) => {
                for (k, &r) in tir.inputs.iter().enumerate() {
                    an.owned[r as usize] |= inputs[k];
                }
            }
            // An input whose whole value is copied into a register the
            // flow owns (`set now to w`, then `now` given away or changed)
            // is taken, not borrowed: the copy is then a move where the
            // input is not read again, and a caller done with its value
            // hands it over instead of the flow copying it (spec/typed.md
            // §6.13).
            None => loop {
                let mut more = false;
                for b in 0..tir.blocks.len() {
                    if regions.of_block[b] == u32::MAX {
                        continue;
                    }
                    for fx in &an.fx[b] {
                        if let Some((
                            d,
                            Def::View {
                                src,
                                field: WHOLE,
                                same: true,
                            },
                        )) = fx.def
                            && an.owned[d as usize]
                            && !an.owned[src as usize]
                            && tir.inputs.contains(&src)
                        {
                            an.owned[src as usize] = true;
                            more = true;
                        }
                    }
                }
                if !more {
                    break;
                }
            },
        }
        for (r, o) in an.owned.iter_mut().enumerate() {
            if !slots.counted(r as Reg) {
                *o = false;
            }
        }
        loop {
            an.roots();
            an.liveness();
            let demote = an.views_outliving();
            if demote.is_empty() {
                break;
            }
            for d in demote {
                an.owned[d as usize] = true;
            }
        }
        an
    }

    fn borrowed(&self, r: Reg) -> bool {
        self.slots.counted(r) && !self.owned[r as usize]
    }

    /// The roots of each borrowed register, to a fixed point.
    fn roots(&mut self) {
        let n = self.slots.len();
        for r in self.roots.iter_mut() {
            *r = Bits::new(n);
        }
        loop {
            let mut changed = false;
            for b in 0..self.fx.len() {
                for k in 0..self.fx[b].len() {
                    let Some((d, Def::View { src, field, .. })) = self.fx[b][k].def else {
                        continue;
                    };
                    if !self.borrowed(d) || !self.slots.counted(src) {
                        continue;
                    }
                    let add = if self.owned[src as usize] {
                        let mut a = Bits::new(n);
                        for s in self.slots.part(src, field) {
                            a.set(s);
                        }
                        a
                    } else {
                        self.roots[src as usize].clone()
                    };
                    changed |= self.roots[d as usize].union(&add);
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// Adds the slots of register `r` (part `field`) to `out`, with the
    /// roots of a borrowed register.
    fn use_part(&self, r: Reg, field: u32, out: &mut Bits) {
        if !self.slots.counted(r) {
            return;
        }
        for s in self.slots.part(r, field) {
            out.set(s);
        }
        if !self.owned[r as usize] {
            out.union(&self.roots[r as usize]);
        }
    }

    fn uses(&self, fx: &Fx, out: &mut Bits) {
        for &(r, f) in &fx.reads {
            self.use_part(r, f, out);
        }
        for &r in &fx.gives {
            self.use_part(r, WHOLE, out);
        }
        if let Some((_, Def::Moved { src, field })) = fx.def {
            self.use_part(src, field, out);
        }
        if let Some(t) = fx.together {
            for &r in &self.tog_reads[t as usize] {
                self.use_part(r, WHOLE, out);
            }
        }
    }

    fn defs(&self, fx: &Fx, out: &mut Bits) {
        if let Some((d, _)) = fx.def {
            for s in self.slots.range(d) {
                out.set(s);
            }
        }
        for &d in &fx.more_defs {
            for s in self.slots.range(d) {
                out.set(s);
            }
        }
    }

    fn term_uses(&self, b: usize, out: &mut Bits) {
        let t = &self.tfx[b];
        for &r in &t.reads {
            self.use_part(r, WHOLE, out);
        }
        if let Some(r) = t.gives {
            self.use_part(r, WHOLE, out);
        }
    }

    /// Liveness of slots, with what the branches of `together` read.
    fn liveness(&mut self) {
        let n = self.slots.len();
        let nb = self.tir.blocks.len();
        loop {
            // What each block reads before it sets it, and what it sets.
            let mut gen_kill = Vec::with_capacity(nb);
            for b in 0..nb {
                let mut used = Bits::new(n);
                self.term_uses(b, &mut used);
                let mut set = Bits::new(n);
                let mut d = Bits::new(n);
                for fx in self.fx[b].iter().rev() {
                    d.0.iter_mut().for_each(|w| *w = 0);
                    self.defs(fx, &mut d);
                    used.minus(&d);
                    set.union(&d);
                    self.uses(fx, &mut used);
                }
                gen_kill.push((used, set));
            }
            let mut changed = true;
            while changed {
                changed = false;
                for b in (0..nb).rev() {
                    let mut out = Bits::new(n);
                    for &s in &self.tfx[b].succs {
                        out.union(&self.ins[s as usize]);
                    }
                    let (used, set) = &gen_kill[b];
                    let mut live = out.clone();
                    live.minus(set);
                    live.union(used);
                    if live != self.ins[b] {
                        self.ins[b] = live;
                        changed = true;
                    }
                    self.outs[b] = out;
                }
            }
            // What each `together`'s branches read of the flow.
            let mut again = false;
            for (t, branches) in self.tir.togethers.iter().enumerate() {
                let mut regs = vec![];
                for (k, &(_, e)) in branches.iter().enumerate() {
                    let region = self.regions.branches[t][k];
                    for s in self.ins[e as usize].iter() {
                        let r = self.slots.of[s].reg;
                        if !self.regions.owns(region, r) && !regs.contains(&r) {
                            regs.push(r);
                        }
                    }
                }
                regs.sort();
                if regs != self.tog_reads[t] {
                    self.tog_reads[t] = regs;
                    again = true;
                }
            }
            if !again {
                break;
            }
        }
    }

    /// Liveness before each instruction of block `b`, and before its
    /// terminator (the last).
    fn walk(&self, b: usize) -> Vec<Bits> {
        let n = self.slots.len();
        let code = &self.fx[b];
        let mut out = vec![Bits::new(n); code.len() + 1];
        let mut live = self.outs[b].clone();
        self.term_uses(b, &mut live);
        out[code.len()] = live.clone();
        for (k, fx) in code.iter().enumerate().rev() {
            let mut d = Bits::new(n);
            self.defs(fx, &mut d);
            live.minus(&d);
            self.uses(fx, &mut live);
            out[k] = live.clone();
        }
        out
    }

    /// Borrowed registers still live where one of their roots is set
    /// again (and so would be a view of a value dropped or changed).
    fn views_outliving(&self) -> Vec<Reg> {
        let viewers: Vec<Reg> = (0..self.tir.regs.len() as Reg)
            .filter(|&r| self.borrowed(r) && !self.roots[r as usize].is_empty())
            .collect();
        let mut out = vec![];
        if viewers.is_empty() {
            return out;
        }
        // Only blocks that set a root matter.
        let mut roots = Bits::new(self.tir.regs.len());
        for &v in &viewers {
            for k in self.roots[v as usize].iter() {
                roots.set(self.slots.of[k].reg as usize);
            }
        }
        let sets_root = |fx: &Fx| {
            fx.def.iter().any(|(d, _)| roots.get(*d as usize))
                || fx.more_defs.iter().any(|d| roots.get(*d as usize))
        };
        for b in 0..self.tir.blocks.len() {
            if self.regions.of_block[b] == u32::MAX || !self.fx[b].iter().any(sets_root) {
                continue;
            }
            let lives = self.walk(b);
            for (k, fx) in self.fx[b].iter().enumerate() {
                if !sets_root(fx) {
                    continue;
                }
                let mut defs: Vec<Reg> = fx.def.iter().map(|(d, _)| *d).collect();
                defs.extend(&fx.more_defs);
                for d in defs {
                    if !self.slots.counted(d) || !self.owned[d as usize] {
                        continue;
                    }
                    let given = fx.gives.contains(&d);
                    let live = if given { &lives[k + 1] } else { &lives[k] };
                    for &v in &viewers {
                        if out.contains(&v) {
                            continue;
                        }
                        if self.roots[v as usize].any_in(self.slots.range(d))
                            && live.any_in(self.slots.range(v))
                        {
                            out.push(v);
                        }
                    }
                }
            }
        }
        out
    }

    // ----- slots known to hold nothing to count -----

    /// The zero bits after an instruction, from those before it.
    fn zero_step(&self, fx: &Fx, z: &mut Bits) {
        let s = self.slots;
        let all = |z: &Bits, r: Reg| z.all_in(s.range(r));
        if let Some((d, def)) = fx.def {
            let dst = s.range(d);
            match def {
                Def::Made => dst.for_each(|k| z.clear(k)),
                Def::Const(k) => {
                    let v = konst_kind(&self.tir.consts[k as usize]) == Some(true);
                    dst.for_each(|k| z.put(k, v));
                }
                Def::View { src, field, .. } | Def::Moved { src, field } => {
                    let from = s.part(src, field);
                    if from.len() == dst.len()
                        && self.tir.ty(src) == self.tir.ty(d)
                        && field == WHOLE
                    {
                        let v: Vec<bool> = from.map(|k| z.get(k)).collect();
                        for (k, v) in dst.zip(v) {
                            z.put(k, v);
                        }
                    } else {
                        let v = z.all_in(from);
                        dst.for_each(|k| z.put(k, v));
                    }
                }
                Def::Record(rec) => {
                    if s.in_place[d as usize] {
                        let info = &self.tir.records[rec as usize];
                        let v: Vec<bool> = s
                            .parts(d)
                            .iter()
                            .map(|&f| match f {
                                EXTRA => true,
                                f => match info.values[f as usize] {
                                    Some(r) => all(z, r),
                                    None => true,
                                },
                            })
                            .collect();
                        for (k, v) in dst.zip(v) {
                            z.put(k, v);
                        }
                    } else {
                        dst.for_each(|k| z.clear(k));
                    }
                }
                Def::With { src, field, val } => {
                    if s.in_place[d as usize] {
                        let vz = all(z, val);
                        let v: Vec<bool> = s
                            .range(src)
                            .zip(s.parts(d).iter())
                            .map(|(k, &f)| if f == field { vz } else { z.get(k) })
                            .collect();
                        for (k, v) in dst.zip(v) {
                            z.put(k, v);
                        }
                    } else {
                        dst.for_each(|k| z.clear(k));
                    }
                }
            }
        }
        for &d in &fx.more_defs {
            s.range(d).for_each(|k| z.clear(k));
        }
    }

    /// The zero bits at the start of each block (a must-analysis: a slot
    /// is zero only if it is on every path).
    fn zeros(&self) -> Vec<Bits> {
        let n = self.slots.len();
        let nb = self.tir.blocks.len();
        let mut zin: Vec<Option<Bits>> = vec![None; nb];
        let mut z0 = Bits::full(n);
        for &r in &self.tir.inputs {
            self.slots.range(r).for_each(|k| z0.clear(k));
        }
        zin[0] = Some(z0);
        let mut todo = vec![0usize];
        let mut seen_entry: HashSet<usize> = HashSet::new();
        while let Some(b) = todo.pop() {
            let Some(mut z) = zin[b].clone() else {
                continue;
            };
            for fx in &self.fx[b] {
                if let Some(t) = fx.together {
                    // Each branch starts with what the flow has now; what
                    // the branch writes starts zero.
                    for (k, &(_, e)) in self.tir.togethers[t as usize].iter().enumerate() {
                        let region = self.regions.branches[t as usize][k];
                        let mut bz = z.clone();
                        for (r, _) in self.tir.regs.iter().enumerate() {
                            if self.regions.of_reg[r] == region {
                                self.slots.range(r as Reg).for_each(|s| bz.set(s));
                            }
                        }
                        let e = e as usize;
                        let changed = match &mut zin[e] {
                            Some(have) => have.and(&bz),
                            slot @ None => {
                                *slot = Some(bz);
                                true
                            }
                        };
                        if changed || seen_entry.insert(e) {
                            todo.push(e);
                        }
                    }
                }
                self.zero_step(fx, &mut z);
            }
            for &s in &self.tfx[b].succs {
                let s = s as usize;
                let changed = match &mut zin[s] {
                    Some(have) => have.and(&z),
                    slot @ None => {
                        *slot = Some(z.clone());
                        true
                    }
                };
                if changed {
                    todo.push(s);
                }
            }
        }
        zin.into_iter()
            .map(|z| z.unwrap_or_else(|| Bits::full(n)))
            .collect()
    }
}

// ----- the pass -----

/// What the pass decided for one flow, for counts.
#[derive(Clone, Debug, Default)]
pub struct OwnCounts {
    pub flows: usize,
    /// After the pass: copies ([`Inst::Dup`]), drops ([`Inst::Drop`],
    /// [`Inst::DropField`]), moves (`Move`, `Take`, conversions with
    /// `mv`), instructions that change a value known to be held once, and
    /// those that test it.
    pub dups: usize,
    pub drops: usize,
    pub drop_fields: usize,
    pub moves: usize,
    pub once: usize,
    pub tested: usize,
    /// Blocks added for drops on an edge.
    pub edge_blocks: usize,
    /// Inputs borrowed and owned.
    pub borrowed_inputs: usize,
    pub owned_inputs: usize,
    /// Registers with pointers: borrowed and owned.
    pub borrowed_regs: usize,
    pub owned_regs: usize,
    /// A naive scheme, for comparison: a copy on every read of a register
    /// with pointers (each operand), a drop of every value with pointers a
    /// register is given (each write, and each input).
    pub naive_dups: usize,
    pub naive_drops: usize,
}

impl OwnCounts {
    pub fn add(&mut self, o: &OwnCounts) {
        self.flows += o.flows;
        self.dups += o.dups;
        self.drops += o.drops;
        self.drop_fields += o.drop_fields;
        self.moves += o.moves;
        self.once += o.once;
        self.tested += o.tested;
        self.edge_blocks += o.edge_blocks;
        self.borrowed_inputs += o.borrowed_inputs;
        self.owned_inputs += o.owned_inputs;
        self.borrowed_regs += o.borrowed_regs;
        self.owned_regs += o.owned_regs;
        self.naive_dups += o.naive_dups;
        self.naive_drops += o.naive_drops;
    }
}

/// The naive counts of a flow's TIR before the pass ([`OwnCounts`]).
fn naive(tir: &Tir, slots: &Slots) -> (usize, usize) {
    let (mut dups, mut drops) = (0, 0);
    for b in &tir.blocks {
        for i in &b.code {
            let fx = effects(tir, slots, i);
            dups += fx.reads.iter().filter(|(r, _)| slots.counted(*r)).count();
            dups += fx.gives.iter().filter(|r| slots.counted(**r)).count();
            if let Some(t) = fx.together {
                dups += tir.togethers[t as usize].len();
            }
            if let Some((d, _)) = fx.def
                && slots.counted(d)
            {
                drops += 1;
            }
            drops += fx.more_defs.iter().filter(|r| slots.counted(**r)).count();
        }
        let t = term_effects(tir, &b.end);
        dups += t.reads.iter().filter(|r| slots.counted(**r)).count();
        dups += t.gives.iter().filter(|r| slots.counted(**r)).count();
    }
    drops += tir.inputs.iter().filter(|r| slots.counted(**r)).count();
    (dups, drops)
}

/// The pass on one flow, its inputs' modes given (`inputs`).
fn own_flow(tir: &mut Tir, layouts: &Layouts, inputs: &[bool], made: Option<(Slots, Regions)>) {
    let (slots, regions) = made.unwrap_or_else(|| {
        let slots = Slots::new(tir, layouts);
        let regions = Regions::new(tir).unwrap_or_else(|e| panic!("flow `{}`: {e}", tir.name));
        (slots, regions)
    });
    let (naive_dups, naive_drops) = naive(tir, &slots);
    let an = An::modes(tir, &slots, &regions, Some(inputs));
    let zin = an.zeros();
    let plan = Plan::new(&an, &zin);
    let owned = an.owned.clone();
    let together_reads = an.tog_reads.iter().map(|r| r.clone().into()).collect();
    drop(an);
    plan.apply(tir);
    tir.together_reads = together_reads;
    for (r, info) in tir.regs.iter_mut().enumerate() {
        info.own = if !slots.counted(r as Reg) {
            Own::Bytes
        } else if owned[r] {
            Own::Owned
        } else {
            Own::Borrowed
        };
    }
    tir.owned = true;
    once_flags(tir, &slots, layouts);
    fold(tir, layouts);
    tir.naive = (naive_dups, naive_drops);
}

/// The new code of each block, made by [`Plan::new`].
struct Plan {
    code: Vec<Vec<Inst>>,
    unwind: Vec<Vec<Vec<Part>>>,
    /// Drops on edges: (from, to, parts).
    edges: Vec<(usize, BlockId, Vec<Inst>)>,
    /// Drops at the start of the flow (inputs it takes and never uses).
    entry: Vec<Inst>,
}

impl Plan {
    fn new(an: &An, zin: &[Bits]) -> Plan {
        let tir = an.tir;
        let s = an.slots;
        let nb = tir.blocks.len();
        let mut plan = Plan {
            code: vec![vec![]; nb],
            unwind: vec![vec![]; nb],
            edges: vec![],
            entry: vec![],
        };
        // What the flow holds: owned registers of the region.
        let held_in = |region: u32, k: usize| {
            let r = s.of[k].reg;
            an.owned[r as usize] && an.regions.owns(region, r)
        };
        // Inputs taken and never read.
        {
            let mut d = vec![];
            for &r in &tir.inputs {
                if an.owned[r as usize] {
                    for k in s.range(r) {
                        if !an.ins[0].get(k) {
                            d.push(k);
                        }
                    }
                }
            }
            plan.entry = drops_of(s, &d, &Bits::new(s.len()));
        }
        for b in 0..nb {
            let region = an.regions.of_block[b];
            if region == u32::MAX {
                continue;
            }
            let lives = an.walk(b);
            let mut z = zin[b].clone();
            let block = &tir.blocks[b];
            let mut out: Vec<Inst> = vec![];
            let mut unw: Vec<Vec<Part>> = vec![];
            let push = |out: &mut Vec<Inst>, unw: &mut Vec<Vec<Part>>, i: Inst, u: Vec<Part>| {
                out.push(i);
                unw.push(u);
            };
            for (k, inst) in block.code.iter().enumerate() {
                let fx = &an.fx[b][k];
                let before = &lives[k];
                let after = &lives[k + 1];
                let mut redefined: Vec<Reg> = fx.def.iter().map(|(d, _)| *d).collect();
                redefined.extend(&fx.more_defs);
                // 1. Copies of what is given and still needed.
                let mut moved: Vec<Reg> = vec![];
                let mut given: Vec<Reg> = fx.gives.to_vec();
                given.sort();
                given.dedup();
                for &x in &given {
                    if !s.counted(x) {
                        continue;
                    }
                    let c = fx.gives.iter().filter(|&&g| g == x).count();
                    let zero = z.all_in(s.range(x));
                    let dups = if zero {
                        0
                    } else if an.owned[x as usize] && an.regions.owns(region, x) {
                        let dying = !after.any_in(s.range(x)) || redefined.contains(&x);
                        let read = fx.reads.iter().any(|&(r, _)| r == x);
                        if dying && !read {
                            moved.push(x);
                            c - 1
                        } else {
                            c
                        }
                    } else {
                        c
                    };
                    for _ in 0..dups {
                        push(&mut out, &mut unw, Inst::Dup { src: x }, vec![]);
                    }
                }
                // 2. The instruction, a view made a move where it can be.
                let mut inst = *inst;
                let mut dup_dst = None;
                let mut moved_part: Option<(Reg, u32)> = None;
                match fx.def {
                    Some((d, Def::View { src, field, same })) if an.owned[d as usize] => {
                        let from = s.part(src, field);
                        if z.all_in(from.clone()) {
                            // Nothing to count.
                        } else if same
                            && src != d
                            && an.owned[src as usize]
                            && an.regions.owns(region, src)
                            && !after.any_in(from.clone())
                        {
                            inst = match inst {
                                Inst::Copy { dst, src } => Inst::Move { dst, src },
                                Inst::Field { dst, src, field } => Inst::Take { dst, src, field },
                                Inst::Narrow { dst, src, why, .. } => Inst::Narrow {
                                    dst,
                                    src,
                                    why,
                                    mv: true,
                                },
                                Inst::Convert { dst, src, how, .. } => Inst::Convert {
                                    dst,
                                    src,
                                    how,
                                    mv: true,
                                },
                                other => unreachable!("a view that moves: {other:?}"),
                            };
                            moved_part = Some((src, field));
                        } else {
                            dup_dst = Some(d);
                        }
                    }
                    Some((d, Def::Const(c)))
                        if an.owned[d as usize]
                            && konst_kind(&tir.consts[c as usize]) == Some(false) =>
                    {
                        dup_dst = Some(d);
                    }
                    _ => {}
                }
                // What the flow holds if the instruction fails: what it
                // holds before, less what it gives the instruction.
                let unwind = if may_fail(&inst) {
                    let mut held = vec![];
                    for k2 in before.iter() {
                        if !held_in(region, k2) || z.get(k2) {
                            continue;
                        }
                        let r = s.of[k2].reg;
                        if moved.contains(&r) {
                            continue;
                        }
                        if let Some((src, field)) = moved_part
                            && s.part(src, field).contains(&k2)
                        {
                            continue;
                        }
                        held.push(k2);
                    }
                    parts_of(s, &held, &z)
                } else {
                    vec![]
                };
                let z_before = z.clone();
                an.zero_step(fx, &mut z);
                push(&mut out, &mut unw, inst, unwind);
                if let Some(d) = dup_dst {
                    push(&mut out, &mut unw, Inst::Dup { src: d }, vec![]);
                }
                // 3. Drops of what dies here.
                let mut dying = vec![];
                for k2 in before.iter() {
                    if after.get(k2) || !held_in(region, k2) || z_before.get(k2) {
                        continue;
                    }
                    let r = s.of[k2].reg;
                    if moved.contains(&r) || redefined.contains(&r) {
                        continue;
                    }
                    if let Some((src, field)) = moved_part
                        && s.part(src, field).contains(&k2)
                    {
                        continue;
                    }
                    dying.push(k2);
                }
                for &d in &redefined {
                    if !an.owned[d as usize] || !an.regions.owns(region, d) {
                        continue;
                    }
                    for k2 in s.range(d) {
                        if !after.get(k2) && !z.get(k2) {
                            dying.push(k2);
                        }
                    }
                }
                for i in drops_of(s, &dying, &z) {
                    push(&mut out, &mut unw, i, vec![]);
                }
            }
            // The terminator.
            let t = &an.tfx[b];
            let before = &lives[block.code.len()];
            let mut moved = None;
            if let Some(x) = t.gives
                && s.counted(x)
                && !z.all_in(s.range(x))
            {
                if an.owned[x as usize] && an.regions.owns(region, x) {
                    moved = Some(x);
                } else {
                    push(&mut out, &mut unw, Inst::Dup { src: x }, vec![]);
                }
            }
            if t.succs.is_empty() {
                // The flow (or the branch) ends: drop all it holds.
                let mut d = vec![];
                for k2 in before.iter() {
                    if held_in(region, k2) && !z.get(k2) && Some(s.of[k2].reg) != moved {
                        d.push(k2);
                    }
                }
                for i in drops_of(s, &d, &z) {
                    push(&mut out, &mut unw, i, vec![]);
                }
            } else {
                for &succ in &t.succs {
                    let mut d = vec![];
                    for k2 in before.iter() {
                        if held_in(region, k2) && !z.get(k2) && !an.ins[succ as usize].get(k2) {
                            d.push(k2);
                        }
                    }
                    if !d.is_empty() {
                        plan.edges.push((b, succ, drops_of(s, &d, &z)));
                    }
                }
            }
            plan.code[b] = out;
            plan.unwind[b] = unw;
        }
        plan
    }

    fn apply(self, tir: &mut Tir) {
        let mut interned: HashMap<Vec<Part>, u32> = HashMap::new();
        interned.insert(vec![], 0);
        tir.unwinds = vec![Box::new([])];
        let mut intern = |tir: &mut Tir, p: Vec<Part>| -> u32 {
            if let Some(&k) = interned.get(&p) {
                return k;
            }
            let k = tir.unwinds.len() as u32;
            tir.unwinds.push(p.clone().into());
            interned.insert(p, k);
            k
        };
        let nb = tir.blocks.len();
        for (b, (code, unwind)) in self.code.into_iter().zip(self.unwind).enumerate() {
            if b >= nb {
                break;
            }
            let u: Vec<u32> = unwind.into_iter().map(|p| intern(tir, p)).collect();
            tir.blocks[b].code = code;
            tir.blocks[b].unwind = u;
        }
        // Predecessors, counted by edge (the start of a region is one).
        let mut preds = vec![0usize; nb];
        for block in &tir.blocks {
            match block.end {
                Term::Jmp(t) => preds[t as usize] += 1,
                Term::Br { t, f, .. } => {
                    preds[t as usize] += 1;
                    preds[f as usize] += 1;
                }
                Term::Switch { table, .. } => {
                    let s = &tir.switches[table as usize];
                    for (_, c) in s.cases.iter() {
                        preds[*c as usize] += 1;
                    }
                    preds[s.default as usize] += 1;
                }
                _ => {}
            }
        }
        preds[0] += 1;
        for t in &tir.togethers {
            for (_, e) in t.iter() {
                preds[*e as usize] += 1;
            }
        }
        // Switch tables shared by more than one block are made one each.
        let mut seen_tables = HashSet::new();
        for b in 0..nb {
            if let Term::Switch { table, src } = tir.blocks[b].end
                && !seen_tables.insert(table)
            {
                let copy = tir.switches[table as usize].clone();
                tir.switches.push(copy);
                tir.blocks[b].end = Term::Switch {
                    src,
                    table: (tir.switches.len() - 1) as u32,
                };
            }
        }
        for (b, to, drops) in self.edges {
            if preds[to as usize] == 1 {
                let block = &mut tir.blocks[to as usize];
                let n = drops.len();
                block.code.splice(0..0, drops);
                block.unwind.splice(0..0, std::iter::repeat_n(0, n));
                continue;
            }
            let new = tir.blocks.len() as BlockId;
            let n = drops.len();
            tir.blocks.push(Block {
                code: drops,
                end: Term::Jmp(to),
                unwind: vec![0; n],
            });
            let retarget = |x: &mut BlockId| {
                if *x == to {
                    *x = new;
                }
            };
            match &mut tir.blocks[b].end {
                Term::Jmp(t) => retarget(t),
                Term::Br { t, f, .. } => {
                    retarget(t);
                    retarget(f);
                }
                Term::Switch { table, .. } => {
                    let s = &mut tir.switches[*table as usize];
                    for (_, c) in s.cases.iter_mut() {
                        retarget(c);
                    }
                    retarget(&mut s.default);
                }
                _ => unreachable!("an edge from a block that jumps"),
            }
            tir.edge_blocks += 1;
        }
        if !self.entry.is_empty() {
            if preds[0] == 1 {
                let block = &mut tir.blocks[0];
                let n = self.entry.len();
                block.code.splice(0..0, self.entry);
                block.unwind.splice(0..0, std::iter::repeat_n(0, n));
            } else {
                // Block 0 is jumped to: its code moves to a new block, and
                // block 0 drops, then goes there.
                let new = tir.blocks.len() as BlockId;
                let old = std::mem::replace(
                    &mut tir.blocks[0],
                    Block {
                        code: vec![],
                        end: Term::Jmp(new),
                        unwind: vec![],
                    },
                );
                tir.blocks.push(old);
                for b in 0..tir.blocks.len() {
                    if b == 0 {
                        continue;
                    }
                    let retarget = |x: &mut BlockId| {
                        if *x == 0 {
                            *x = new;
                        }
                    };
                    match &mut tir.blocks[b].end {
                        Term::Jmp(t) => retarget(t),
                        Term::Br { t, f, .. } => {
                            retarget(t);
                            retarget(f);
                        }
                        _ => {}
                    }
                }
                for s in &mut tir.switches {
                    for (_, c) in s.cases.iter_mut() {
                        if *c == 0 {
                            *c = new;
                        }
                    }
                    if s.default == 0 {
                        s.default = new;
                    }
                }
                let n = self.entry.len();
                tir.blocks[0].code = self.entry;
                tir.blocks[0].unwind = vec![0; n];
            }
        }
    }
}

/// The parts of slots `ks` as an unwind lists them: a register whole when
/// all its slots are there or hold nothing.
fn parts_of(s: &Slots, ks: &[usize], zero: &Bits) -> Vec<Part> {
    let mut ks = ks.to_vec();
    ks.sort_unstable();
    ks.dedup();
    let mut out = vec![];
    let mut regs: Vec<Reg> = ks.iter().map(|&k| s.of[k].reg).collect();
    regs.dedup();
    for r in regs {
        let mine: Vec<usize> = ks.iter().copied().filter(|&k| s.of[k].reg == r).collect();
        let whole = s.range(r).all(|k| mine.contains(&k) || zero.get(k));
        if whole {
            out.push(Part {
                reg: r,
                field: WHOLE,
            });
        } else {
            out.extend(mine.iter().map(|&k| s.of[k]));
        }
    }
    out
}

/// Drops of slots `ks`: `Drop` of a register whose every slot is there
/// or holds nothing, else `DropField` of each.
fn drops_of(s: &Slots, ks: &[usize], zero: &Bits) -> Vec<Inst> {
    parts_of(s, ks, zero)
        .into_iter()
        .map(|p| match p.field {
            WHOLE => Inst::Drop { src: p.reg },
            f => Inst::DropField {
                src: p.reg,
                field: f,
            },
        })
        .collect()
}

// ----- held once -----

/// Marks `with`, `add`, `set t[k]` and `remove` on a value known to be
/// held once (made by the flow, and neither copied nor shown to anything
/// that could keep it since): no test of its count is needed.
fn once_flags(tir: &mut Tir, slots: &Slots, layouts: &Layouts) {
    let n = tir.regs.len();
    let nb = tir.blocks.len();
    let fresh_made = |tir: &Tir, i: &Inst| -> bool {
        match *i {
            Inst::Record { dst, rec } => match &layouts.get(tir.ty(dst)).kind {
                Kind::Record { boxed, .. } => *boxed,
                Kind::Variant(v) if v.in_place => false,
                Kind::Variant(v) => match tir.records[rec as usize].option {
                    Some(o) => v.options[o as usize].fixed.is_none(),
                    None => false,
                },
                _ => false,
            },
            Inst::List { items, .. } => !tir.lists[items as usize].is_empty(),
            Inst::Const { k, .. } => matches!(tir.consts[k as usize], Konst::EmptyTable),
            Inst::With { .. }
            | Inst::Push { .. }
            | Inst::TableSet { .. }
            | Inst::TableRemove { .. } => true,
            _ => false,
        }
    };
    // Instructions that read a value without anything keeping it.
    let pure_read = |i: &Inst| {
        matches!(
            i,
            Inst::Field { .. }
                | Inst::OptionField { .. }
                | Inst::ItemAt { .. }
                | Inst::Index { .. }
                | Inst::TableGet { .. }
                | Inst::TableHas { .. }
                | Inst::Len { .. }
                | Inst::IsMissing { .. }
                | Inst::IsOption { .. }
                | Inst::Eq { .. }
                | Inst::ToDyn { .. }
                | Inst::Drop { .. }
                | Inst::DropField { .. }
                | Inst::Take { .. }
        )
    };
    let step = |tir: &Tir, i: &Inst, f: &mut Vec<bool>| {
        let fx = effects(tir, slots, i);
        let target = match *i {
            Inst::With { src, .. } => Some(src),
            Inst::Push { list, .. } => Some(list),
            Inst::TableSet { table, .. } | Inst::TableRemove { table, .. } => Some(table),
            _ => None,
        };
        if !pure_read(i) {
            for &(r, _) in &fx.reads {
                f[r as usize] = false;
            }
            for &r in &fx.gives {
                if Some(r) != target {
                    f[r as usize] = false;
                }
            }
        }
        if let Inst::Dup { src } = *i {
            f[src as usize] = false;
        }
        match fx.def {
            Some((d, Def::Moved { src, field: WHOLE })) => {
                let v = f[src as usize];
                f[src as usize] = false;
                f[d as usize] = v;
            }
            Some((d, _)) => f[d as usize] = fresh_made(tir, i),
            None => {}
        }
        for &d in &fx.more_defs {
            f[d as usize] = false;
        }
    };
    let mut fin: Vec<Option<Vec<bool>>> = vec![None; nb];
    fin[0] = Some(vec![false; n]);
    for t in &tir.togethers {
        for (_, e) in t.iter() {
            fin[*e as usize] = Some(vec![false; n]);
        }
    }
    let mut todo: Vec<usize> = (0..nb).filter(|&b| fin[b].is_some()).collect();
    while let Some(b) = todo.pop() {
        let Some(mut f) = fin[b].clone() else {
            continue;
        };
        for i in &tir.blocks[b].code {
            if let Inst::Together { .. } = i {
                // What the branches read they may keep.
                f.iter_mut().for_each(|x| *x = false);
            }
            step(tir, i, &mut f);
        }
        for s in term_effects(tir, &tir.blocks[b].end).succs {
            let s = s as usize;
            let changed = match &mut fin[s] {
                Some(have) => {
                    let mut c = false;
                    for (a, b) in have.iter_mut().zip(&f) {
                        if *a && !*b {
                            *a = false;
                            c = true;
                        }
                    }
                    c
                }
                slot @ None => {
                    *slot = Some(f.clone());
                    true
                }
            };
            if changed {
                todo.push(s);
            }
        }
    }
    for b in 0..nb {
        let Some(mut f) = fin[b].clone() else {
            continue;
        };
        for k in 0..tir.blocks[b].code.len() {
            let i = tir.blocks[b].code[k];
            if let Inst::Together { .. } = i {
                f.iter_mut().for_each(|x| *x = false);
            }
            let set = match i {
                Inst::With { src, .. } => Some(slots.in_place[src as usize] || f[src as usize]),
                Inst::Push { list, .. } => Some(f[list as usize]),
                Inst::TableSet { table, .. } | Inst::TableRemove { table, .. } => {
                    Some(f[table as usize])
                }
                _ => None,
            };
            if let Some(v) = set {
                match &mut tir.blocks[b].code[k] {
                    Inst::With { once, .. }
                    | Inst::Push { once, .. }
                    | Inst::TableSet { once, .. }
                    | Inst::TableRemove { once, .. } => *once = v,
                    _ => {}
                }
            }
            step(tir, &i, &mut f);
        }
    }
}

// ----- tidying -----

/// Undoes [`rename`] where nothing was put between the instruction and
/// its copy: `I t; copy|move d, t` becomes `I d` when `t` is used nowhere
/// else. Temporaries left unused are taken out of the frame.
fn fold(tir: &mut Tir, layouts: &Layouts) {
    let mut uses = vec![0usize; tir.regs.len()];
    let count = |tir: &Tir, uses: &mut Vec<usize>| {
        uses.iter_mut().for_each(|u| *u = 0);
        for b in &tir.blocks {
            for i in &b.code {
                each_reg(tir, i, &mut |r| uses[r as usize] += 1);
            }
            let mut t = b.end;
            term_regs_mut(&mut t, &mut |r| uses[*r as usize] += 1);
        }
        for u in &tir.unwinds {
            for p in u.iter() {
                uses[p.reg as usize] += 1;
            }
        }
    };
    count(tir, &mut uses);
    for b in 0..tir.blocks.len() {
        let mut k = 0;
        while k + 1 < tir.blocks[b].code.len() {
            let code = &tir.blocks[b].code;
            let fold_to = match code[k + 1] {
                Inst::Copy { dst, src } | Inst::Move { dst, src }
                    if uses[src as usize] == 2
                        && tir.regs[src as usize].role == Role::Temp
                        && dst_of(&code[k]) == Some(src) =>
                {
                    Some(dst)
                }
                _ => None,
            };
            match fold_to {
                Some(d) => {
                    let block = &mut tir.blocks[b];
                    set_dst(&mut block.code[k], d);
                    block.code.remove(k + 1);
                    block.unwind.remove(k + 1);
                }
                None => k += 1,
            }
        }
    }
    count(tir, &mut uses);
    compact(tir, &uses, layouts);
}

fn dst_of(i: &Inst) -> Option<Reg> {
    let mut c = *i;
    lower_dst(&mut c)
}

/// Before ownership: takes out the constants written to a temporary that
/// nothing reads (lowering with every value `dyn` writes a literal as a
/// `dyn` constant where it is used as one, spec/typed.md §6.74, and may
/// leave the typed constant it first wrote unread).
pub(super) fn drop_unread_consts(tir: &mut Tir) {
    let mut uses = vec![0usize; tir.regs.len()];
    for b in &tir.blocks {
        for i in &b.code {
            each_reg(tir, i, &mut |r| uses[r as usize] += 1);
        }
        let mut t = b.end;
        term_regs_mut(&mut t, &mut |r| uses[*r as usize] += 1);
    }
    for u in &tir.unwinds {
        for p in u.iter() {
            uses[p.reg as usize] += 1;
        }
    }
    for r in &tir.inputs {
        uses[*r as usize] += 1;
    }
    let regs = &tir.regs;
    for b in &mut tir.blocks {
        let mut k = 0;
        while k < b.code.len() {
            match b.code[k] {
                // Named only where it is written.
                Inst::Const { dst, .. }
                    if uses[dst as usize] == 1 && regs[dst as usize].role == Role::Temp =>
                {
                    b.code.remove(k);
                    if k < b.unwind.len() {
                        b.unwind.remove(k);
                    }
                }
                _ => k += 1,
            }
        }
    }
}

/// Every register an instruction names, through the flow's tables.
fn each_reg(tir: &Tir, i: &Inst, f: &mut impl FnMut(Reg)) {
    let mut c = *i;
    inst_regs(&mut c, &mut |r| f(*r));
    match *i {
        Inst::Kernel { args: k, .. } | Inst::List { items: k, .. } | Inst::Dyn { args: k, .. } => {
            tir.lists[k as usize].iter().for_each(|&r| f(r))
        }
        Inst::Record { rec, .. } => tir.records[rec as usize]
            .values
            .iter()
            .flatten()
            .for_each(|&r| f(r)),
        Inst::Call { call, .. } => tir.calls[call as usize].args.iter().for_each(|&r| f(r)),
        Inst::Ask { ask, .. } => tir.asks[ask as usize].about.iter().for_each(|(_, r)| f(*r)),
        Inst::Together { t } => tir.togethers[t as usize].iter().for_each(|(r, _)| f(*r)),
        _ => {}
    }
}

/// Takes the temporaries [`rename`] made and [`fold`] left unused out of
/// the frame (they are the last registers).
fn compact(tir: &mut Tir, uses: &[usize], layouts: &Layouts) {
    // The renamed temporaries come after every register lowering made.
    let n = tir.regs.len();
    let start = tir.renamed_from as usize;
    if start >= n {
        return;
    }
    let mut map: Vec<Reg> = (0..n as Reg).collect();
    let mut keep = vec![];
    let mut next = start as Reg;
    for (r, m) in map.iter_mut().enumerate().skip(start) {
        if uses[r] > 0 {
            *m = next;
            keep.push(r);
            next += 1;
        } else {
            *m = u32::MAX;
        }
    }
    if keep.len() == n - start {
        return;
    }
    let old: Vec<RegInfo> = tir.regs.drain(start..).collect();
    // The frame up to the first renamed temporary, then the kept ones.
    let mut frame = old.first().map_or(tir.frame, |r| r.at);
    for &r in &keep {
        let mut info = old[r - start].clone();
        info.at = frame;
        frame += (layouts.get(info.ty).size as u32).div_ceil(8) * 8;
        tir.regs.push(info);
    }
    tir.frame = frame;
    let m = |r: &mut Reg| {
        if (*r as usize) < n {
            *r = map[*r as usize];
        }
    };
    let text_lists: HashSet<u32> = tir
        .blocks
        .iter()
        .flat_map(|b| b.code.iter())
        .filter_map(|i| match i {
            Inst::Dyn {
                op: DynOp::Record(k),
                ..
            } => Some(*k),
            _ => None,
        })
        .collect();
    for b in &mut tir.blocks {
        for i in &mut b.code {
            inst_regs(i, &mut |r| m(r));
        }
        term_regs_mut(&mut b.end, &mut |r| m(r));
    }
    for (k, l) in tir.lists.iter_mut().enumerate() {
        if !text_lists.contains(&(k as u32)) {
            l.iter_mut().for_each(&m);
        }
    }
    for rec in &mut tir.records {
        rec.values.iter_mut().flatten().for_each(&m);
    }
    for c in &mut tir.calls {
        c.args.iter_mut().for_each(&m);
    }
    for a in &mut tir.asks {
        a.about.iter_mut().for_each(|(_, r)| m(r));
    }
    for t in &mut tir.togethers {
        t.iter_mut().for_each(|(r, _)| m(r));
    }
    for u in &mut tir.unwinds {
        u.iter_mut().for_each(|p| m(&mut p.reg));
    }
}

/// How many copies, drops and moves a flow's TIR has once the pass has
/// run ([`OwnCounts`]).
pub(super) fn own_counts(tir: &Tir) -> OwnCounts {
    let mut c = OwnCounts {
        flows: 1,
        naive_dups: tir.naive.0,
        naive_drops: tir.naive.1,
        edge_blocks: tir.edge_blocks,
        ..OwnCounts::default()
    };
    for b in &tir.blocks {
        for i in &b.code {
            match i {
                Inst::Dup { .. } => c.dups += 1,
                Inst::Drop { .. } => c.drops += 1,
                Inst::DropField { .. } => c.drop_fields += 1,
                Inst::Move { .. }
                | Inst::Take { .. }
                | Inst::Narrow { mv: true, .. }
                | Inst::Convert { mv: true, .. } => c.moves += 1,
                Inst::With { once, .. }
                | Inst::Push { once, .. }
                | Inst::TableSet { once, .. }
                | Inst::TableRemove { once, .. } => {
                    if *once {
                        c.once += 1
                    } else {
                        c.tested += 1
                    }
                }
                _ => {}
            }
        }
    }
    for &r in &tir.inputs {
        match tir.regs[r as usize].own {
            Own::Owned => c.owned_inputs += 1,
            Own::Borrowed => c.borrowed_inputs += 1,
            Own::Bytes => {}
        }
    }
    for r in &tir.regs {
        match r.own {
            Own::Owned => c.owned_regs += 1,
            Own::Borrowed => c.borrowed_regs += 1,
            Own::Bytes => {}
        }
    }
    c
}
