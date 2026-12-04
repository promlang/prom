//! Typed native code (spec/typed.md §6.2, §6.2.1; M9 T7):
//! `PROM_ENGINE=native`.
//!
//! Each flow the typed engine runs typed is compiled from its TIR to
//! machine code with Cranelift ([`codegen`]). The code runs on the typed
//! engine's frames (each register at the offset lowering gave it, holding
//! its type's layout), so an instruction it does not compile is run on the
//! same frame by the typed engine's function for it ([`Runtime::t_inst`]),
//! and a flow it does not compile runs on the typed engine (or, by the rule
//! of W0280, on the dynamic one) when a compiled flow runs it.
//!
//! - **Calls** (§5.1). A flow's code is `status f(ctx, env, frame, out)`:
//!   the caller pushes the callee's frame on the engine's stack ([`NStack`],
//!   a bump of a pointer), copies the values given into the callee's
//!   inputs (those it borrows stay the caller's, those it takes are its),
//!   and calls it through the callee's [`Env`]; the callee writes what it
//!   gives through `out` and returns 0, or 1 once it failed (the failure in
//!   [`Ctx::halt`]), having dropped what it held. Failures are returned,
//!   never unwound.
//! - **No addresses in the code.** The kernel's functions, the flows run,
//!   the constants that hold pointers and the empty list are all reached
//!   through the context and the flow's `Env`, so the same bytes are kept
//!   in `.prom-cache/native/` and written into executables by `prom build`
//!   (the default), with no relocation.
//! - **One program per project**: on the first run on the engine, every
//!   flow is compiled, on threads, or found in the cache (by a fingerprint
//!   of its TIR, under a key naming the build of prom, the target, the
//!   code generator's settings and the layouts of the project's types), or
//!   in the table of the executable `prom build` made.

use super::*;
use crate::cache::{build_key, entry_path, read_entry, write_entry};
use crate::runtime::tir::Inst;
use crate::typed::Ptr;
use cranelift_codegen::Context;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::UserFuncName;
use cranelift_codegen::isa::{OwnedTargetIsa, TargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Module, default_libcall_names};
use std::any::Any;
use std::ffi::c_void;
use std::hash::{Hash, Hasher};
use std::mem::offset_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

mod codegen;

/// A word kept as it is, pointers with their provenance.
type W = std::mem::MaybeUninit<u64>;

/// A flow's code: `(ctx, env, frame, out) -> status` (0: it gave its value
/// through `out`; 1: it failed, [`Ctx::halt`] says why).
pub(crate) type TFn = unsafe extern "C" fn(*mut Ctx, *const Env, *mut u8, *mut u8) -> i64;

/// What generated code and the kernel share while compiled flows run.
#[repr(C)]
pub(crate) struct Ctx {
    stack: *mut NStack,
    depth: *mut usize,
    empty_list: *mut u8,
    /// The kernel's functions, by [`K`].
    kernel: [*const u8; NK],
    rt: *mut c_void,
    prog: *const Program,
    native: *const Native,
    /// Why the flow failed (status 1).
    halt: Option<Halt>,
    /// A panic in the kernel, carried over the generated code.
    panic: Option<Box<dyn Any + Send>>,
}

pub(super) const CTX_STACK: i32 = offset_of!(Ctx, stack) as i32;
pub(super) const CTX_DEPTH: i32 = offset_of!(Ctx, depth) as i32;
pub(super) const CTX_EMPTY_LIST: i32 = offset_of!(Ctx, empty_list) as i32;
pub(super) const CTX_KERNEL: i32 = offset_of!(Ctx, kernel) as i32;

/// The frames of compiled flows: chunks of words that never move, the
/// top and the end of the current one read and written by generated code.
#[repr(C)]
pub(crate) struct NStack {
    cur: *mut u64,
    end: *mut u64,
    chunks: Vec<(*mut u64, usize)>,
}

pub(super) const STACK_CUR: i32 = offset_of!(NStack, cur) as i32;
pub(super) const STACK_END: i32 = offset_of!(NStack, end) as i32;

impl Default for NStack {
    fn default() -> Self {
        NStack {
            cur: std::ptr::null_mut(),
            end: std::ptr::null_mut(),
            chunks: vec![],
        }
    }
}

impl Drop for NStack {
    fn drop(&mut self) {
        for &(c, n) in &self.chunks {
            // SAFETY: made by `new_chunk`, of `n` words; no frame is used.
            drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(c, n)) });
        }
    }
}

fn new_chunk(words: usize) -> (*mut u64, usize) {
    let n = (1usize << 16).max(words);
    (
        Box::into_raw(vec![0u64; n].into_boxed_slice()) as *mut u64,
        n,
    )
}

/// What a flow's code is called with: its code, the size of its frame,
/// its constants and the flows it runs.
#[repr(C)]
pub(crate) struct Env {
    /// A [`TFn`]: [`k_interpreted`] until the flow's code is ready.
    code: AtomicUsize,
    words: u64,
    pool: *const W,
    /// For each `Call` of the flow, the callee's `Env`.
    callees: *const *const Env,
    /// The flow's number in [`Program::flows`].
    flow: u32,
    /// Whether `code` is the flow's machine code (else a function that runs
    /// it on the typed or the dynamic engine).
    compiled: AtomicBool,
}

impl Env {
    fn code(&self) -> Option<TFn> {
        if !self.compiled.load(Ordering::Acquire) {
            return None;
        }
        let f = self.code.load(Ordering::Acquire) as *const u8;
        // SAFETY: set from a `TFn` (`install`).
        Some(unsafe { std::mem::transmute::<*const u8, TFn>(f) })
    }

    /// From now on, the flow runs on `f`.
    fn install(&self, f: TFn) {
        self.code.store(f as usize, Ordering::Release);
        self.compiled.store(true, Ordering::Release);
    }
}

pub(super) const ENV_CODE: i32 = offset_of!(Env, code) as i32;
pub(super) const ENV_WORDS: i32 = offset_of!(Env, words) as i32;
pub(super) const ENV_POOL: i32 = offset_of!(Env, pool) as i32;
pub(super) const ENV_CALLEES: i32 = offset_of!(Env, callees) as i32;

/// The words of a flow's constants that hold pointers ([`codegen::pool_of`]).
pub(super) struct Pool {
    words: Vec<W>,
    /// For each constant in the pool: its first word and how many.
    at: Vec<Option<(usize, usize)>>,
}

