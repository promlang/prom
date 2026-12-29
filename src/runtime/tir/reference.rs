//! A reference interpreter of TIR with ownership explicit (tests only,
//! spec/typed.md §4): it runs flows over typed memory (`src/typed/`),
//! follows the TIR's moves, copies, drops and unwinds and nothing else,
//! and checks the claims of `once` (a block held once). With the blocks
//! counted (`typed::track`), a test sees a leak (a block left at the end),
//! a block freed twice, or one read or counted after it was freed.
//!
//! It runs what the hand-written cases need: integers, yes/no, texts,
//! records (in place and boxed), choices with fields, optional values,
//! lists, tables, `run`, `together`. The typed engine is T6's.

use super::*;
use crate::typed::{Kind, Niche, track, wr_ptr};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

/// How deep flows may run each other here (a deeper run fails).
const DEPTH: usize = 120;

/// Why a flow ended without a value.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Halt {
    Fail(String),
    Stop(String),
}

pub(super) struct Interp<'t> {
    pub tirs: &'t [Tir],
    pub layouts: &'t Layouts,
    by_decl: HashMap<(usize, usize), usize>,
    depth: Cell<usize>,
    /// How many more instructions a run may do: past it, the next `run`
    /// or round of `repeat while` fails.
    pub fuel: Cell<i64>,
    /// Whether each flow runs here (see [`Interp::runs`]).
    runs: RefCell<HashMap<usize, bool>>,
}

/// A frame: the registers of a flow, 8-aligned.
struct Frame {
    mem: Vec<u64>,
}

impl Frame {
    fn at(&mut self, tir: &Tir, r: Reg) -> *mut u8 {
        // SAFETY: the register's offset is inside the frame.
        unsafe { (self.mem.as_mut_ptr() as *mut u8).add(tir.regs[r as usize].at as usize) }
    }
}