/// The compiled flows of a project (kept with it, `Shapes`).
pub(crate) struct Native {
    envs: Box<[Env]>,
    // Kept: the envs point into them.
    #[allow(dead_code)]
    callees: Vec<Box<[*const Env]>>,
    #[allow(dead_code)]
    pools: Vec<Pool>,
    /// Each flow's instructions, all blocks in turn: an instruction the
    /// code runs through the kernel is found by its number here.
    insts: Vec<Box<[Inst]>>,
    module: Mutex<Option<JITModule>>,
    /// The thread compiling the code, while it does ([`compile_program`]).
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Set to stop compiling (the project is going).
    stop: AtomicBool,
    /// Set once every flow's code is in place.
    ready: AtomicBool,
}

// SAFETY: nothing in it changes once it is made; the code is read-only.
unsafe impl Send for Native {}
// SAFETY: as above.
unsafe impl Sync for Native {}

impl Drop for Native {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let worker = self
            .worker
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(w) = worker {
            let _ = w.join();
        }
        let module = self
            .module
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(m) = module {
            // SAFETY: the project that holds this is going: none of its runs
            // is running.
            unsafe { m.free_memory() };
        }
    }
}

// ----- the kernel -----

/// The kernel's functions generated code calls, by number (the order of
/// [`kernel_table`] and [`KERNEL_SIGS`]).
#[derive(Clone, Copy, Debug)]
#[repr(u8)]
pub(super) enum K {
    Slow,
    Unwind,
    Fail,
    TooDeep,
    End,
    Switch,
    Grow,
    Free,
    TextDrop,
    TextEq,
    TextLen,
    Ptr,
    PartText,
    CharTest,
    TextTest,
    Concat,
    NewBlock,
    Widen,
    Push,
    TableGet,
    TableHas,
}

const NK: usize = 21;

/// For each [`K`]: how many words it takes, and whether it gives one.
pub(super) const KERNEL_SIGS: [(usize, bool); NK] = [
    (4, true),  // Slow (ctx, env, fr, inst)
    (4, false), // Unwind (ctx, env, fr, unwind)
    (5, false), // Fail (ctx, env, what, a, b)
    (3, false), // TooDeep (ctx, env, fr)
    (4, false), // End (ctx, env, fr, block)
    (5, true),  // Switch (ctx, env, fr, src, table)
    (2, true),  // Grow (stack, words)
    (3, false), // Free (ctx, type, block)
    (1, false), // TextDrop (text)
    (2, true),  // TextEq (a, b)
    (1, true),  // TextLen (text)
    (4, false), // Ptr (ctx, how, word, type)
    (4, false), // PartText (dst, text, from, to)
    (2, true),  // CharTest (text, f)
    (3, true),  // TextTest (a, b, f)
    (3, false), // Concat (dst, a, b)
    (1, true),  // NewBlock (size)
    (5, false), // Widen (ctx, from type, to type, src, dst)
    (4, false), // Push (ctx, list type, list word, value)
    (5, false), // TableGet (ctx, table type << 32 | result type, table, key, dst)
    (4, true),  // TableHas (ctx, item type, table, key)
];

fn kernel_table() -> [*const u8; NK] {
    [
        k_slow as *const u8,
        k_unwind as *const u8,
        k_fail as *const u8,
        k_too_deep as *const u8,
        k_end as *const u8,
        k_switch as *const u8,
        k_grow as *const u8,
        k_free as *const u8,
        k_text_drop as *const u8,
        k_text_eq as *const u8,
        k_text_len as *const u8,
        k_ptr as *const u8,
        k_part_text as *const u8,
        k_char_test as *const u8,
        k_text_test as *const u8,
        k_concat as *const u8,
        k_new_block as *const u8,
        k_widen as *const u8,
        k_push as *const u8,
        k_table_get as *const u8,
        k_table_has as *const u8,
    ]
}

/// The failures generated code makes ([`k_fail`]), with today's messages.
pub(super) mod fail {
    /// `number too large`.
    pub const TOO_LARGE: i64 = 0;
    /// Flows run each other too deep (a flow run in place, `Inst::Deep`).
    pub const DEEP: i64 = 6;
    /// `no item number {a}: the list has {b} item(s)...`.
    pub const INDEX: i64 = 1;
    /// The flow's text `a`.
    pub const TEXT: i64 = 2;
    /// A value the checker found is there is missing (spec/typed.md §6.6).
    pub const THERE: i64 = 3;
    /// A field of an option of a choice with fields read on another
    /// option: register `a`, option and field in `b`.
    pub const OPTION: i64 = 4;
    /// `div` (`a` 0) or `rem` (1) by zero.
    pub const DIV_ZERO: i64 = 5;
}

/// What a kernel function works on.
struct On<'k> {
    c: &'k mut Ctx,
    rt: &'k mut Runtime<'static, 'static>,
    prog: &'static Program,
    native: &'static Native,
    k: usize,
}

impl On<'_> {
    fn flow(&self) -> &'static Flow {
        &self.prog.flows[self.k]
    }
}

/// # Safety
///
/// `ctx` and `env` are those generated code was called with.
unsafe fn on<'k>(ctx: *mut Ctx, env: *const Env) -> On<'k> {
    // SAFETY: as the caller promises: the context `Runtime::tn_call` made,
    // whose runtime, program and code outlive the call, and nothing else
    // uses the runtime meanwhile.
    unsafe {
        let c = &mut *ctx;
        let rt = &mut *(c.rt as *mut Runtime<'static, 'static>);
        On {
            prog: &*c.prog,
            native: &*c.native,
            k: if env.is_null() {
                0
            } else {
                (*env).flow as usize
            },
            rt,
            c,
        }
    }
}

/// Runs `f`, a failure kept in the context (status 1), a panic carried.
fn status(c: &mut Ctx, f: impl FnOnce() -> Result<(), Halt>) -> i64 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => 0,
        Ok(Err(h)) => {
            c.halt = Some(h);
            1
        }
        Err(p) => {
            c.panic = Some(p);
            1
        }
    }
}

/// Runs instruction `i` of the flow on its frame, as the typed engine does.
unsafe extern "C" fn k_slow(ctx: *mut Ctx, env: *const Env, fr: *mut u8, i: u64) -> i64 {
    // SAFETY: called by generated code with its context and env.
    let o = unsafe { on(ctx, env) };
    let fl = o.flow();
    let inst = &o.native.insts[o.k][i as usize];
    let (rt, prog) = (o.rt, o.prog);
    status(o.c, || rt.tn_inst(prog, fl, fr, inst))
}

/// Drops what unwind `u` of the flow says it holds.
unsafe extern "C" fn k_unwind(ctx: *mut Ctx, env: *const Env, fr: *mut u8, u: u64) {
    // SAFETY: as above.
    let o = unsafe { on(ctx, env) };
    if o.c.panic.is_some() {
        return;
    }
    let fl = o.flow();
    let (rt, prog) = (o.rt, o.prog);
    let _ = status(o.c, || {
        for p in fl.tir.unwinds[u as usize].iter() {
            rt.t_drop_part(prog, fl, fr, *p);
        }
        Ok(())
    });
}

/// Fails with the message of `what` ([`fail`]).
unsafe extern "C" fn k_fail(ctx: *mut Ctx, env: *const Env, what: i64, a: i64, b: i64) {
    // SAFETY: as above.
    let o = unsafe { on(ctx, env) };
    let fl = o.flow();
    let l = &o.prog.layouts;
    let msg = match what {
        fail::TOO_LARGE => "number too large".to_string(),
        fail::INDEX => format!("no item number {a}: the list has {b} item(s), numbered from 1"),
        fail::TEXT => fl.tir.texts[a as usize].to_string(),
        fail::THERE => "a value the checker found is there is missing".to_string(),
        fail::DIV_ZERO => format!("`{}`: division by zero", if a == 0 { "div" } else { "rem" }),
        fail::DEEP => return o.c.halt = Some(too_deep()),
        fail::OPTION => {
            let Kind::Variant(v) = &l.get(fl.ty(a as Reg)).kind else {
                unreachable!("a choice with fields")
            };
            let opt = &v.options[(b >> 32) as usize];
            let f = &opt.body.fields[(b & 0xffff_ffff) as usize];
            format!(
                "cannot read `.{}`: the value is not `{}`",
                f.name.as_str(),
                opt.name.as_str()
            )
        }
        _ => unreachable!("a failure of generated code"),
    };
    o.c.halt = Some(Halt::Error(msg));
}

/// Too deep: the inputs the flow takes are dropped, and it fails.
unsafe extern "C" fn k_too_deep(ctx: *mut Ctx, env: *const Env, fr: *mut u8) {
    // SAFETY: as above.
    let o = unsafe { on(ctx, env) };
    let fl = o.flow();
    let l = &o.prog.layouts;
    let _ = status(o.c, || {
        drop_taken_inputs(l, fl, fr);
        Err(too_deep())
    });
}

/// Drops the inputs flow `fl` takes (owns), on frame `fr`.
fn drop_taken_inputs(l: &Layouts, fl: &Flow, fr: *mut u8) {
    for &r in &fl.tir.inputs {
        if fl.tir.regs[r as usize].own == Own::Owned {
            // SAFETY: given to the flow, which did not run.
            unsafe { l.drop_value(fl.ty(r), fl.at(fr, r)) };
        }
    }
}

/// The end of block `b` (`stop`, a failure, no `when` matched).
unsafe extern "C" fn k_end(ctx: *mut Ctx, env: *const Env, fr: *mut u8, b: u64) {
    // SAFETY: as above.
    let o = unsafe { on(ctx, env) };
    let fl = o.flow();
    let (rt, prog) = (o.rt, o.prog);
    let _ = status(o.c, || Err(rt.t_end(prog, fl, fr, b as u32)));
}

/// The block a `Switch` on register `src` goes to.
unsafe extern "C" fn k_switch(
    ctx: *mut Ctx,
    env: *const Env,
    fr: *mut u8,
    src: u64,
    table: u64,
) -> i64 {
    // SAFETY: as above.
    let o = unsafe { on(ctx, env) };
    let fl = o.flow();
    let (rt, prog) = (o.rt, o.prog);
    let mut to = 0;
    let st = status(o.c, || {
        to = rt.t_switch(prog, fl, fr, src as Reg, table as u32);
        Ok(())
    });
    if st != 0 {
        // A panic: on to any block, the panic is resumed when the flow
        // returns (generated code goes on to the default).
        return i64::MAX;
    }
    i64::from(to)
}

/// A frame of `words` words in the next chunk of the stack (the current
/// one is full).
unsafe extern "C" fn k_grow(st: *mut NStack, words: u64) -> *mut u8 {
    // SAFETY: the context's stack.
    let s = unsafe { &mut *st };
    let words = words as usize;
    let next = s
        .chunks
        .iter()
        // SAFETY: the end of a chunk.
        .position(|&(p, n)| unsafe { p.add(n) } == s.end)
        .map_or(0, |i| i + 1);
    if next == s.chunks.len() {
        s.chunks.push(new_chunk(words));
    } else if s.chunks[next].1 < words {
        // No frame is in it: a larger one in its place.
        let (old, n) = s.chunks[next];
        // SAFETY: made by `new_chunk`, of `n` words.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(old, n)) });
        s.chunks[next] = new_chunk(words);
    }
    let (p, n) = s.chunks[next];
    // SAFETY: inside the chunk.
    unsafe {
        s.cur = p.add(words);
        s.end = p.add(n);
    }
    p as *mut u8
}

/// Frees block `b` of a value of type `t`, whose last count generated
/// code just gave back.
unsafe extern "C" fn k_free(ctx: *mut Ctx, t: u64, b: *mut u8) {
    // SAFETY: as above.
    let o = unsafe { on(ctx, std::ptr::null()) };
    let l = &o.prog.layouts;
    let _ = status(o.c, || {
        // SAFETY: nothing holds the block any more.
        unsafe { l.free_released(TypeId(t as u32), b) };
        Ok(())
    });
}

unsafe extern "C" fn k_text_drop(p: *mut Text) {
    // SAFETY: a text given back.
    unsafe { std::ptr::drop_in_place(p) };
}

unsafe extern "C" fn k_text_eq(a: *const Text, b: *const Text) -> i64 {
    // SAFETY: two texts of the frame.
    i64::from(unsafe { (*a).same(&*b) })
}