impl<'t> Interp<'t> {
    pub fn new(tirs: &'t [Tir], layouts: &'t Layouts) -> Interp<'t> {
        let by_decl = tirs
            .iter()
            .enumerate()
            .map(|(k, t)| ((t.module, t.decl), k))
            .collect();
        Interp {
            tirs,
            layouts,
            by_decl,
            depth: Cell::new(0),
            fuel: Cell::new(i64::MAX),
            runs: RefCell::new(HashMap::new()),
        }
    }

    /// Whether flow `f`, and every flow it runs, has only instructions
    /// this interpreter runs.
    pub fn runs(&self, f: usize) -> bool {
        if self.runs.borrow().is_empty() {
            // Each flow's own instructions, then those of the flows it
            // runs, to a fixed point.
            let mut ok: Vec<bool> = (0..self.tirs.len()).map(|g| self.runs_alone(g)).collect();
            loop {
                let mut changed = false;
                for g in 0..self.tirs.len() {
                    if !ok[g] {
                        continue;
                    }
                    let t = &self.tirs[g];
                    let callees_ok = t.calls.iter().all(|c| {
                        self.by_decl
                            .get(&(c.module, c.decl))
                            .is_some_and(|&h| ok[h])
                    });
                    if !callees_ok {
                        ok[g] = false;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            *self.runs.borrow_mut() = ok.into_iter().enumerate().collect();
        }
        self.runs.borrow()[&f]
    }

    /// Whether flow `f`'s own instructions are all ones this interpreter
    /// runs.
    fn runs_alone(&self, f: usize) -> bool {
        let tir = &self.tirs[f];
        let l = self.layouts;
        let mut ok = true;
        for b in &tir.blocks {
            for i in &b.code {
                ok &= match *i {
                    Inst::Const { k, .. } => !matches!(tir.consts[k as usize], Konst::Dyn(_)),
                    Inst::Kernel {
                        f: KFn::TextOf,
                        args,
                        ..
                    } => matches!(
                        l.get(tir.ty(tir.lists[args as usize][0])).kind,
                        Kind::Integer | Kind::Text | Kind::YesNo | Kind::Choice { .. }
                    ),
                    Inst::Convert { how, .. } => how != Conv::Widen,
                    Inst::Kernel { f, .. } => matches!(
                        f,
                        KFn::Concat
                            | KFn::ListConcat
                            | KFn::Trim
                            | KFn::Lower
                            | KFn::Upper
                            | KFn::StartsWith
                            | KFn::EndsWith
                            | KFn::Contains
                            | KFn::IsLetter
                            | KFn::IsNumeric
                            | KFn::IsMark
                            | KFn::TextOf
                            | KFn::PartText
                            | KFn::CharacterOf
                            | KFn::Characters
                            | KFn::First
                            | KFn::Last
                            | KFn::Keys
                    ),
                    Inst::ToDyn { .. }
                    | Inst::FromDyn { .. }
                    | Inst::Num { .. }
                    | Inst::Neg { .. }
                    | Inst::NCmp { .. }
                    | Inst::Ask { .. }
                    | Inst::Dyn { .. } => false,
                    _ => true,
                };
            }
            if let Term::Switch { src, table } = b.end {
                let kind = &l.get(tir.ty(src)).kind;
                ok &= tir.switches[table as usize].cases.iter().all(|(c, _)| {
                    matches!(
                        (c, kind),
                        (Case::Option(_), Kind::Choice { .. } | Kind::Variant(_))
                            | (Case::Text(_), Kind::Text)
                    )
                });
            }
        }
        ok
    }

    pub fn flow(&self, name: &str) -> usize {
        self.tirs
            .iter()
            .position(|t| t.name == name)
            .unwrap_or_else(|| panic!("no flow `{name}`"))
    }

    /// Runs flow `f` on the values at `args` (each a slot of its input's
    /// type: taken when the flow owns the input, else only read), writing
    /// what it gives at `out`.
    ///
    /// # Safety
    ///
    /// Each of `args` holds a value of its input's type; `out` is room for
    /// one of the flow's result.
    pub unsafe fn call(&self, f: usize, args: &[*const u8], out: *mut u8) -> Result<(), Halt> {
        let tir = &self.tirs[f];
        if self.depth.get() >= DEPTH || self.fuel.get() < 0 {
            // Given its owned inputs, a call that fails drops them.
            for (k, &r) in tir.inputs.iter().enumerate() {
                if tir.regs[r as usize].own == Own::Owned {
                    // SAFETY: given to the flow.
                    unsafe { self.layouts.drop_value(tir.ty(r), args[k] as *mut u8) };
                }
            }
            return Err(Halt::Fail("too deep, or too long".into()));
        }
        let mut frame = Frame {
            mem: vec![0u64; (tir.frame as usize).div_ceil(8).max(1)],
        };
        for (k, &r) in tir.inputs.iter().enumerate() {
            let size = self.layouts.get(tir.ty(r)).size;
            // SAFETY: as the caller promises.
            unsafe { std::ptr::copy_nonoverlapping(args[k], frame.at(tir, r), size) };
        }
        self.depth.set(self.depth.get() + 1);
        let src = self.exec(tir, &mut frame, 0);
        self.depth.set(self.depth.get() - 1);
        let src = src?;
        let size = self.layouts.get(tir.gives).size;
        // SAFETY: room for the result; `Ret` gave its value away.
        unsafe { std::ptr::copy_nonoverlapping(frame.at(tir, src), out, size) };
        Ok(())
    }

    /// Runs blocks from `entry` until the flow (or a branch) ends: the
    /// register `Ret` or `Yield` gives.
    fn exec(&self, tir: &Tir, frame: &mut Frame, entry: BlockId) -> Result<Reg, Halt> {
        let mut b = entry as usize;
        loop {
            let block = &tir.blocks[b];
            self.fuel.set(self.fuel.get() - block.code.len() as i64 - 1);
            for (k, i) in block.code.iter().enumerate() {
                if let Err(h) = self.inst(tir, frame, i) {
                    let u = block.unwind.get(k).copied().unwrap_or(0);
                    for p in tir.unwinds[u as usize].iter() {
                        self.drop_part(tir, frame, *p);
                    }
                    return Err(h);
                }
            }
            match block.end {
                Term::Jmp(t) => b = t as usize,
                Term::Br { cond, t, f } => {
                    assert!(self.fuel.get() > -10_000_000, "a loop that does not end");
                    // SAFETY: a yes/no.
                    let c = unsafe { *frame.at(tir, cond) } != 0;
                    b = if c { t } else { f } as usize;
                }
                Term::Switch { src, table } => {
                    let s = &tir.switches[table as usize];
                    let p = frame.at(tir, src);
                    let mut to = s.default;
                    for (c, blk) in s.cases.iter() {
                        let hit = match (c, &self.layouts.get(tir.ty(src)).kind) {
                            // SAFETY: a choice's word, or a text.
                            (Case::Option(o), Kind::Choice { .. }) => unsafe {
                                (p as *const u64).read() == ((*o as u64) << 1) | 1
                            },
                            (Case::Text(t), Kind::Text) => unsafe {
                                (*(p as *const Text)).as_str() == t.as_str()
                            },
                            (Case::Option(o), Kind::Variant(v)) => unsafe {
                                v.option_at(p).1 == Some(*o as usize)
                            },
                            _ => panic!("the reference interpreter does not switch on {c:?}"),
                        };
                        if hit {
                            to = *blk;
                            break;
                        }
                    }
                    b = to as usize;
                }
                Term::Ret { src } | Term::Yield { src } => return Ok(src),
                Term::Stop { src } => {
                    let p = frame.at(tir, src);
                    // SAFETY: a text, given to `Stop`.
                    let msg = unsafe { (*(p as *const Text)).as_str().to_string() };
                    unsafe { self.layouts.drop_value(tir.ty(src), p) };
                    return Err(Halt::Stop(msg));
                }
                Term::Fail { msg } => {
                    return Err(Halt::Fail(tir.texts[msg as usize].as_str().into()));
                }
                Term::NoMatch { src } => {
                    let p = frame.at(tir, src);
                    // SAFETY: given to `NoMatch`.
                    unsafe { self.layouts.drop_value(tir.ty(src), p) };
                    return Err(Halt::Fail("no `when` matched".into()));
                }
            }
        }
    }

    fn drop_part(&self, tir: &Tir, frame: &mut Frame, p: Part) {
        let at = frame.at(tir, p.reg);
        let ty = tir.ty(p.reg);
        // SAFETY: the flow holds the part (the verifier proved it).
        unsafe {
            match p.field {
                WHOLE => self.layouts.drop_value(ty, at),
                EXTRA => {
                    let body = self.body(ty);
                    self.layouts
                        .drop_extra_at(at.add(body.extra.expect("an `extra` word")));
                }
                f => {
                    let fl = &self.body(ty).fields[f as usize];
                    self.layouts.drop_value(fl.ty, at.add(fl.offset));
                }
            }
        }
    }

    fn body(&self, t: TypeId) -> &crate::typed::layout::Body {
        match &self.layouts.get(t).kind {
            Kind::Record { body, .. } => body,
            _ => panic!("a record"),
        }
    }

    fn size(&self, t: TypeId) -> usize {
        self.layouts.get(t).size
    }

    /// Where the body of the record in register `r` is: the register, or
    /// its block.
    unsafe fn body_at(&self, tir: &Tir, frame: &mut Frame, r: Reg) -> *mut u8 {
        let p = frame.at(tir, r);
        match &self.layouts.get(tir.ty(r)).kind {
            Kind::Record { boxed: false, .. } => p,
            Kind::Record { boxed: true, .. } => unsafe {
                let b = (p as *const *mut u8).read();
                assert!(track::is_live(b), "a record read after it was freed");
                b.add(8)
            },
            _ => panic!("a record"),
        }
    }

    fn int(&self, tir: &Tir, frame: &mut Frame, r: Reg) -> i64 {
        // SAFETY: an integer.
        unsafe { (frame.at(tir, r) as *const i64).read() }
    }

    fn set_int(&self, tir: &Tir, frame: &mut Frame, r: Reg, v: i64) {
        // SAFETY: an integer.
        unsafe { (frame.at(tir, r) as *mut i64).write(v) }
    }

    fn set_bool(&self, tir: &Tir, frame: &mut Frame, r: Reg, v: bool) {
        // SAFETY: a yes/no.
        unsafe { *frame.at(tir, r) = u8::from(v) }
    }

    /// Copies the bytes of `src` to `dst` (registers of one size).
    fn bytes(&self, tir: &Tir, frame: &mut Frame, dst: Reg, src: *const u8) {
        let size = self.size(tir.ty(dst));
        let d = frame.at(tir, dst);
        // SAFETY: both hold `size` bytes; they may overlap only when equal.
        unsafe { std::ptr::copy(src, d, size) }
    }

    /// The list block in register `r`, checked live.
    fn list_block(&self, tir: &Tir, frame: &mut Frame, r: Reg) -> *mut u8 {
        // SAFETY: a list's word.
        let b = unsafe { (frame.at(tir, r) as *const *mut u8).read() };
        assert!(track::is_live(b), "a list read after it was freed");
        b
    }

    fn inst(&self, tir: &Tir, frame: &mut Frame, i: &Inst) -> Result<(), Halt> {
        let l = self.layouts;
        let fail = |m: &str| Err(Halt::Fail(m.to_string()));
        // SAFETY (all below): the TIR is verified, so every register holds
        // a value of its type where it is read, and the counts balance.
        unsafe {
            match *i {
                Inst::Const { dst, k } => {
                    let p = frame.at(tir, dst);
                    match (&tir.consts[k as usize], &l.get(tir.ty(dst)).kind) {
                        (Konst::Int(n), Kind::Integer) => (p as *mut i64).write(*n),
                        (Konst::Int(n), Kind::Number) => {
                            *p = 0;
                            (p.add(8) as *mut i64).write(*n);
                        }
                        (Konst::Num(x), Kind::Number) => {
                            *p = 1;
                            (p.add(8) as *mut f64).write(*x);
                        }
                        (Konst::Bool(b), _) => *p = u8::from(*b),
                        (Konst::Text(t), _) => {
                            // A view of the constant: its bytes, no count.
                            std::ptr::copy_nonoverlapping(t as *const Text as *const u8, p, 24)
                        }
                        (Konst::Missing, _) => {
                            if self.size(tir.ty(dst)) > 0 {
                                l.missing_at(tir.ty(dst), p)
                            }
                        }
                        (Konst::Nothing, _) => {}
                        (Konst::Option(o), _) => (p as *mut u64).write(((*o as u64) << 1) | 1),
                        (Konst::EmptyList, _) => wr_ptr(p, Layouts::empty_list_block()),
                        (Konst::EmptyTable, _) => wr_ptr(p, Layouts::table_new()),
                        (k, _) => panic!("the reference interpreter has no constant {k:?}"),
                    }
                }
                Inst::Copy { dst, src } | Inst::Move { dst, src } => {
                    let s = frame.at(tir, src);
                    self.bytes(tir, frame, dst, s);
                }
                Inst::Field { dst, src, field } | Inst::Take { dst, src, field } => {
                    let off = self.body(tir.ty(src)).fields[field as usize].offset;
                    let s = self.body_at(tir, frame, src).add(off);
                    self.bytes(tir, frame, dst, s);
                }
                Inst::Lift { dst, src, field } => {
                    let f = &self.body(tir.ty(src)).fields[field as usize];
                    let (off, fty) = (f.offset, f.ty);
                    let boxed = matches!(
                        self.layouts.get(tir.ty(src)).kind,
                        Kind::Record { boxed: true, .. }
                    );
                    let body = self.body_at(tir, frame, src);
                    let s = body.add(off);
                    self.bytes(tir, frame, dst, s);
                    if !boxed || Layouts::held_once(body.sub(8)) {
                        std::ptr::write_bytes(s, 0, self.size(fty));
                    } else {
                        l.dup_at(fty, frame.at(tir, dst));
                    }
                }
                Inst::OptionField {
                    dst,
                    src,
                    option,
                    field,
                    check,
                } => {
                    let Kind::Variant(v) = &l.get(tir.ty(src)).kind else {
                        panic!("a choice with fields")
                    };
                    let p = frame.at(tir, src);
                    if !v.in_place {
                        let b = (p as *const *mut u8).read();
                        assert!(track::is_live(b), "a choice read after it was freed");
                    }
                    let (base, o) = v.option_at(p);
                    if check && o != Some(option as usize) {
                        return fail("not that option");
                    }
                    let off = v.options[option as usize].body.fields[field as usize].offset;
                    self.bytes(tir, frame, dst, base.add(off));
                }
                Inst::Convert { dst, src, how, .. } => match how {
                    Conv::IntToNum => {
                        let n = self.int(tir, frame, src);
                        let p = frame.at(tir, dst);
                        *p = 0;
                        (p.add(8) as *mut i64).write(n);
                    }
                    Conv::Some => {
                        let Kind::Optional { niche, .. } = l.get(tir.ty(dst)).kind else {
                            panic!("an optional value")
                        };
                        let size = self.size(tir.ty(src));
                        let s = frame.at(tir, src);
                        let d = frame.at(tir, dst);
                        match niche {
                            Niche::Flag { flag, at } => {
                                std::ptr::copy(s, d.add(at), size);
                                *d.add(flag) = 0;
                            }
                            _ => std::ptr::copy(s, d, size),
                        }
                    }
                    Conv::Widen => panic!("the reference interpreter does not widen"),
                },
                Inst::Narrow { dst, src, .. } => {
                    let t = tir.ty(src);
                    let s = frame.at(tir, src);
                    if l.is_missing_at(t, s) {
                        return fail("a value that is missing");
                    }
                    let at = match l.get(t).kind {
                        Kind::Optional {
                            niche: Niche::Flag { at, .. },
                            ..
                        } => at,
                        _ => 0,
                    };
                    self.bytes(tir, frame, dst, s.add(at));
                }
                Inst::Int { op, dst, a, b } => {
                    let (x, y) = (self.int(tir, frame, a), self.int(tir, frame, b));
                    let v = match op {
                        IntOp::Add => x.checked_add(y),
                        IntOp::Step => Some(
                            x.checked_add(y)
                                .expect("a loop's step past the largest integer"),
                        ),
                        IntOp::Sub => x.checked_sub(y),
                        IntOp::Mul => x.checked_mul(y),
                        IntOp::Div => (y != 0).then(|| x.div_euclid(y)),
                        IntOp::Rem => (y != 0).then(|| x.rem_euclid(y)),
                        op => op.bits(x, y),
                    };
                    match v {
                        Some(v) => self.set_int(tir, frame, dst, v),
                        None => return fail("an integer out of range"),
                    }
                }
                Inst::ICmp { op, dst, a, b, .. } => {
                    let (x, y) = (self.int(tir, frame, a), self.int(tir, frame, b));
                    let v = match op {
                        CmpOp::Eq => x == y,
                        CmpOp::Ne => x != y,
                        CmpOp::Lt => x < y,
                        CmpOp::Le => x <= y,
                        CmpOp::Gt => x > y,
                        CmpOp::Ge => x >= y,
                    };
                    self.set_bool(tir, frame, dst, v);
                }
                Inst::Eq { dst, a, b, ne } => {
                    let (x, y) = (frame.at(tir, a), frame.at(tir, b));
                    let v = l.compare(tir.ty(a), x, y, false);
                    self.set_bool(tir, frame, dst, v != ne);
                }
                Inst::Not { dst, a } => {
                    let v = *frame.at(tir, a) == 0;
                    self.set_bool(tir, frame, dst, v);
                }
                Inst::IsMissing { dst, src } => {
                    let v = l.is_missing_at(tir.ty(src), frame.at(tir, src));
                    self.set_bool(tir, frame, dst, v);
                }
                Inst::IsOption { dst, src, option } => {
                    let p = frame.at(tir, src);
                    let v = match &l.get(tir.ty(src)).kind {
                        Kind::Variant(v) => v.option_at(p).1 == Some(option as usize),
                        _ => (p as *const u64).read() == ((option as u64) << 1) | 1,
                    };
                    self.set_bool(tir, frame, dst, v);
                }
                Inst::Len { dst, src } => {
                    let n = match &l.get(tir.ty(src)).kind {
                        Kind::List { .. } => {
                            let b = self.list_block(tir, frame, src);
                            Layouts::list_len_cap(b).0
                        }
                        Kind::Table { .. } => {
                            let b = (frame.at(tir, src) as *const *mut u8).read();
                            Layouts::table_len(b)
                        }
                        Kind::Text | Kind::Bytes => {
                            (*(frame.at(tir, src) as *const Text)).char_len()
                        }
                        _ => panic!("a length"),
                    };
                    self.set_int(tir, frame, dst, n as i64);
                }
                Inst::Kernel { f, dst, args } => return self.kernel(tir, frame, f, dst, args),
                Inst::Record { dst, rec } => self.record(tir, frame, dst, rec),
                Inst::With {
                    dst,
                    src,
                    field,
                    val,
                    once,
                } => self.with(tir, frame, dst, src, field, val, once),
                Inst::List { dst, items } => {
                    let items = &tir.lists[items as usize];
                    let Kind::List { item } = l.get(tir.ty(dst)).kind else {
                        panic!("a list")
                    };
                    let size = self.size(item);
                    let b = if items.is_empty() {
                        Layouts::empty_list_block()
                    } else {
                        let b = Layouts::new_block(24 + items.len() * size);
                        Layouts::set_list_len_cap(b, items.len(), items.len());
                        for (k, &r) in items.iter().enumerate() {
                            std::ptr::copy_nonoverlapping(
                                frame.at(tir, r),
                                b.add(24 + k * size),
                                size,
                            );
                        }
                        b
                    };
                    wr_ptr(frame.at(tir, dst), b);
                }
                Inst::Index { dst, list, at } | Inst::ItemAt { dst, list, at } => {
                    let b = self.list_block(tir, frame, list);
                    let (len, _) = Layouts::list_len_cap(b);
                    let mut k = self.int(tir, frame, at);
                    if let Inst::Index { .. } = i {
                        if k < 1 || k as usize > len {
                            return fail("an item out of the list");
                        }
                        k -= 1;
                    }
                    let size = self.size(tir.ty(dst));
                    self.bytes(tir, frame, dst, b.add(24 + k as usize * size));
                }
                Inst::Push { list, val, once } => self.push(tir, frame, list, val, once),
                Inst::Reserve {
                    list,
                    lo,
                    hi,
                    times,
                } => {
                    let (lo, hi) = (self.int(tir, frame, lo), self.int(tir, frame, hi));
                    self.reserve(tir, frame, list, lo, hi, times);
                }
                Inst::TableGet { dst, table, key } => {
                    let Kind::Table { item, keys } = l.get(tir.ty(table)).kind else {
                        panic!("a table")
                    };
                    let b = (frame.at(tir, table) as *const *mut u8).read();
                    let k = key_at(frame.at(tir, key), keys);
                    let d = frame.at(tir, dst);
                    match l.table_item(item, b, k) {
                        Some(p) => match l.get(tir.ty(dst)).kind {
                            Kind::Optional {
                                niche: Niche::Flag { flag, at },
                                ..
                            } => {
                                std::ptr::copy(p, d.add(at), self.size(item));
                                *d.add(flag) = 0;
                            }
                            _ => std::ptr::copy(p, d, self.size(item)),
                        },
                        None => l.missing_at(tir.ty(dst), d),
                    }
                }
                Inst::TableHas { dst, table, key } => {
                    let Kind::Table { item, keys } = l.get(tir.ty(table)).kind else {
                        panic!("a table")
                    };
                    let b = (frame.at(tir, table) as *const *mut u8).read();
                    let k = key_at(frame.at(tir, key), keys);
                    let v = l.table_item(item, b, k).is_some();
                    self.set_bool(tir, frame, dst, v);
                }
                Inst::TableSet {
                    table,
                    key,
                    val,
                    once,
                    ..
                } => {
                    let Kind::Table { item, keys } = l.get(tir.ty(table)).kind else {
                        panic!("a table")
                    };
                    let tp = frame.at(tir, table) as *mut *mut u8;
                    let vp = frame.at(tir, val);
                    let mut v = vp;
                    if tir.ty(val) != item {
                        if l.is_missing_at(tir.ty(val), vp) {
                            // Given the table and the value: drops them.
                            l.release_block(tir.ty(table), tp.read());
                            return fail("a table cannot hold `missing`");
                        }
                        if let Kind::Optional {
                            niche: Niche::Flag { at, .. },
                            ..
                        } = l.get(tir.ty(val)).kind
                        {
                            v = vp.add(at);
                        }
                    }
                    let b = self.unique_table(item, tir.ty(table), tp, once);
                    let k = key_at(frame.at(tir, key), keys);
                    l.table_set(item, b, k, v);
                }
                Inst::TableRemove { table, key, once } => {
                    let Kind::Table { item, keys } = l.get(tir.ty(table)).kind else {
                        panic!("a table")
                    };
                    let tp = frame.at(tir, table) as *mut *mut u8;
                    let b = self.unique_table(item, tir.ty(table), tp, once);
                    let k = key_at(frame.at(tir, key), keys);
                    l.table_remove(item, b, k);
                }
                Inst::Call { dst, call } => {
                    let c = &tir.calls[call as usize];
                    let f = self.by_decl[&(c.module, c.decl)];
                    let args: Vec<*const u8> = c
                        .args
                        .iter()
                        .map(|&r| frame.at(tir, r) as *const u8)
                        .collect();
                    let out = frame.at(tir, dst);
                    self.call(f, &args, out)?;
                }
                Inst::Together { t } => {
                    let branches = &tir.togethers[t as usize];
                    let mut done: Vec<Reg> = vec![];
                    for &(res, entry) in branches.iter() {
                        match self.exec(tir, frame, entry) {
                            Ok(src) => {
                                let s = frame.at(tir, src);
                                self.bytes(tir, frame, res, s);
                                done.push(res);
                            }
                            Err(h) => {
                                // What the branches that ended gave is
                                // dropped with the failure.
                                for r in done {
                                    l.drop_value(tir.ty(r), frame.at(tir, r));
                                }
                                return Err(h);
                            }
                        }
                    }
                }
                Inst::Tick { counter, msg } => {
                    let n = self.int(tir, frame, counter) + 1;
                    self.set_int(tir, frame, counter, n);
                    if n as u64 > tir.max_repeat || self.fuel.get() < 0 {
                        return fail(tir.texts[msg as usize].as_str());
                    }
                }
                Inst::Dup { src } => l.dup_at(tir.ty(src), frame.at(tir, src)),
                Inst::Drop { src } => l.drop_value(tir.ty(src), frame.at(tir, src)),
                Inst::DropField { src, field } => {
                    self.drop_part(tir, frame, Part { reg: src, field })
                }
                // It runs no flow from another: never too deep.
                Inst::Deep { .. } => {}
                ref other => panic!("the reference interpreter does not run {other:?}"),
            }
        }
        Ok(())
    }

    fn text(&self, tir: &Tir, frame: &mut Frame, r: Reg) -> String {
        // SAFETY: a text.
        unsafe { (*(frame.at(tir, r) as *const Text)).as_str().to_string() }
    }

    fn put_text(&self, tir: &Tir, frame: &mut Frame, r: Reg, s: &str) {
        // SAFETY: room for a text, holding nothing to drop.
        unsafe { std::ptr::write(frame.at(tir, r) as *mut Text, Text::from(s)) }
    }

    /// A new list of texts in register `r`.
    fn put_texts(&self, tir: &Tir, frame: &mut Frame, r: Reg, items: Vec<String>) {
        // SAFETY: a new block, of room for the texts.
        unsafe {
            let b = if items.is_empty() {
                Layouts::empty_list_block()
            } else {
                let b = Layouts::new_block(24 + items.len() * 24);
                Layouts::set_list_len_cap(b, items.len(), items.len());
                for (k, t) in items.iter().enumerate() {
                    std::ptr::write(b.add(24 + k * 24) as *mut Text, Text::from(t.as_str()));
                }
                b
            };
            wr_ptr(frame.at(tir, r), b);
        }
    }

    /// The kernel functions the hand-written cases and the programs of the
    /// repository need most: each gives a new value.
    fn kernel(
        &self,
        tir: &Tir,
        frame: &mut Frame,
        f: KFn,
        dst: Reg,
        args: u32,
    ) -> Result<(), Halt> {
        let l = self.layouts;
        let a = &tir.lists[args as usize];
        let first_char = |s: &str| s.chars().next();
        match f {
            KFn::Concat => {
                let s = self.text(tir, frame, a[0]) + &self.text(tir, frame, a[1]);
                self.put_text(tir, frame, dst, &s);
            }
            KFn::Trim | KFn::Lower | KFn::Upper => {
                let s = self.text(tir, frame, a[0]);
                let s = match f {
                    KFn::Trim => s.trim().to_string(),
                    KFn::Lower => s.to_lowercase(),
                    _ => s.to_uppercase(),
                };
                self.put_text(tir, frame, dst, &s);
            }
            KFn::StartsWith | KFn::EndsWith | KFn::Contains => {
                let (x, y) = (self.text(tir, frame, a[0]), self.text(tir, frame, a[1]));
                let v = match f {
                    KFn::StartsWith => x.starts_with(&y),
                    KFn::EndsWith => x.ends_with(&y),
                    _ => x.contains(&y),
                };
                self.set_bool(tir, frame, dst, v);
            }
            KFn::IsLetter | KFn::IsNumeric | KFn::IsMark => {
                let c = first_char(&self.text(tir, frame, a[0]));
                let v = match f {
                    KFn::IsLetter => c.is_some_and(char::is_alphabetic),
                    KFn::IsNumeric => c.is_some_and(char::is_numeric),
                    _ => false,
                };
                self.set_bool(tir, frame, dst, v);
            }
            KFn::TextOf => {
                let p = frame.at(tir, a[0]);
                // SAFETY: a value of the argument's type.
                let s = unsafe {
                    match &l.get(tir.ty(a[0])).kind {
                        Kind::Integer => (p as *const i64).read().to_string(),
                        Kind::Text => (*(p as *const Text)).as_str().to_string(),
                        Kind::YesNo => if *p != 0 { "yes" } else { "no" }.to_string(),
                        Kind::Choice { options } => {
                            let w = (p as *const u64).read();
                            options[(w >> 1) as usize].as_str().to_string()
                        }
                        _ => panic!("`text_of` of this type"),
                    }
                };
                self.put_text(tir, frame, dst, &s);
            }
            KFn::PartText => {
                let s = self.text(tir, frame, a[0]);
                let (from, to) = (self.int(tir, frame, a[1]), self.int(tir, frame, a[2]));
                let n = s.chars().count() as i64;
                let (from, to) = (from.max(1), to.min(n));
                let part: String = if from > to {
                    String::new()
                } else {
                    s.chars()
                        .skip(from as usize - 1)
                        .take((to - from + 1) as usize)
                        .collect()
                };
                self.put_text(tir, frame, dst, &part);
            }
            KFn::CharacterOf => {
                let n = self.int(tir, frame, a[0]);
                let c = u32::try_from(n).ok().and_then(char::from_u32);
                match c {
                    Some(c) => self.put_text(tir, frame, dst, &c.to_string()),
                    None => return Err(Halt::Fail("not a character".into())),
                }
            }
            KFn::Characters => {
                let s = self.text(tir, frame, a[0]);
                self.put_texts(tir, frame, dst, s.chars().map(String::from).collect());
            }
            KFn::Keys => {
                // SAFETY: a table's word.
                let b = unsafe { (frame.at(tir, a[0]) as *const *mut u8).read() };
                if let Kind::Table {
                    keys: crate::types::Keys::Integer,
                    ..
                } = l.get(tir.ty(a[0])).kind
                {
                    let mut keys = unsafe { Layouts::table_key_ints(b) };
                    keys.sort_unstable();
                    // SAFETY: a new block, of room for the integers.
                    unsafe {
                        let nb = if keys.is_empty() {
                            Layouts::empty_list_block()
                        } else {
                            let nb = Layouts::new_block(24 + keys.len() * 8);
                            Layouts::set_list_len_cap(nb, keys.len(), keys.len());
                            for (k, n) in keys.iter().enumerate() {
                                (nb.add(24 + k * 8) as *mut i64).write(*n);
                            }
                            nb
                        };
                        wr_ptr(frame.at(tir, dst), nb);
                    }
                    return Ok(());
                }
                let mut keys = unsafe { Layouts::table_keys(b) };
                keys.sort();
                self.put_texts(tir, frame, dst, keys);
            }
            KFn::First | KFn::Last => {
                let Kind::List { item } = l.get(tir.ty(a[0])).kind else {
                    panic!("a list")
                };
                let b = self.list_block(tir, frame, a[0]);
                // SAFETY: a list's block; the item copied, one more count.
                unsafe {
                    let (len, _) = Layouts::list_len_cap(b);
                    if len == 0 {
                        return Err(Halt::Fail("an empty list".into()));
                    }
                    let k = if f == KFn::First { 0 } else { len - 1 };
                    let size = self.size(item);
                    l.copy(item, b.add(24 + k * size), frame.at(tir, dst));
                }
            }
            KFn::SetItem => {
                let ty = tir.ty(a[0]);
                let Kind::List { item } = l.get(ty).kind else {
                    panic!("a list")
                };
                let size = self.size(item);
                let x = self.list_block(tir, frame, a[0]);
                let i = self.int(tir, frame, a[1]);
                // SAFETY: a list's block, handed over; a new one with a
                // count more of each item, the value given copied in.
                unsafe {
                    let n = Layouts::list_len_cap(x).0;
                    if i < 1 || i as u64 > n as u64 {
                        l.drop_value(ty, frame.at(tir, a[0]));
                        return Err(Halt::Fail(crate::runtime::says::no_item(i, n)));
                    }
                    let b = Layouts::new_block(24 + n * size);
                    Layouts::set_list_len_cap(b, n, n);
                    for k in 0..n {
                        let from = match k as i64 == i - 1 {
                            true => frame.at(tir, a[2]) as *const u8,
                            false => x.add(24 + k * size) as *const u8,
                        };
                        l.copy(item, from, b.add(24 + k * size));
                    }
                    l.release_block(ty, x);
                    wr_ptr(frame.at(tir, dst), b);
                }
            }
            KFn::ListConcat => {
                let ty = tir.ty(dst);
                let Kind::List { item } = l.get(ty).kind else {
                    panic!("a list")
                };
                let size = self.size(item);
                let x = self.list_block(tir, frame, a[0]);
                let y = self.list_block(tir, frame, a[1]);
                // SAFETY: lists' blocks; a new one with a count more of
                // each item.
                unsafe {
                    let (n, m) = (Layouts::list_len_cap(x).0, Layouts::list_len_cap(y).0);
                    let b = if n + m == 0 {
                        Layouts::empty_list_block()
                    } else {
                        let b = Layouts::new_block(24 + (n + m) * size);
                        Layouts::set_list_len_cap(b, n + m, n + m);
                        for k in 0..n {
                            l.copy(item, x.add(24 + k * size), b.add(24 + k * size));
                        }
                        for k in 0..m {
                            l.copy(item, y.add(24 + k * size), b.add(24 + (n + k) * size));
                        }
                        b
                    };
                    wr_ptr(frame.at(tir, dst), b);
                }
            }
            other => panic!("the reference interpreter does not run kernel {other:?}"),
        }
        Ok(())
    }

    /// The table in `tp`, made held once: copied when it is not (a claim of
    /// `once` is checked).
    unsafe fn unique_table(
        &self,
        item: TypeId,
        t: TypeId,
        tp: *mut *mut u8,
        once: bool,
    ) -> *mut u8 {
        // SAFETY: a table's word.
        unsafe {
            let b = tp.read();
            let n = Layouts::count_of(b);
            if once {
                assert_eq!(
                    n, 1,
                    "a table changed in place as held once is held {n} times"
                );
            }
            if n == 1 {
                return b;
            }
            let copy = self.layouts.table_copy(item, b);
            self.layouts.release_block(t, b);
            wr_ptr(tp as *mut u8, copy);
            copy
        }
    }

    unsafe fn record(&self, tir: &Tir, frame: &mut Frame, dst: Reg, rec: u32) {
        let l = self.layouts;
        let info = &tir.records[rec as usize];
        let ty = tir.ty(dst);
        // SAFETY: the values given are moved into the record.
        unsafe {
            let (body, base) = match (&l.get(ty).kind, info.option) {
                (Kind::Record { body, boxed: false }, _) => {
                    let p = frame.at(tir, dst);
                    std::ptr::write_bytes(p, 0, body.size);
                    (body, p)
                }
                (Kind::Record { body, boxed: true }, _) => {
                    let b = Layouts::new_block(8 + body.size);
                    wr_ptr(frame.at(tir, dst), b);
                    (body, b.add(8))
                }
                (Kind::Variant(v), Some(o)) if v.in_place => {
                    // The option word, then its body, every byte of the
                    // value written.
                    let ob = &v.options[o as usize].body;
                    let p = frame.at(tir, dst);
                    std::ptr::write_bytes(p, 0, ob.size);
                    (p as *mut u64).write(v.option_word(o));
                    (ob, p)
                }
                (Kind::Variant(v), Some(o)) => {
                    let ob = &v.options[o as usize].body;
                    if ob.fields.is_empty()
                        && let Some(b) = l.option_block(ty, o as usize)
                    {
                        wr_ptr(frame.at(tir, dst), b);
                        return;
                    }
                    let b = Layouts::new_block(8 + ob.size);
                    (b.add(8) as *mut u64).write(o as u64);
                    wr_ptr(frame.at(tir, dst), b);
                    (ob, b.add(8))
                }
                _ => panic!("a record"),
            };
            for (f, v) in body.fields.iter().zip(info.values.iter()) {
                match v {
                    Some(r) => {
                        let size = self.size(f.ty);
                        let src = frame.at(tir, *r);
                        std::ptr::copy(src, base.add(f.offset), size);
                    }
                    None => {
                        l.missing_at(f.ty, base.add(f.offset));
                        Layouts::put_bit(base.add(body.absent), f.bit.expect("optional"), true);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn with(
        &self,
        tir: &Tir,
        frame: &mut Frame,
        dst: Reg,
        src: Reg,
        field: u32,
        val: Reg,
        once: bool,
    ) {
        let l = self.layouts;
        let ty = tir.ty(src);
        let Kind::Record { body, boxed } = &l.get(ty).kind else {
            panic!("a record")
        };
        let f = &body.fields[field as usize];
        let size = self.size(f.ty);
        // SAFETY: `src` and `val` are given: moved into `dst`.
        unsafe {
            let base = if *boxed {
                let b = (frame.at(tir, src) as *const *mut u8).read();
                let n = Layouts::count_of(b);
                if once {
                    assert_eq!(
                        n, 1,
                        "a record changed in place as held once is held {n} times"
                    );
                }
                let b = if n == 1 {
                    b
                } else {
                    let copy = Layouts::new_block(8 + body.size);
                    l.copy_body(body, b.add(8), copy.add(8));
                    l.release_block(ty, b);
                    copy
                };
                wr_ptr(frame.at(tir, dst), b);
                b.add(8)
            } else {
                if dst != src {
                    let s = frame.at(tir, src);
                    std::ptr::copy(s, frame.at(tir, dst), body.size);
                }
                frame.at(tir, dst)
            };
            let v = frame.at(tir, val);
            let mut tmp = vec![0u64; size.div_ceil(8).max(1)];
            std::ptr::copy_nonoverlapping(v, tmp.as_mut_ptr() as *mut u8, size);
            l.drop_value(f.ty, base.add(f.offset));
            std::ptr::copy_nonoverlapping(tmp.as_ptr() as *const u8, base.add(f.offset), size);
            if let Some(bit) = f.bit {
                Layouts::put_bit(base.add(body.absent), bit, false);
            }
        }
    }

    unsafe fn push(&self, tir: &Tir, frame: &mut Frame, list: Reg, val: Reg, once: bool) {
        let l = self.layouts;
        let ty = tir.ty(list);
        let Kind::List { item } = l.get(ty).kind else {
            panic!("a list")
        };
        let size = self.size(item);
        // SAFETY: the list and the value are given; the list's word is
        // written back.
        unsafe {
            let lp = frame.at(tir, list) as *mut *mut u8;
            let b = lp.read();
            let empty = b == Layouts::empty_list_block();
            let n = if empty {
                isize::MAX
            } else {
                Layouts::count_of(b)
            };
            if once {
                assert_eq!(
                    n, 1,
                    "a list changed in place as held once is held {n} times"
                );
            }
            let (len, cap) = Layouts::list_len_cap(b);
            let b = if n == 1 && len < cap {
                b
            } else {
                let new_cap = (len * 2).max(4);
                let nb = Layouts::new_block(24 + new_cap * size);
                if n == 1 {
                    std::ptr::copy_nonoverlapping(b.add(24), nb.add(24), len * size);
                    Layouts::free_raw(b, 24 + cap * size);
                } else {
                    for k in 0..len {
                        l.copy(item, b.add(24 + k * size), nb.add(24 + k * size));
                    }
                    if !empty {
                        l.release_block(ty, b);
                    }
                }
                Layouts::set_list_len_cap(nb, len, new_cap);
                nb
            };
            std::ptr::copy_nonoverlapping(frame.at(tir, val), b.add(24 + len * size), size);
            Layouts::set_list_len_cap(b, len + 1, Layouts::list_len_cap(b).1);
            wr_ptr(lp as *mut u8, b);
        }
    }

    /// `Reserve`: the empty list made a block of the room, a list held once
    /// moved to a block with the room, one held more than once left alone.
    unsafe fn reserve(
        &self,
        tir: &Tir,
        frame: &mut Frame,
        list: Reg,
        lo: i64,
        hi: i64,
        times: u32,
    ) {
        let l = self.layouts;
        let Kind::List { item } = l.get(tir.ty(list)).kind else {
            panic!("a list")
        };
        let size = self.size(item);
        let more = reserve_count(lo, hi, times, size);
        // SAFETY: the list is given; its word is written back.
        unsafe {
            let lp = frame.at(tir, list) as *mut *mut u8;
            let b = lp.read();
            let empty = b == Layouts::empty_list_block();
            if more == 0 || (!empty && Layouts::count_of(b) != 1) {
                return;
            }
            let (len, cap) = Layouts::list_len_cap(b);
            if cap - len >= more {
                return;
            }
            let nb = Layouts::new_block(24 + (len + more) * size);
            if !empty {
                std::ptr::copy_nonoverlapping(b.add(24), nb.add(24), len * size);
                Layouts::free_raw(b, 24 + cap * size);
            }
            Layouts::set_list_len_cap(nb, len, len + more);
            wr_ptr(lp as *mut u8, nb);
        }
    }
}

/// The key at `p` of a table keyed by `keys`.
///
/// # Safety
/// `p` is the register of such a key.
unsafe fn key_at<'a>(p: *mut u8, keys: crate::types::Keys) -> crate::typed::TKey<'a> {
    // SAFETY: as the caller promises.
    unsafe {
        match keys {
            crate::types::Keys::Text => crate::typed::TKey::Text(&*(p as *const Text)),
            crate::types::Keys::Integer => crate::typed::TKey::Int((p as *const i64).read()),
        }
    }
}