unsafe extern "C" fn k_text_len(p: *const Text) -> i64 {
    // SAFETY: a text of the frame.
    unsafe { (*p).char_len() as i64 }
}

/// [`K::Ptr`]: what generated code does not count itself.
pub(super) mod ptr {
    pub const DUP_EXTRA: i64 = 0;
    pub const DROP_EXTRA: i64 = 1;
    pub const DUP_CHOICE: i64 = 2;
    pub const DROP_CHOICE: i64 = 3;
    pub const DUP_DYN: i64 = 4;
    pub const DROP_DYN: i64 = 5;
}

/// One more count, or one less, of the `extra` word, the choice's word or
/// the `dyn` value at `p` ([`ptr`]).
unsafe extern "C" fn k_ptr(ctx: *mut Ctx, how: i64, p: *mut u8, _: u64) {
    // SAFETY: as above.
    let o = unsafe { on(ctx, std::ptr::null()) };
    let l = &o.prog.layouts;
    let (dup, at) = match how {
        ptr::DUP_EXTRA => (true, Ptr::Extra(0)),
        ptr::DROP_EXTRA => (false, Ptr::Extra(0)),
        ptr::DUP_CHOICE => (true, Ptr::Choice(0)),
        ptr::DROP_CHOICE => (false, Ptr::Choice(0)),
        ptr::DUP_DYN => (true, Ptr::Dyn(0)),
        _ => (false, Ptr::Dyn(0)),
    };
    // SAFETY: such a word or value at `p`.
    let _ = status(o.c, || {
        unsafe { l.count_ptr(at, p, dup) };
        Ok(())
    });
}

/// `part(t, from, to)` of a text, into `dst`.
unsafe extern "C" fn k_part_text(dst: *mut Text, t: *const Text, from: i64, to: i64) {
    let (skip, take) = part_range(from, to);
    // SAFETY: a text of the frame, room for one.
    unsafe { std::ptr::write(dst, (*t).chars_range(skip, skip.saturating_add(take))) };
}

/// `is_letter` (`f` 0), `is_numeric` (1) or `is_mark` (2) of a text.
unsafe extern "C" fn k_char_test(t: *const Text, f: i64) -> i64 {
    let f = match f {
        0 => super::super::code::TextFn::IsLetter,
        1 => super::super::code::TextFn::IsNumeric,
        _ => super::super::code::TextFn::IsMark,
    };
    // SAFETY: a text of the frame.
    i64::from(char_test(f, unsafe { &*t }))
}

/// `starts_with` (`f` 0), `ends_with` (1) or `contains` (2) of two texts.
unsafe extern "C" fn k_text_test(a: *const Text, b: *const Text, f: i64) -> i64 {
    // SAFETY: two texts of the frame.
    let (x, y) = unsafe { (&*a, (*b).as_str()) };
    i64::from(match f {
        0 => x.starts_with(y),
        1 => x.ends_with(y),
        _ => x.contains(y),
    })
}

/// `a + b` of two texts, into `dst`.
unsafe extern "C" fn k_concat(dst: *mut Text, a: *const Text, b: *const Text) {
    // SAFETY: two texts of the frame, room for one.
    unsafe {
        let mut t = (*a).clone();
        t.push_str((*b).as_str());
        std::ptr::write(dst, t);
    }
}

/// A new block of `size` bytes, zeroed, counted once.
unsafe extern "C" fn k_new_block(size: u64) -> *mut u8 {
    // SAFETY: a block of the size asked.
    unsafe { Layouts::new_block(size as usize) }
}

/// `add` of the value at `v` to the list of type `t` whose word is at
/// `lp`, when it is not held once or has no room left (`push_item`).
unsafe extern "C" fn k_push(ctx: *mut Ctx, t: u64, lp: *mut *mut u8, v: *const u8) {
    // SAFETY: as above.
    let o = unsafe { on(ctx, std::ptr::null()) };
    let l = &o.prog.layouts;
    // SAFETY: a list of type `t` and a value of its item type, given.
    unsafe { super::push_item(l, TypeId(t as u32), lp, v) }
}

/// `table[key]` into `d` (`super::table_get`): `types` is the table's type,
/// then the result's, 32 bits each.
unsafe extern "C" fn k_table_get(
    ctx: *mut Ctx,
    types: u64,
    b: *mut u8,
    key: *const Text,
    d: *mut u8,
) {
    // SAFETY: as above.
    let o = unsafe { on(ctx, std::ptr::null()) };
    let (table, ty) = (TypeId((types >> 32) as u32), TypeId(types as u32));
    // SAFETY: a table's block, a text, room for the result.
    unsafe { super::table_get(&o.prog.layouts, table, ty, b, &*key, d) }
}

/// Whether table `b` (items of type `t`) has `key`.
unsafe extern "C" fn k_table_has(ctx: *mut Ctx, t: u64, b: *mut u8, key: *const Text) -> i64 {
    // SAFETY: as above.
    let o = unsafe { on(ctx, std::ptr::null()) };
    // SAFETY: a table's block and a text.
    let there = unsafe {
        o.prog
            .layouts
            .table_item(TypeId(t as u32), b, (*key).as_str())
    };
    i64::from(there.is_some())
}

/// The value of type `a` at `src` widened to type `b` at `dst`, then
/// dropped (spec/typed.md §3.5).
unsafe extern "C" fn k_widen(ctx: *mut Ctx, a: u64, b: u64, src: *mut u8, dst: *mut u8) {
    // SAFETY: as above.
    let o = unsafe { on(ctx, std::ptr::null()) };
    let l = &o.prog.layouts;
    let (a, b) = (TypeId(a as u32), TypeId(b as u32));
    // SAFETY: a value of `a` given, room for one of `b`.
    let _ = status(o.c, || {
        unsafe {
            widen::widen_copy(l, a, b, src, dst);
            l.drop_value(a, src);
        }
        Ok(())
    });
}

/// The code of a flow that is not compiled: runs it on the typed engine,
/// or on the dynamic one (W0280, `together`), on the frame the caller made.
unsafe extern "C" fn k_interpreted(
    ctx: *mut Ctx,
    env: *const Env,
    fr: *mut u8,
    out: *mut u8,
) -> i64 {
    // SAFETY: as above.
    let o = unsafe { on(ctx, env) };
    let fl = o.flow();
    let (rt, prog) = (o.rt, o.prog);
    status(o.c, || rt.tn_interpreted(prog, fl, fr, out))
}

impl<'p> Runtime<'p, '_> {
    /// An instruction run through the kernel: as the typed engine runs it.
    fn tn_inst(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        i: &Inst,
    ) -> Result<(), Halt> {
        let l = &prog.layouts;
        match *i {
            Inst::Convert {
                dst,
                src,
                how: Conv::Widen,
                ..
            } if widen::widens_natively(l, fl.ty(src), fl.ty(dst)) => {
                // Given its value: copied widened, then dropped.
                // SAFETY: a value of `src`'s type, room for `dst`'s.
                unsafe {
                    let s = fl.at(fr, src);
                    widen::widen_copy(l, fl.ty(src), fl.ty(dst), s, fl.at(fr, dst));
                    l.drop_value(fl.ty(src), s);
                }
                Ok(())
            }
            _ => self.t_inst(prog, fl, fr, i),
        }
    }

    /// Runs a flow that is not compiled on the frame a compiled caller
    /// made for it (its inputs set): what `Call` does on the typed engine.
    fn tn_interpreted(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        out: *mut u8,
    ) -> Result<(), Halt> {
        let l = &prog.layouts;
        let tir = &fl.tir;
        if !fl.runs_typed() {
            // On the dynamic engine: the values given as `Value`s.
            let mut values = Vec::with_capacity(tir.inputs.len());
            for &r in &tir.inputs {
                let (ty, p) = (fl.ty(r), fl.at(fr, r));
                // SAFETY: a value of the input's type, given or lent.
                unsafe {
                    values.push(Some(l.to_dyn_in(ty, p, Some(&mut self.tvm.cx))));
                    if tir.regs[r as usize].own == Own::Owned {
                        l.drop_value(ty, p);
                    }
                }
            }
            let id = self.p.shapes.ir.id(tir.module, tir.decl);
            let ir = self.ir_of(id, tir.module, tir.decl);
            let Decl::Flow(flow) = &self.p.modules[tir.module].ast.decls[tir.decl] else {
                unreachable!("a flow")
            };
            let v = self.vm_enter(ir, flow, values)?;
            let size = l.get(tir.gives).size;
            // SAFETY: room for the value the flow gives, zeroed first.
            unsafe {
                std::ptr::write_bytes(out, 0, size);
                if let Err(e) = l.adopt_in(tir.gives, &v, out, Some(&mut self.tvm.cx)) {
                    l.drop_value(tir.gives, out);
                    return Err(Halt::Error(format!(
                        "flow `{}` gave a value of another type: {e}",
                        flow.name.name
                    )));
                }
            }
            return Ok(());
        }
        if self.depth >= MAX_DEPTH {
            drop_taken_inputs(l, fl, fr);
            return Err(too_deep());
        }
        for &(from, to) in fl.zero.iter() {
            // SAFETY: inside the frame.
            unsafe { std::ptr::write_bytes(fr.add(from as usize), 0, (to - from) as usize) };
        }
        self.depth += 1;
        let r = self.t_exec(prog, fl, fr, 0);
        self.depth -= 1;
        let src = r?;
        // SAFETY: `Ret` gave its value away: it is the caller's now.
        unsafe { copy_bytes(out, fl.at(fr, src), fl.slot(src).size as usize) };
        Ok(())
    }

    /// The compiled flows of the project, compiled the first time.
    pub(in crate::runtime) fn tn_native(&self, prog: &'p Program) -> &'p Native {
        self.p.shapes.typed_native.get_or_init(|| {
            // The code is kept apart for a project that says so (the
            // selfhost programs), else where the process says.
            let root = match self.p.shapes.code_cache() {
                Some(root) => Some(root.to_path_buf()),
                None => super::super::native::cache_root(),
            };
            compile_program(prog, background(), root)
        })
    }

    /// Runs flow `fl` (its frame `fr` made, its inputs set) on its machine
    /// code when the engine is `native` and the flow is compiled:
    /// what it gives at `out`. `None` when the typed engine is to run it.
    pub(super) fn tn_run(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        out: *mut u8,
    ) -> Option<Result<(), Halt>> {
        if self.engine != Engine::Native {
            return None;
        }
        let native = self.tn_native(prog);
        // SAFETY: a flow of the program.
        let k = unsafe { (fl as *const Flow).offset_from(prog.flows.as_ptr()) } as usize;
        let env = &native.envs[k];
        let code = env.code()?;
        let rt: *mut Runtime = self;
        // SAFETY: the stack and the depth are the runtime's, which outlives
        // the call; generated code and the kernel are the only ones to use
        // the runtime meanwhile.
        let mut ctx = unsafe {
            Ctx {
                stack: std::ptr::addr_of_mut!((*rt).tvm.native),
                depth: std::ptr::addr_of_mut!((*rt).depth),
                empty_list: Layouts::empty_list_block(),
                kernel: kernel_table(),
                rt: rt as *mut c_void,
                prog,
                native,
                halt: None,
                panic: None,
            }
        };
        // SAFETY: the code of flow `k`, called as it was compiled to be.
        let st = unsafe { code(&mut ctx, env, fr, out) };
        if let Some(p) = ctx.panic.take() {
            std::panic::resume_unwind(p);
        }
        Some(match st {
            0 => Ok(()),
            _ => Err(ctx
                .halt
                .take()
                .unwrap_or_else(|| Halt::Error("compiled code failed without a reason".into()))),
        })
    }
}

// ----- compiling -----

/// The code generator's level (`PROM_NATIVE_OPT`): `none` or `speed` for
/// every flow, or `loops`: `speed` for the flows with a loop, `none` for the
/// others.
fn opt_level() -> &'static str {
    static LEVEL: OnceLock<&'static str> = OnceLock::new();
    LEVEL.get_or_init(|| match std::env::var("PROM_NATIVE_OPT").as_deref() {
        Ok("none") => "none",
        Ok("speed") => "speed",
        Ok("loops") => "loops",
        _ => DEFAULT_OPT,
    })
}

/// Chosen by measuring (spec/typed.md §6.2.1, §4.8).
const DEFAULT_OPT: &str = "loops";

/// Whether flow `fl` is compiled at Cranelift's `speed` level: under
/// `loops`, when some block of it jumps back (a loop).
fn at_speed(fl: &Flow) -> bool {
    opt_level() == "loops"
        && fl.tir.blocks.iter().enumerate().any(|(b, block)| {
            let back = |t: BlockId| t as usize <= b;
            match block.end {
                Term::Jmp(t) => back(t),
                Term::Br { t, f, .. } => back(t) || back(f),
                Term::Switch { table, .. } => {
                    let s = &fl.tir.switches[table as usize];
                    back(s.default) || s.cases.iter().any(|(_, t)| back(*t))
                }
                _ => false,
            }
        })
}

/// The target at Cranelift's `speed` level, for the flows [`at_speed`]
/// picks (made once).
fn speed_isa(pic: bool) -> Option<&'static dyn TargetIsa> {
    static ISAS: [OnceLock<Option<OwnedTargetIsa>>; 2] = [OnceLock::new(), OnceLock::new()];
    ISAS[usize::from(pic)]
        .get_or_init(|| isa_at(pic, "speed").ok())
        .as_deref()
}

/// The target the code is compiled for: this machine.
pub(crate) fn host_isa(pic: bool) -> Result<OwnedTargetIsa, String> {
    let level = match opt_level() {
        "loops" => "none",
        level => level,
    };
    isa_at(pic, level)
}

fn isa_at(pic: bool, level: &str) -> Result<OwnedTargetIsa, String> {
    let mut flags = settings::builder();
    let verify = if cfg!(debug_assertions) {
        "true"
    } else {
        "false"
    };
    for (k, v) in [
        ("opt_level", level),
        ("enable_verifier", verify),
        ("is_pic", if pic { "true" } else { "false" }),
    ] {
        flags.set(k, v).map_err(|e| e.to_string())?;
    }
    cranelift_native::builder()
        .map_err(|e| e.to_string())?
        .finish(settings::Flags::new(flags))
        .map_err(|e| e.to_string())
}

/// The machine code of one flow: no relocations, so it is used as it is.
pub(crate) struct Machine {
    pub align: u64,
    pub bytes: Vec<u8>,
    pub inline: usize,
    pub kernel: usize,
}

impl Machine {
    fn encode(&self) -> Vec<u8> {
        let mut w = crate::cache::bytes::Writer::default();
        w.uint(self.align);
        w.uint(self.inline as u64);
        w.uint(self.kernel as u64);
        w.len(self.bytes.len());
        w.buf.extend_from_slice(&self.bytes);
        w.buf
    }

    fn decode(bytes: &[u8]) -> Option<Machine> {
        let mut r = crate::cache::bytes::Reader::new(bytes);
        let align = r.uint()?;
        let inline = r.uint()? as usize;
        let kernel = r.uint()? as usize;
        let n = usize::try_from(r.uint()?).ok()?;
        let code = r.bytes(n)?.to_vec();
        (r.at_end() && align.is_power_of_two() && align <= 4096 && !code.is_empty()).then_some(
            Machine {
                align,
                bytes: code,
                inline,
                kernel,
            },
        )
    }
}

/// Whether flow `fl` is compiled: it runs typed, without `together`.
fn compiles(fl: &Flow) -> bool {
    fl.mode == Mode::Typed
}

/// Compiles flow `k` of `prog` for `isa`. An error says why it runs on the
/// typed engine instead.
pub(crate) fn generate(
    isa: &dyn TargetIsa,
    prog: &Program,
    k: usize,
    cx: &mut Context,
    fctx: &mut FunctionBuilderContext,
) -> Result<Machine, String> {
    let fl = &prog.flows[k];
    let isa = match at_speed(fl) {
        true => speed_isa(isa.flags().is_pic()).unwrap_or(isa),
        false => isa,
    };
    let pool = codegen::pool_of(&fl.tir.consts);
    cx.clear();
    let cc = isa.default_call_conv();
    cx.func.signature = codegen::flow_signature(cc);
    cx.func.name = UserFuncName::user(1, k as u32);
    let counts = {
        let mut b = FunctionBuilder::new(&mut cx.func, fctx);
        let mut g = codegen::Gen::new(&mut b, fl, prog, &pool, cc);
        g.flow();
        let counts = g.counts;
        b.seal_all_blocks();
        b.finalize(isa.frontend_config());
        counts
    };
    let code = cx
        .compile(isa, &mut ControlPlane::default())
        .map_err(|e| format!("cranelift: {:?}", e.inner))?;
    if !code.buffer.relocs().is_empty() {
        return Err(format!(
            "a relocation of kind {:?}",
            code.buffer.relocs()[0].kind
        ));
    }
    let m = Machine {
        align: u64::from(code.buffer.min_alignment),
        bytes: code.code_buffer().to_vec(),
        inline: counts.inline,
        kernel: counts.kernel,
    };
    cx.clear();
    Ok(m)
}

/// A hasher of 128 bits, fed by `Debug` text.
struct Fp(
    std::collections::hash_map::DefaultHasher,
    std::collections::hash_map::DefaultHasher,
);

impl Fp {
    fn new(what: &str) -> Fp {
        let mut a = std::collections::hash_map::DefaultHasher::new();
        let mut b = std::collections::hash_map::DefaultHasher::new();
        what.hash(&mut a);
        0x9e37_79b9_u32.hash(&mut b);
        what.hash(&mut b);
        Fp(a, b)
    }

    fn finish(&self) -> u128 {
        (u128::from(self.0.finish()) << 64) | u128::from(self.1.finish())
    }
}

impl std::fmt::Write for Fp {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.write(s.as_bytes());
        self.1.write(s.as_bytes());
        Ok(())
    }
}

/// What the machine code of flow `k` is made from, hashed: what the code
/// generator reads of its TIR (registers, instructions, constants, records,
/// switches, unwinds, the inputs of the flows it runs, the registers to
/// zero). With the same layouts ([`layouts_fingerprint`]) and build of prom,
/// two flows with the same fingerprint compile to the same code.
pub(crate) fn fingerprint(prog: &Program, k: usize) -> u128 {
    use std::fmt::Write;
    let fl = &prog.flows[k];
    let t = &fl.tir;
    let mut h = Fp::new("typed-native flow");
    let slots: Vec<(u32, u32, u32)> = fl.slots.iter().map(|s| (s.at, s.size, s.ty.0)).collect();
    let _ = write!(
        h,
        "{slots:?}\n{:?} {} {} {}\n",
        t.inputs, t.gives.0, t.frame, t.max_repeat
    );
    for b in &t.blocks {
        let _ = write!(h, "{:?}\n{:?}\n{:?}\n", b.code, b.end, b.unwind);
    }
    let _ = write!(
        h,
        "{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n",
        t.consts, t.lists, t.records, t.switches, t.unwinds, fl.zero
    );
    for (c, &callee) in t.calls.iter().zip(fl.callees.iter()) {
        let g = &prog.flows[callee as usize];
        let ins: Vec<(u32, u32)> = g
            .tir
            .inputs
            .iter()
            .map(|&r| (g.slots[r as usize].at, g.slots[r as usize].size))
            .collect();
        let _ = writeln!(h, "{:?} {ins:?}", c.args);
    }
    h.finish()
}

/// The layouts of every type of the project, hashed (in the cache's key:
/// a change of any layout is a miss).
pub(crate) fn layouts_fingerprint(l: &Layouts) -> u128 {
    use std::fmt::Write;
    let mut h = Fp::new("typed-native layouts");
    for t in 0..l.len() {
        let _ = writeln!(h, "{:?}", l.get(TypeId(t as u32)));
    }
    h.finish()
}

/// The key of the cache's entries of typed native code.
fn cache_key(isa: &dyn TargetIsa, layouts: u128) -> String {
    let isa_flags: Vec<String> = isa.isa_flags().iter().map(|f| f.to_string()).collect();
    format!(
        "{} typed-native {} {} {} {} kernel {NK} ctx {} layouts {layouts:032x}",
        build_key(),
        env!("PROM_NATIVE_BUILD"),
        isa.triple(),
        isa.flags().to_string().replace('\n', " "),
        isa_flags.join(" "),
        std::mem::size_of::<Ctx>(),
    )
}

/// The code of the flows of a program `prom build` made (typed),
/// by fingerprint: when set, nothing is compiled in the process.
static AHEAD: OnceLock<HashMap<u128, TFn>> = OnceLock::new();

/// See [`crate::runtime::use_typed_native_code`].
pub(crate) fn set_ahead_of_time(code: HashMap<u128, TFn>) {
    let _ = AHEAD.set(code);
}

/// Whether code is compiled on a thread of its own while the program starts
/// on the typed engine ([`set_background`]; `PROM_NATIVE_BACKGROUND=0`
/// turns it off): 0 not set, 1 off, 2 on.
static BACKGROUND: AtomicU8 = AtomicU8::new(0);

/// See [`crate::runtime::compile_in_background`].
pub(crate) fn set_background(on: bool) {
    BACKGROUND.store(if on { 2 } else { 1 }, Ordering::Relaxed);
}

fn background() -> bool {
    match BACKGROUND.load(Ordering::Relaxed) {
        0 => {
            let on = !std::env::var("PROM_NATIVE_BACKGROUND").is_ok_and(|v| v == "0");
            set_background(on);
            on
        }
        n => n == 2,
    }
}

/// The compiled program of `prog`. Each `Env` first runs its flow on the
/// typed engine; the code of each flow that runs typed is then compiled (or
/// found in the cache, or in the table of the executable `prom build` made)
/// and put in place: on a thread of its own when `background`, the program
/// starting meanwhile on the typed engine; else before this returns.
fn compile_program(prog: &Program, background: bool, root: Option<PathBuf>) -> Box<Native> {
    let native = Box::new(make_native(prog));
    if let Some(ahead) = AHEAD.get() {
        let mut why = vec![];
        let mut found = 0;
        for (k, fl) in prog.flows.iter().enumerate() {
            if !compiles(fl) {
                continue;
            }
            match ahead.get(&fingerprint(prog, k)) {
                Some(f) => {
                    native.envs[k].install(*f);
                    found += 1;
                }
                None => why.push("not in the program prom build made".into()),
            }
        }
        let interpreted = prog.flows.iter().filter(|f| !compiles(f)).count();
        super::super::native::note_typed(
            found,
            0,
            interpreted,
            &why,
            0,
            0,
            std::time::Duration::ZERO,
        );
        native.ready.store(true, Ordering::Release);
        return native;
    }
    if background {
        let fallback = root.clone();
        let (p, n) = (
            prog as *const Program as usize,
            &*native as *const Native as usize,
        );
        let worker = std::thread::Builder::new()
            .name("prom-compile".into())
            .spawn(move || {
                // SAFETY: the program and the compiled program outlive this
                // thread: `Native::drop` stops it and waits for it, and the
                // project drops the program after the compiled program.
                let (prog, native) = unsafe { (&*(p as *const Program), &*(n as *const Native)) };
                compile_all(prog, native, root);
            });
        match worker {
            Ok(w) => *native.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(w),
            Err(_) => compile_all(prog, &native, fallback),
        }
    } else {
        compile_all(prog, &native, root);
    }
    native
}

/// Compiles every flow of `prog` that runs typed (or finds its code in the
/// cache), loads the code, and puts it in place in `native`.
fn compile_all(prog: &Program, native: &Native, root: Option<PathBuf>) {
    let started = Instant::now();
    let n = prog.flows.len();
    let (mut compiled, mut cached, mut inline, mut kernel) = (0, 0, 0, 0);
    let mut why: Vec<String> = vec![];
    match host_isa(false) {
        Ok(isa) => {
            let key = root
                .as_ref()
                .map(|_| cache_key(&*isa, layouts_fingerprint(&prog.layouts)));
            let mut made: Vec<Option<(Result<Machine, String>, bool)>> =
                (0..n).map(|_| None).collect();
            let shared = Shared(prog, native);
            let isa_shared = SharedIsa(&*isa);
            super::super::tir::par_each(&mut made, |k, out| {
                let (prog, native) = (shared.0, shared.1);
                if !compiles(&prog.flows[k]) || native.stop.load(Ordering::Relaxed) {
                    return;
                }
                let isa = isa_shared.0;
                let entry = root.as_ref().zip(key.as_ref()).map(|(root, key)| {
                    // The level it is compiled at is part of its name.
                    let speed = if at_speed(&prog.flows[k]) {
                        "-speed"
                    } else {
                        ""
                    };
                    let fp = format!("{:032x}{speed}", fingerprint(prog, k));
                    (entry_path(root, "native", key, &fp), fp, key)
                });
                if let Some(m) = entry
                    .as_ref()
                    .and_then(|(path, fp, key)| read_entry(path, key, fp))
                    .and_then(|bytes| Machine::decode(&bytes))
                {
                    *out = Some((Ok(m), true));
                    return;
                }
                let mut cx = Context::new();
                let mut fctx = FunctionBuilderContext::new();
                let m = generate(isa, prog, k, &mut cx, &mut fctx);
                if let (Ok(m), Some((path, fp, key))) = (&m, &entry) {
                    write_entry(path, key, fp, &m.encode());
                }
                *out = Some((m, false));
            });
            if native.stop.load(Ordering::Relaxed) {
                return;
            }
            let mut jit =
                JITModule::new(JITBuilder::with_isa(isa.clone(), default_libcall_names()));
            let sig = codegen::flow_signature(isa.default_call_conv());
            let mut ids = vec![None; n];
            for (k, m) in made.iter().enumerate() {
                match m {
                    Some((Ok(m), from_cache)) => {
                        let id = jit.declare_anonymous_function(&sig).ok();
                        let defined = id.and_then(|id| {
                            jit.define_function_bytes(id, m.align, &m.bytes, &[])
                                .ok()
                                .map(|_| id)
                        });
                        match defined {
                            Some(id) => {
                                ids[k] = Some(id);
                                compiled += 1;
                                cached += usize::from(*from_cache);
                                inline += m.inline;
                                kernel += m.kernel;
                            }
                            None => why.push("the code could not be loaded".into()),
                        }
                    }
                    Some((Err(e), _)) => why.push(e.clone()),
                    None => {}
                }
            }
            if jit.finalize_definitions().is_ok() {
                for (k, id) in ids.iter().enumerate() {
                    if let Some(id) = id {
                        let p = jit.get_finalized_function(*id);
                        // SAFETY: compiled with the signature of `TFn`.
                        native.envs[k].install(unsafe { std::mem::transmute::<*const u8, TFn>(p) });
                    }
                }
            } else {
                compiled = 0;
                why.push("the code could not be loaded".into());
            }
            *native.module.lock().unwrap_or_else(|e| e.into_inner()) = Some(jit);
        }
        Err(e) => why.push(format!("no code generator for this machine: {e}")),
    }
    native.ready.store(true, Ordering::Release);
    let interpreted = prog.flows.iter().filter(|f| !compiles(f)).count();
    super::super::native::note_typed(
        compiled,
        cached,
        interpreted,
        &why,
        inline,
        kernel,
        started.elapsed(),
    );
    if std::env::var_os("PROM_TYPED_STATS").is_some() {
        eprintln!(
            "typed-native: {compiled} of {n} flows compiled ({cached} from the cache) in {} us",
            started.elapsed().as_micros()
        );
        for w in &why {
            eprintln!("typed-native:   not compiled: {w}");
        }
    }
}

/// The program and its compiled program, lent to the threads that compile
/// its flows: they only read them (and the flag that stops them).
struct Shared<'p>(&'p Program, &'p Native);

// SAFETY: see above; the program is `Sync`, and of the compiled program only
// atomics are read.
unsafe impl Sync for Shared<'_> {}

struct SharedIsa<'i>(&'i dyn TargetIsa);

// SAFETY: a target is only read while compiling.
unsafe impl Sync for SharedIsa<'_> {}

/// The compiled program of `prog` before any code is in place: each `Env`
/// runs its flow with [`k_interpreted`].
fn make_native(prog: &Program) -> Native {
    let pools: Vec<Pool> = prog
        .flows
        .iter()
        .map(|f| codegen::pool_of(&f.tir.consts))
        .collect();
    let insts: Vec<Box<[Inst]>> = prog
        .flows
        .iter()
        .map(|f| {
            f.tir
                .blocks
                .iter()
                .flat_map(|b| b.code.iter().copied())
                .collect()
        })
        .collect();
    let interpreted: TFn = k_interpreted;
    let mut envs: Box<[Env]> = prog
        .flows
        .iter()
        .enumerate()
        .map(|(k, f)| Env {
            code: AtomicUsize::new(interpreted as usize),
            words: f.words as u64,
            pool: pools[k].words.as_ptr(),
            callees: std::ptr::null(),
            flow: k as u32,
            compiled: AtomicBool::new(false),
        })
        .collect();
    let base = envs.as_ptr();
    let callees: Vec<Box<[*const Env]>> = prog
        .flows
        .iter()
        .map(|f| {
            f.callees
                .iter()
                // SAFETY: a flow of the program.
                .map(|&g| unsafe { base.add(g as usize) })
                .collect()
        })
        .collect();
    for (e, c) in envs.iter_mut().zip(&callees) {
        e.callees = c.as_ptr();
    }
    Native {
        envs,
        callees,
        pools,
        insts,
        module: Mutex::new(None),
        worker: Mutex::new(None),
        stop: AtomicBool::new(false),
        ready: AtomicBool::new(false),
    }
}

// ----- ahead of time -----

/// The code [`ahead_of_time`] makes, by fingerprint, and the flows left out
/// (why, how many).
pub(crate) type Ahead = (Vec<(u128, Machine)>, Vec<(String, usize)>);

/// For `prom build` (typed, the default): the machine code of each flow of
/// `rt`'s project that runs typed, with its fingerprint, compiled for
/// `isa`; and the flows left to the engines that interpret, and why.
pub(crate) fn ahead_of_time(rt: &Runtime, isa: &dyn TargetIsa) -> Ahead {
    let prog = rt.typed_program();
    let mut out = vec![];
    let mut why: std::collections::BTreeMap<String, usize> = Default::default();
    let mut cx = Context::new();
    let mut fctx = FunctionBuilderContext::new();
    let mut seen = std::collections::HashSet::new();
    for (k, fl) in prog.flows.iter().enumerate() {
        if !compiles(fl) {
            let w = match fl.mode {
                Mode::Dynamic(w) => w,
                _ => "together",
            };
            *why.entry(w.to_string()).or_default() += 1;
            continue;
        }
        let fp = fingerprint(prog, k);
        if !seen.insert(fp) {
            continue;
        }
        match generate(isa, prog, k, &mut cx, &mut fctx) {
            Ok(m) => out.push((fp, m)),
            Err(e) => *why.entry(e).or_default() += 1,
        }
    }
    (out, why.into_iter().collect())
}
