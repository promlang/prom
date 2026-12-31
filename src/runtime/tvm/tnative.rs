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
//! - **Calls** (§5.1, §6.20). A flow's code is `value f(ctx, env, depth,
//!   out, args...)`: the values given in machine registers
//!   ([`codegen::passes`]: a word each, the words of a text or a small
//!   record kept in place, else an address), those it borrows staying the
//!   caller's, those it takes becoming its; the depth of flows running
//!   each other in a register; what it gives returned in one when it is a
//!   word, else written through `out`. The flow makes its own frame on the
//!   engine's stack ([`NStack`], a bump of a pointer), or none when it
//!   needs none. A failure is told in the context ([`Ctx::failed`], why in
//!   [`Ctx::halt`]), the flow having dropped what it held: failures are
//!   returned, never unwound. A flow that is not compiled is called the
//!   same way, through a function of the kernel for its arity
//!   ([`INTERP`]).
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
use codegen::{MAX_ARGS, Pass};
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

mod align;
pub(crate) mod bare;
mod codegen;
pub(crate) mod linked;

/// A word kept as it is, pointers with their provenance.
type W = std::mem::MaybeUninit<u64>;

/// A flow's code: `value f(ctx, env, depth, out, args...)`, as many words
/// of arguments as [`codegen::passes`] says (spec/typed.md §6.20); called
/// through [`call_code`], which knows them.
pub(crate) type TFn = unsafe extern "C" fn();

/// What generated code and the kernel share while compiled flows run.
#[repr(C)]
pub(crate) struct Ctx {
    stack: *mut NStack,
    /// The runtime's depth of flows running each other: written by
    /// generated code (which keeps its own in a machine register) before
    /// the typed engine runs something.
    depth: *mut usize,
    empty_list: *mut u8,
    /// This thread's arena of blocks ([`crate::typed::Arena`]), or null.
    arena: *mut u8,
    /// Not 0 once a flow failed: each caller then drops what it holds and
    /// returns, up to [`Runtime::tn_run`].
    failed: u64,
    /// The kernel's functions, by [`K`].
    kernel: [*const u8; NK],
    rt: *mut c_void,
    prog: *const Program,
    native: *const Native,
    /// Why the flow failed.
    halt: Option<Halt>,
    /// A panic in the kernel, carried over the generated code.
    panic: Option<Box<dyn Any + Send>>,
}

pub(super) const CTX_STACK: i32 = offset_of!(Ctx, stack) as i32;
pub(super) const CTX_DEPTH: i32 = offset_of!(Ctx, depth) as i32;
pub(super) const CTX_EMPTY_LIST: i32 = offset_of!(Ctx, empty_list) as i32;
pub(super) const CTX_ARENA: i32 = offset_of!(Ctx, arena) as i32;
pub(super) const CTX_FAILED: i32 = offset_of!(Ctx, failed) as i32;
pub(super) const CTX_KERNEL: i32 = offset_of!(Ctx, kernel) as i32;

/// The frames of compiled flows: chunks that never move, each aligned to
/// a megabyte and a whole number of them long, the top read and written
/// by generated code. A frame never crosses from one megabyte to the next
/// (one that would is made at the start of the next chunk, [`k_frame`]),
/// so whether a frame fits where the top is needs no end to compare with
/// (spec/typed.md §6.20).
#[repr(C)]
pub(crate) struct NStack {
    cur: *mut u8,
    /// Each chunk's start and size, in the order they are used: the
    /// frames are in the chunks up to the one the top is in.
    chunks: Vec<(*mut u8, usize)>,
}

pub(super) const STACK_CUR: i32 = offset_of!(NStack, cur) as i32;

/// The bits of a megabyte: a frame never crosses one.
pub(super) const CHUNK_BITS: u32 = 20;
const CHUNK: usize = 1 << CHUNK_BITS;

impl Default for NStack {
    fn default() -> Self {
        NStack {
            cur: std::ptr::null_mut(),
            chunks: vec![],
        }
    }
}

impl Drop for NStack {
    fn drop(&mut self) {
        for &(c, n) in &self.chunks {
            // SAFETY: made by `new_chunk`, of `n` bytes; no frame is used.
            unsafe { std::alloc::dealloc(c, chunk_layout(n)) };
        }
    }
}

fn chunk_layout(n: usize) -> std::alloc::Layout {
    std::alloc::Layout::from_size_align(n, CHUNK).expect("a chunk of a sane size")
}

/// A chunk with room for a frame of `bytes` bytes and the top after it
/// (strictly before its end). Not zeroed: a frame is made ready by what
/// uses it (generated code as it does a frame on the machine's stack, the
/// typed engine with [`Flow::zero`]); zeroing a megabyte aligned to one
/// touched each of its pages, about a tenth of a millisecond of every run
/// (spec/typed.md §6.25).
fn new_chunk(bytes: usize) -> (*mut u8, usize) {
    let n = (bytes + 1).next_multiple_of(CHUNK);
    let layout = chunk_layout(n);
    // SAFETY: not of size zero.
    let p = unsafe { std::alloc::alloc(layout) };
    if p.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    (p, n)
}

impl NStack {
    /// A frame of `bytes` bytes on top of the stack: a bump of the top, or
    /// the start of the next chunk ([`k_frame`]). Let go by putting the top
    /// back at the frame's start.
    fn push(&mut self, bytes: usize) -> *mut u8 {
        let fr = self.cur;
        let next = fr.wrapping_add(bytes);
        if !fr.is_null() && (fr.addr() ^ next.addr()) >> CHUNK_BITS == 0 {
            self.cur = next;
            return fr;
        }
        // SAFETY: this stack.
        unsafe { k_frame(self, bytes as u64) }
    }
}

/// What a flow's code is called with: its code, the size of its frame,
/// its constants and the flows it runs.
#[repr(C)]
pub(crate) struct Env {
    /// A [`TFn`]: one of [`INTERP`] until the flow's code is ready.
    code: AtomicUsize,
    words: u64,
    pool: *const W,
    /// For each `Call` of the flow, the callee's `Env`.
    callees: *const *const Env,
    /// The flow's number in [`Program::flows`].
    flow: u32,
    /// Whether `code` is the flow's machine code (else a function that runs
    /// it typed or with every value `dyn`).
    compiled: AtomicBool,
    /// The [`INTERP`] function for the flow's words of arguments: what
    /// its machine code runs it on where it runs so deep that a flow it
    /// runs in place would be too deep (spec/typed.md §6.45).
    interp: TFn,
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
pub(super) const ENV_POOL: i32 = offset_of!(Env, pool) as i32;
pub(super) const ENV_CALLEES: i32 = offset_of!(Env, callees) as i32;
pub(super) const ENV_INTERP: i32 = offset_of!(Env, interp) as i32;

/// The words of a flow's constants that hold pointers ([`codegen::pool_of`]).
pub(super) struct Pool {
    words: Vec<W>,
    /// For each constant in the pool: its first word and how many.
    at: Vec<Option<(usize, usize)>>,
}

/// The compiled flows of a project (kept with it, `Shapes`).
pub(crate) struct Native {
    /// The flows' `Env`s and what they point to: every flow's, or for the
    /// code linked into prom, those of the program's first part, the
    /// others' made when one of their flows is first needed ([`tail`],
    /// spec/typed.md §6.70).
    head: NativePart,
    tail: Option<Box<linked::NativeTail>>,
    module: Mutex<Option<JITModule>>,
    /// The thread compiling the code, while it does ([`compile_program`]).
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Set to stop compiling (the project is going).
    stop: AtomicBool,
    /// Set once every flow's code is in place.
    ready: AtomicBool,
}

/// The `Env`s of some flows of a program, one after the other, numbered
/// from `first`, and what they point to.
pub(super) struct NativePart {
    first: usize,
    envs: Box<[Env]>,
    // Kept: the envs point into it (each env's callees one after the
    // other).
    #[allow(dead_code)]
    callees: Box<[*const Env]>,
    #[allow(dead_code)]
    pools: Vec<Pool>,
    /// Each flow's instructions, all blocks in turn: an instruction the
    /// code runs through the kernel is found by its number here. Made the
    /// first time the kernel runs one of the flow's.
    insts: Box<[OnceLock<Box<[Inst]>>]>,
    /// The constants of the flows whose pools point into them, when they
    /// were read apart from the flows' TIR (code linked into prom).
    #[allow(dead_code)]
    consts: Vec<Vec<crate::runtime::tir::Konst>>,
    /// For each flow, how its inputs are given to its code, how many words
    /// of arguments that takes, and whether what it gives is returned in a
    /// machine register (spec/typed.md §6.20).
    calls: Vec<(Piece<Pass>, usize, bool)>,
}

// SAFETY: nothing in it changes once it is made; the code is read-only.
unsafe impl Send for Native {}
// SAFETY: as above.
unsafe impl Sync for Native {}
// SAFETY: as above (a part read later is a part of a `Native`).
unsafe impl Send for NativePart {}
// SAFETY: as above.
unsafe impl Sync for NativePart {}

impl Native {
    fn new(head: NativePart, tail: Option<Box<linked::NativeTail>>) -> Native {
        Native {
            head,
            tail,
            module: Mutex::new(None),
            worker: Mutex::new(None),
            stop: AtomicBool::new(false),
            ready: AtomicBool::new(false),
        }
    }

    /// How many flows it has `Env`s for, made or not.
    pub(crate) fn len(&self) -> usize {
        match &self.tail {
            None => self.head.envs.len(),
            Some(t) => t.len(),
        }
    }

    /// The part flow `k` of `prog` is in, made now if it was not, and the
    /// flow's place in it.
    #[inline]
    fn part(&self, prog: &Program, k: usize) -> (&NativePart, usize) {
        match k < self.head.envs.len() {
            true => (&self.head, k),
            false => self.tail_part(prog, k),
        }
    }

    #[cold]
    #[inline(never)]
    fn tail_part(&self, prog: &Program, k: usize) -> (&NativePart, usize) {
        let part = self
            .tail
            .as_ref()
            .and_then(|t| t.part(self, prog, k))
            .unwrap_or_else(|| panic!("no code for flow {k} of {}", self.len()));
        (part, k - part.first)
    }

    /// Flow `k`'s `Env`.
    #[inline]
    fn env(&self, prog: &Program, k: usize) -> &Env {
        let (p, i) = self.part(prog, k);
        &p.envs[i]
    }

    /// How flow `k` is called ([`NativePart::calls`]).
    #[inline]
    fn call(&self, prog: &Program, k: usize) -> &(Piece<Pass>, usize, bool) {
        let (p, i) = self.part(prog, k);
        &p.calls[i]
    }

    /// The instructions of flow `k` of `prog`, all blocks in turn.
    fn insts(&self, prog: &Program, k: usize) -> &[Inst] {
        let (p, i) = self.part(prog, k);
        p.insts[i].get_or_init(|| {
            prog.flows[k]
                .tir
                .blocks
                .iter()
                .flat_map(|b| b.code.iter().copied())
                .collect()
        })
    }

    /// Stops the thread that compiles flows meanwhile, if there is one,
    /// and waits for it (what it was writing to the cache is written
    /// whole or not at all).
    pub(crate) fn stop_worker(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let worker = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(w) = worker {
            let _ = w.join();
        }
    }
}

impl Native {
    /// Waits for the thread that compiles flows meanwhile, if there is one,
    /// to finish: every flow's code in place and the program's pack
    /// written, for the next process to read whole.
    pub(crate) fn finish_worker(&self) {
        let worker = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(w) = worker {
            let _ = w.join();
        }
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        self.stop_worker();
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
    Frame,
    Release,
    TextDrop,
    TextEq,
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
    Split,
    Lines,
    Track,
    ConcatTake,
    TextOfInt,
    IntegerOf,
    OptionBlock,
    Reserve,
    Room,
    Kernel,
    TableSet,
    TableNew,
    BytesConcat,
}

const NK: usize = 33;

/// For each [`K`]: how many words it takes, and whether it gives one.
pub(super) const KERNEL_SIGS: [(usize, bool); NK] = [
    (4, true),  // Slow (ctx, env, fr, inst)
    (4, false), // Unwind (ctx, env, fr, unwind)
    (5, false), // Fail (ctx, env, what, a, b)
    (1, false), // TooDeep (ctx)
    (4, false), // End (ctx, env, fr, block)
    (5, true),  // Switch (ctx, env, fr, src, table)
    (2, true),  // Frame (stack, bytes)
    (3, false), // Release (ctx, type, block)
    (1, false), // TextDrop (text)
    (2, true),  // TextEq (a, b)
    (4, false), // Ptr (ctx, how, word, type)
    (4, false), // PartText (dst, text, from, to)
    (2, true),  // CharTest (text, f)
    (3, true),  // TextTest (a, b, f)
    (3, false), // Concat (dst, a, b)
    (2, true),  // NewBlock (ctx, size)
    (5, false), // Widen (ctx, from type, to type, src, dst)
    (4, false), // Push (ctx, list type, list word, value)
    (5, false), // TableGet (ctx, table type << 32 | result type, table, key, dst)
    (4, true),  // TableHas (ctx, item type, table, key)
    (3, true),  // Split (dst, text, separator): whether it was split
    (2, false), // Lines (dst, text)
    (2, false), // Track (block, made): debug builds
    (3, false), // ConcatTake (dst, a, b): `a` handed over
    (2, false), // TextOfInt (dst, n)
    (4, false), // IntegerOf (dst, text, flag << 32 | at, size)
    (2, true),  // OptionBlock (ctx, type << 32 | option)
    (5, false), // Reserve (ctx, list type, list word, lo, hi)
    (4, false), // Room (ctx, list type, list word, items)
    (6, true),  // Kernel (ctx, env, fr, function, dst, args)
    (6, true),  // TableSet (ctx, env, fr, table | key << 32, val | once << 32, name)
    (0, true),  // TableNew ()
    (3, false), // BytesConcat (dst, a, b): `a` handed over
];

fn kernel_table() -> [*const u8; NK] {
    [
        k_slow as *const u8,
        k_unwind as *const u8,
        k_fail as *const u8,
        k_too_deep as *const u8,
        k_end as *const u8,
        k_switch as *const u8,
        k_frame as *const u8,
        k_release as *const u8,
        k_text_drop as *const u8,
        text_eq(),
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
        k_split as *const u8,
        k_lines as *const u8,
        k_track as *const u8,
        k_concat_take as *const u8,
        k_text_of_int as *const u8,
        k_integer_of as *const u8,
        k_option_block as *const u8,
        k_reserve as *const u8,
        k_room as *const u8,
        k_kernel as *const u8,
        k_table_set as *const u8,
        k_table_new as *const u8,
        k_bytes_concat as *const u8,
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
    /// A shift (`a` 0 left, 1 right) or rotation (2 left, 3 right) by `b`,
    /// a number outside 0 to 63.
    pub const SHIFT: i64 = 7;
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
    let inst = match fl.kernel_inst(i as u32) {
        Some(inst) => inst,
        None => &o.native.insts(o.prog, o.k)[i as usize],
    };
    let (rt, prog) = (o.rt, o.prog);
    status(o.c, || rt.tn_inst(prog, fl, fr, inst))
}

/// The registers of a kernel function's arguments as machine code gives
/// them to [`k_kernel`]: at most [`KERNEL_ARGS`], each below 2^16, packed
/// 16 bits each from the lowest, their count in the top 16 bits.
pub(super) const KERNEL_ARGS: usize = 3;

/// `Inst::Kernel` run as the typed engine runs it, without the flow's TIR
/// (spec/typed.md §6.51): function `f` (`keep::kfn_code`: its number, its
/// argument from bit 8), its result to `dst`, its arguments the registers
/// packed in `args` ([`KERNEL_ARGS`]).
unsafe extern "C" fn k_kernel(
    ctx: *mut Ctx,
    env: *const Env,
    fr: *mut u8,
    f: u64,
    dst: u64,
    args: u64,
) -> i64 {
    // SAFETY: called by generated code with its context and env.
    let o = unsafe { on(ctx, env) };
    let fl = o.flow();
    let f = crate::runtime::tir::keep::kfn_of(f as u8, (f >> 8) as u32)
        .expect("a kernel function generated code names");
    let n = ((args >> 48) as usize).min(KERNEL_ARGS);
    let a: [Reg; KERNEL_ARGS] = [
        (args & 0xffff) as Reg,
        ((args >> 16) & 0xffff) as Reg,
        ((args >> 32) & 0xffff) as Reg,
    ];
    let (rt, prog) = (o.rt, o.prog);
    status(o.c, || rt.t_kernel_on(prog, fl, fr, f, dst as Reg, &a[..n]))
}

/// `Inst::TableSet` run as the typed engine runs it, without the flow's
/// TIR but when it fails (its message names the table).
unsafe extern "C" fn k_table_set(
    ctx: *mut Ctx,
    env: *const Env,
    fr: *mut u8,
    table_key: u64,
    val_once: u64,
    name: u64,
) -> i64 {
    // SAFETY: called by generated code with its context and env.
    let o = unsafe { on(ctx, env) };
    let fl = o.flow();
    let (rt, prog) = (o.rt, o.prog);
    status(o.c, || {
        rt.t_table_set(
            prog,
            fl,
            fr,
            table_key as Reg,
            (table_key >> 32) as Reg,
            val_once as Reg,
            name as u32,
            val_once >> 32 != 0,
        )
    })
}

/// A new empty table (`Konst::EmptyTable`).
unsafe extern "C" fn k_table_new() -> *mut u8 {
    Layouts::table_new()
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
        for p in fl.unwind(u as u32) {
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
        fail::TOO_LARGE => says::TOO_LARGE.to_string(),
        fail::INDEX => says::no_item(a, b as usize),
        fail::TEXT => fl.texts()[a as usize].to_string(),
        fail::THERE => says::THERE.to_string(),
        fail::DIV_ZERO => says::divide_by_zero(if a == 0 { "div" } else { "rem" }),
        fail::SHIFT => {
            let op = [IntOp::Shl, IntOp::Shr, IntOp::Rotl, IntOp::Rotr][a as usize];
            says::shifted_by(op.bits_name(), b)
        }
        fail::DEEP => return o.c.halt = Some(too_deep(MAX_DEPTH)),
        fail::OPTION => {
            let Kind::Variant(v) = &l.get(fl.ty(a as Reg)).kind else {
                unreachable!("a choice with fields")
            };
            let opt = &v.options[(b >> 32) as usize];
            let f = &opt.body.fields[(b & 0xffff_ffff) as usize];
            says::not_that_option(f.name.as_str(), opt.name.as_str())
        }
        _ => unreachable!("a failure of generated code"),
    };
    o.c.halt = Some(Halt::Error(msg));
}

/// Too deep: the flow fails (generated code dropped the inputs it takes).
unsafe extern "C" fn k_too_deep(ctx: *mut Ctx) {
    // SAFETY: as above.
    unsafe { (*ctx).halt = Some(too_deep(MAX_DEPTH)) };
}

/// Drops the inputs flow `fl` takes (owns), on frame `fr`.
fn drop_taken_inputs(l: &Layouts, fl: &Flow, fr: *mut u8) {
    for (k, &r) in fl.inputs().iter().enumerate() {
        if fl.input_own(k) == Own::Owned {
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

/// A frame of `bytes` bytes at the start of the next chunk of the stack (it
/// would cross a megabyte where the top is, or there is no chunk yet), made
/// when there is none or it is too small; the top after it.
unsafe extern "C" fn k_frame(st: *mut NStack, bytes: u64) -> *mut u8 {
    // SAFETY: the context's stack.
    let s = unsafe { &mut *st };
    let bytes = bytes as usize;
    let cur = s.cur;
    // The chunk after the top's: none of the frames are in it (they are all
    // in the chunks up to the top's).
    let next = s
        .chunks
        .iter()
        .position(|&(p, n)| p <= cur && cur.addr() < p.addr() + n)
        .map_or(0, |i| i + 1);
    if next == s.chunks.len() {
        s.chunks.push(new_chunk(bytes));
    } else if s.chunks[next].1 <= bytes {
        // No frame is in it: a larger one in its place.
        let (old, n) = s.chunks[next];
        // SAFETY: made by `new_chunk`, of `n` bytes.
        unsafe { std::alloc::dealloc(old, chunk_layout(n)) };
        s.chunks[next] = new_chunk(bytes);
    }
    let p = s.chunks[next].0;
    // SAFETY: inside the chunk (it is longer than the frame).
    s.cur = unsafe { p.add(bytes) };
    p
}

/// Frees block `b` of a value of type `t`, whose last count was just
/// given back ([`k_release`]).
unsafe fn k_free(ctx: *mut Ctx, t: u64, b: *mut u8) {
    // SAFETY: as above.
    let o = unsafe { on(ctx, std::ptr::null()) };
    let (l, arena) = (&o.prog.layouts, o.c.arena);
    let _ = status(o.c, || {
        // SAFETY: nothing holds the block any more.
        unsafe { l.free_released(TypeId(t as u32), b, arena) };
        Ok(())
    });
}

/// One count less of block `b` (not null) of a value of type `t`, whose
/// count generated code found not above 1 (spec/typed.md §6.67): freed
/// when this was its last count (1, or the last of a block shared between
/// threads), nothing when it is immortal (0). Every drop of a block shares
/// this one function for what is not the usual case, where its code had
/// those paths inline, for every type.
unsafe extern "C" fn k_release(ctx: *mut Ctx, t: u64, b: *mut u8) {
    // SAFETY: every block starts with its count; the caller gives back
    // one count it holds.
    let last =
        unsafe { crate::value::count::release(&*(b as *const std::sync::atomic::AtomicIsize)) };
    if last {
        // SAFETY: its last count was given back just now.
        unsafe { k_free(ctx, t, b) }
    }
}

unsafe extern "C" fn k_text_drop(p: *mut Text) {
    // SAFETY: a text given back.
    unsafe { std::ptr::drop_in_place(p) };
}

/// `k_text_eq` as the kernel's table has it: the one written in prom
/// (`selfhost/kernel.prom`, spec/system.md §14.4) when its code is linked
/// into prom, else the Rust one; the Rust one with `PROM_KERNEL=rust`.
fn text_eq() -> *const u8 {
    static AT: OnceLock<usize> = OnceLock::new();
    *AT.get_or_init(|| {
        let rust = std::env::var_os("PROM_KERNEL").is_some_and(|v| v == "rust");
        match crate::selfhost::exported("k_text_eq") {
            Some(f) if !rust => f as usize,
            _ => k_text_eq as *const u8 as usize,
        }
    }) as *const u8
}

unsafe extern "C" fn k_text_eq(a: *const Text, b: *const Text) -> i64 {
    // SAFETY: two texts of the frame.
    i64::from(unsafe { (*a).same(&*b) })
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
        0 => super::super::text_fn::TextFn::IsLetter,
        1 => super::super::text_fn::TextFn::IsNumeric,
        _ => super::super::text_fn::TextFn::IsMark,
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

/// `a + b` into `dst`, the text at `a` handed over (its register holds
/// nothing after): appended to in place when nothing else holds its
/// string (`Text::concat_taken`).
unsafe extern "C" fn k_concat_take(dst: *mut Text, a: *const Text, b: *const Text) {
    // SAFETY: two texts of the frame, the first one's given; room for one.
    unsafe {
        let t = std::ptr::read(a).concat_taken(&*b);
        std::ptr::write(dst, t);
    }
}

/// `a + b` of bytes into `dst` (`add b to a`, `KFn::BytesConcat`), `a`
/// handed over: appended in place when nothing else holds its bytes.
unsafe extern "C" fn k_bytes_concat(
    dst: *mut crate::value::Bytes,
    a: *const crate::value::Bytes,
    b: *const crate::value::Bytes,
) {
    // SAFETY: two bytes of the frame, the first one's given; room for one.
    unsafe {
        let x = std::ptr::read(a).concat_taken(&*b);
        std::ptr::write(dst, x);
    }
}

/// `text_of(n)` of an integer into `dst`.
unsafe extern "C" fn k_text_of_int(dst: *mut Text, n: i64) {
    // SAFETY: room for a text.
    unsafe { std::ptr::write(dst, Text::of_int(n)) }
}

/// `integer_of(t)` of the text at `t` into `dst`, an optional integer of
/// `size` bytes whose flag (1: `missing`) is at byte `shape >> 32` and the
/// integer at byte `shape & 0xffff_ffff`.
unsafe extern "C" fn k_integer_of(dst: *mut u8, t: *const Text, shape: u64, size: u64) {
    let (flag, at) = ((shape >> 32) as usize, (shape & 0xffff_ffff) as usize);
    // SAFETY: room for the optional integer, a text.
    unsafe {
        std::ptr::write_bytes(dst, 0, size as usize);
        match super::kernel::integer_of((*t).as_str()) {
            Some(n) => (dst.add(at) as *mut i64).write_unaligned(n),
            None => *dst.add(flag) = 1,
        }
    }
}

/// The block the layouts keep for an option without fields of a choice
/// with fields (`which`: the choice's type, then the option, 32 bits each),
/// never counted.
unsafe extern "C" fn k_option_block(ctx: *mut Ctx, which: u64) -> *mut u8 {
    // SAFETY: as above.
    let o = unsafe { on(ctx, std::ptr::null()) };
    let (t, k) = (TypeId((which >> 32) as u32), (which & 0xffff_ffff) as usize);
    o.prog
        .layouts
        .option_block(t, k)
        .expect("an option without fields")
}

/// A new block of `size` bytes, zeroed, counted once.
unsafe extern "C" fn k_new_block(ctx: *mut Ctx, size: u64) -> *mut u8 {
    // SAFETY: a block of the size asked, from this thread's arena.
    unsafe { Layouts::new_block_in(size as usize, (*ctx).arena) }
}

/// Notes that generated code took block `b` from the arena (`made` 1) or
/// gave it back (0): debug builds count blocks.
unsafe extern "C" fn k_track(b: *const u8, made: u64) {
    crate::typed::Arena::noted(b, made != 0);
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

/// `Reserve` of the list of type `t` whose word is at `lp`, for a loop
/// from `lo` to `hi` (`reserve_items`); `t` has the items a round in its
/// high 32 bits.
unsafe extern "C" fn k_reserve(ctx: *mut Ctx, t: u64, lp: *mut *mut u8, lo: i64, hi: i64) {
    // SAFETY: as above.
    let o = unsafe { on(ctx, std::ptr::null()) };
    let l = &o.prog.layouts;
    let times = (t >> 32) as u32;
    // SAFETY: a list of type `t`, given.
    unsafe { super::reserve_items(l, TypeId(t as u32), lp, lo, hi, times) }
}

/// Room for `n` more items in the list of type `t` whose word is at `lp`,
/// held once (`room_items`): before the `add`s of a run made at once.
unsafe extern "C" fn k_room(ctx: *mut Ctx, t: u64, lp: *mut *mut u8, n: u64) {
    // SAFETY: as above.
    let o = unsafe { on(ctx, std::ptr::null()) };
    let l = &o.prog.layouts;
    // SAFETY: a list of type `t`, given.
    unsafe { super::room_items(l, TypeId(t as u32), lp, n as usize) }
}

/// The key at `key` of a table of type `table`: a text, or an integer for
/// a table keyed by integers.
///
/// # Safety
/// `key` is the register of a key of such a table.
unsafe fn key_of<'a>(l: &Layouts, table: TypeId, key: *const u8) -> (TypeId, TKey<'a>) {
    let Kind::Table { item, keys } = l.get(table).kind else {
        unreachable!("a table")
    };
    // SAFETY: as the caller promises.
    let k = unsafe {
        match keys {
            Keys::Text => TKey::Text(&*(key as *const Text)),
            Keys::Integer => TKey::Int((key as *const i64).read()),
        }
    };
    (item, k)
}

/// `table[key]` into `d` (`super::table_get`): `types` is the table's type,
/// then the result's, 32 bits each.
unsafe extern "C" fn k_table_get(
    ctx: *mut Ctx,
    types: u64,
    b: *mut u8,
    key: *const u8,
    d: *mut u8,
) {
    // SAFETY: as above.
    let o = unsafe { on(ctx, std::ptr::null()) };
    let (table, ty) = (TypeId((types >> 32) as u32), TypeId(types as u32));
    let l = &o.prog.layouts;
    // SAFETY: a table's block, its key, room for the result.
    unsafe {
        let (_, k) = key_of(l, table, key);
        super::table_get(l, table, ty, b, k, d)
    }
}

/// `split(t, sep)` into the list word at `dst`, when `sep` is not empty
/// (else the typed engine says why not): whether it was split.
unsafe extern "C" fn k_split(dst: *mut *mut u8, t: *const Text, sep: *const Text) -> i64 {
    // SAFETY: two texts of the frame, and room for a list's word.
    unsafe {
        if (&*sep).is_empty() {
            return 0;
        }
        dst.write(super::kernel::split_block(&*t, &*sep));
    }
    1
}

/// `lines(t)` into the list word at `dst`.
unsafe extern "C" fn k_lines(dst: *mut *mut u8, t: *const Text) {
    // SAFETY: a text of the frame, and room for a list's word.
    unsafe { dst.write(super::kernel::lines_block(&*t)) }
}

/// Whether table `b` (of type `t`) has `key`.
unsafe extern "C" fn k_table_has(ctx: *mut Ctx, t: u64, b: *mut u8, key: *const u8) -> i64 {
    // SAFETY: as above.
    let o = unsafe { on(ctx, std::ptr::null()) };
    let l = &o.prog.layouts;
    // SAFETY: a table's block and its key.
    let there = unsafe {
        let (item, k) = key_of(l, TypeId(t as u32), key);
        l.table_item(item, b, k)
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

/// Runs a flow that is not compiled, called as compiled code is
/// (spec/typed.md §6.20): on the typed engine, or on the dynamic one
/// (W0280, `together`), on a frame of the engine's stack holding the
/// values given (`args`, as [`codegen::passes`] gives them), at depth `d`.
///
/// # Safety
///
/// As a flow's code is called: `ctx` and `env` those of generated code,
/// `args` the values given as the flow's passes say, `out` room for what it
/// gives when that is not a word.
unsafe fn interp(ctx: *mut Ctx, env: *const Env, d: u64, out: *mut u8, args: &[u64]) -> u64 {
    // SAFETY: as the caller promises.
    let o = unsafe { on(ctx, env) };
    let fl = o.flow();
    let (passes, _, word) = o.native.call(o.prog, o.k);
    let (rt, prog) = (o.rt, o.prog);
    // SAFETY: the runtime's stack, which only this thread uses.
    let st = unsafe { &mut *o.c.stack };
    let fr = st.push(fl.words * 8);
    // SAFETY: the frame has room for every input.
    unsafe { put_inputs(fl, passes, fr, args) };
    let mut value = 0u64;
    let dst = match word {
        true => &mut value as *mut u64 as *mut u8,
        false => out,
    };
    let saved = rt.depth;
    rt.depth = d as usize;
    let s = status(o.c, || rt.tn_interpreted(prog, fl, fr, dst));
    rt.depth = saved;
    st.cur = fr;
    if s != 0 {
        o.c.failed = 1;
    }
    u64::from_le(value)
}

/// Writes the values given in `args` (as `passes` says) into the inputs of
/// flow `fl` on frame `fr`.
///
/// # Safety
///
/// `fr` is a frame of `fl`; `args` are values of the inputs' types given as
/// `passes` says (an address is that of a value of the input's type).
unsafe fn put_inputs(fl: &Flow, passes: &[Pass], fr: *mut u8, args: &[u64]) {
    let mut k = 0;
    for (&r, &p) in fl.inputs().iter().zip(passes) {
        let (at, size) = (fl.at(fr, r), fl.slot(r).size as usize);
        // SAFETY (each): `size` bytes of the input's slot written from the
        // words given (little-endian, as every target of Cranelift prom
        // builds for is) or from the address given.
        unsafe {
            match p {
                Pass::Word => {
                    let w = args[k].to_le_bytes();
                    copy_bytes(at, w.as_ptr(), size);
                    k += 1;
                }
                Pass::Words(n) => {
                    let mut b = [0u8; 8 * 10];
                    for (j, w) in args[k..k + n as usize].iter().enumerate() {
                        b[8 * j..8 * j + 8].copy_from_slice(&w.to_le_bytes());
                    }
                    copy_bytes(at, b.as_ptr(), size);
                    k += n as usize;
                }
                Pass::At => {
                    copy_bytes(at, args[k] as usize as *const u8, size);
                    k += 1;
                }
                Pass::Over(j) => {
                    let arr = args[args.len() - 1] as usize as *const u64;
                    let from = arr.add(j as usize).read() as usize as *const u8;
                    copy_bytes(at, from, size);
                }
            }
        }
    }
}

/// The values of the inputs of flow `fl` on frame `fr`, as its code takes
/// them (`passes`); `over` holds the addresses of those past
/// [`MAX_ARGS`], the last argument its address.
///
/// # Safety
///
/// `fr` is a frame of `fl` whose inputs are set.
unsafe fn take_inputs(fl: &Flow, passes: &[Pass], fr: *mut u8, over: &mut Vec<u64>) -> Vec<u64> {
    let mut args = Vec::with_capacity(MAX_ARGS);
    for (&r, &p) in fl.inputs().iter().zip(passes) {
        let (at, size) = (fl.at(fr, r), fl.slot(r).size as usize);
        // SAFETY (each): `size` bytes of the input's slot read.
        unsafe {
            match p {
                Pass::Word => {
                    let mut w = [0u8; 8];
                    copy_bytes(w.as_mut_ptr(), at, size);
                    args.push(u64::from_le_bytes(w));
                }
                Pass::Words(n) => {
                    let mut b = [0u8; 8 * 10];
                    copy_bytes(b.as_mut_ptr(), at, size);
                    for j in 0..n as usize {
                        let w: [u8; 8] = b[8 * j..8 * j + 8].try_into().expect("a word");
                        args.push(u64::from_le_bytes(w));
                    }
                }
                Pass::At => args.push(at.addr() as u64),
                Pass::Over(_) => over.push(at.addr() as u64),
            }
        }
    }
    if !over.is_empty() {
        args.push(over.as_ptr().addr() as u64);
    }
    args
}

/// Calls code `f` (a flow's, or one of [`INTERP`]) with the context, the
/// flow's `Env`, the depth, `out` and the words of `args`.
///
/// # Safety
///
/// `f` takes `args.len()` words of arguments after the first four, and
/// they are what it takes.
unsafe fn call_code(
    f: TFn,
    ctx: *mut Ctx,
    env: *const Env,
    d: u64,
    out: *mut u8,
    args: &[u64],
) -> u64 {
    macro_rules! call {
        ($($i:literal)*) => {{
            type F = unsafe extern "C" fn(*mut Ctx, *const Env, u64, *mut u8 $(, call!(@w $i))*) -> u64;
            // SAFETY: as the caller promises.
            unsafe { std::mem::transmute::<TFn, F>(f)(ctx, env, d, out $(, args[$i])*) }
        }};
        (@w $i:literal) => { u64 };
    }
    match args.len() {
        0 => call!(),
        1 => call!(0),
        2 => call!(0 1),
        3 => call!(0 1 2),
        4 => call!(0 1 2 3),
        5 => call!(0 1 2 3 4),
        6 => call!(0 1 2 3 4 5),
        7 => call!(0 1 2 3 4 5 6),
        8 => call!(0 1 2 3 4 5 6 7),
        9 => call!(0 1 2 3 4 5 6 7 8),
        10 => call!(0 1 2 3 4 5 6 7 8 9),
        11 => call!(0 1 2 3 4 5 6 7 8 9 10),
        12 => call!(0 1 2 3 4 5 6 7 8 9 10 11),
        13 => call!(0 1 2 3 4 5 6 7 8 9 10 11 12),
        14 => call!(0 1 2 3 4 5 6 7 8 9 10 11 12 13),
        15 => call!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14),
        16 => call!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15),
        n => unreachable!("{n} words of arguments, past {MAX_ARGS}"),
    }
}

macro_rules! interp_fns {
    ($($name:ident: $($a:ident)*;)*) => {
        $(
            /// [`interp`] for this many words of arguments.
            unsafe extern "C" fn $name(
                ctx: *mut Ctx,
                env: *const Env,
                d: u64,
                out: *mut u8,
                $($a: u64,)*
            ) -> u64 {
                // SAFETY: called as a flow's code is.
                unsafe { interp(ctx, env, d, out, &[$($a),*]) }
            }
        )*
        /// The code of a flow that is not compiled, by the words of
        /// arguments it takes: runs it typed or with every value `dyn`
        /// ([`interp`]).
        // SAFETY (each): a function pointer, called as its own type by
        // `call_code` and generated code.
        static INTERP: [TFn; MAX_ARGS + 1] = unsafe {[
            $(std::mem::transmute::<
                unsafe extern "C" fn(*mut Ctx, *const Env, u64, *mut u8 $(, interp_fns!(@w $a))*) -> u64,
                TFn,
            >($name),)*
        ]};
    };
    (@w $a:ident) => { u64 };
}

interp_fns! {
    interp_0: ;
    interp_1: a0;
    interp_2: a0 a1;
    interp_3: a0 a1 a2;
    interp_4: a0 a1 a2 a3;
    interp_5: a0 a1 a2 a3 a4;
    interp_6: a0 a1 a2 a3 a4 a5;
    interp_7: a0 a1 a2 a3 a4 a5 a6;
    interp_8: a0 a1 a2 a3 a4 a5 a6 a7;
    interp_9: a0 a1 a2 a3 a4 a5 a6 a7 a8;
    interp_10: a0 a1 a2 a3 a4 a5 a6 a7 a8 a9;
    interp_11: a0 a1 a2 a3 a4 a5 a6 a7 a8 a9 a10;
    interp_12: a0 a1 a2 a3 a4 a5 a6 a7 a8 a9 a10 a11;
    interp_13: a0 a1 a2 a3 a4 a5 a6 a7 a8 a9 a10 a11 a12;
    interp_14: a0 a1 a2 a3 a4 a5 a6 a7 a8 a9 a10 a11 a12 a13;
    interp_15: a0 a1 a2 a3 a4 a5 a6 a7 a8 a9 a10 a11 a12 a13 a14;
    interp_16: a0 a1 a2 a3 a4 a5 a6 a7 a8 a9 a10 a11 a12 a13 a14 a15;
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
            // The commonest ones straight to their functions, not through
            // the whole of `t_inst`.
            Inst::Kernel { f, dst, args } => self.t_kernel(prog, fl, fr, f, dst, args),
            Inst::TableSet {
                table,
                key,
                val,
                name,
                once,
            } => self.t_table_set(prog, fl, fr, table, key, val, name, once),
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
            // With every value `dyn`: the values given as `Value`s.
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
            let v = self.dyn_run(tir.module, tir.decl, values)?;
            let size = l.get(tir.gives).size;
            // SAFETY: room for the value the flow gives, zeroed first.
            unsafe {
                std::ptr::write_bytes(out, 0, size);
                if let Err(e) = l.adopt_in(tir.gives, &v, out, Some(&mut self.tvm.cx)) {
                    l.drop_value(tir.gives, out);
                    return Err(Halt::Error(format!(
                        "flow `{}` gave a value of another type: {e}",
                        tir.bridge.flow
                    )));
                }
            }
            return Ok(());
        }
        if self.depth >= MAX_DEPTH {
            drop_taken_inputs(l, fl, fr);
            return Err(too_deep(MAX_DEPTH));
        }
        for &(from, to) in fl.zero().iter() {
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
            // The code linked into prom (spec/typed.md §6.50).
            if let Some(l) = self.p.shapes.linked()
                && prog.linked.is_some()
            {
                let read = l
                    .native_read
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                if let Some(native) = read.or_else(|| linked::read(l.native, l.code?).map(Box::new))
                    && native.len() == prog.flows.len()
                {
                    linked::perf_map(prog, &native);
                    return native;
                }
            }
            // The code is kept apart for a project that says so (the
            // selfhost programs), else where the process says.
            let root = match self.p.shapes.code_cache() {
                Some(root) => Some(root.to_path_buf()),
                None => super::super::native::cache_root(),
            };
            let ahead = self
                .p
                .shapes
                .code_ahead
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            compile_program(prog, background(), root, ahead)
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
        // The flows that run with every value `dyn` are not compiled: on
        // their `dyn` operations machine code gains nothing (measured).
        if self.engine != Engine::Native || prog.dynamic {
            return None;
        }
        let native = self.tn_native(prog);
        let k = prog.flows.index_of(fl);
        let env = native.env(prog, k);
        let code = env.code()?;
        // The stack's first chunk, made once (its top is never null after).
        let st = &mut self.tvm.native;
        if st.cur.is_null() {
            // SAFETY: the runtime's own stack; no frame is on it.
            st.cur = unsafe { k_frame(st, 0) };
        }
        let (passes, _, word) = native.call(prog, k);
        let mut over = vec![];
        // SAFETY: the flow's frame, its inputs set by the typed engine.
        let args = unsafe { take_inputs(fl, passes, fr, &mut over) };
        let depth = self.depth;
        let rt: *mut Runtime = self;
        // SAFETY: the stack and the depth are the runtime's, which outlives
        // the call; generated code and the kernel are the only ones to use
        // the runtime meanwhile.
        let mut ctx = unsafe {
            Ctx {
                stack: std::ptr::addr_of_mut!((*rt).tvm.native),
                depth: std::ptr::addr_of_mut!((*rt).depth),
                empty_list: Layouts::empty_list_block(),
                arena: crate::typed::Arena::here(),
                failed: 0,
                kernel: kernel_table(),
                rt: rt as *mut c_void,
                prog,
                native,
                halt: None,
                panic: None,
            }
        };
        let o = if *word { std::ptr::null_mut() } else { out };
        // SAFETY: the code of flow `k`, called as it was compiled to be: the
        // values of its inputs as its passes say.
        let v = unsafe { call_code(code, &mut ctx, env, depth as u64, o, &args) };
        // What generated code wrote there before the typed engine ran
        // something: the depth is the caller's again.
        self.depth = depth;
        if let Some(p) = ctx.panic.take() {
            std::panic::resume_unwind(p);
        }
        if ctx.failed != 0 {
            return Some(Err(ctx.halt.take().unwrap_or_else(|| {
                Halt::Error("compiled code failed without a reason".into())
            })));
        }
        if *word {
            let size = prog.layouts.get(fl.gives()).size;
            // SAFETY: room for what the flow gives, a word or a byte.
            unsafe { copy_bytes(out, v.to_le_bytes().as_ptr(), size) };
        }
        Some(Ok(()))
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
pub(super) fn at_speed(fl: &Flow) -> bool {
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
        // Frames of flows are on the machine's stack (up to
        // `codegen::MACHINE_FRAME`): one past a page is touched a page at a
        // time, as Windows grows a thread's stack.
        ("enable_probestack", "true"),
        ("probestack_strategy", "inline"),
    ] {
        flags.set(k, v).map_err(|e| e.to_string())?;
    }
    cranelift_native::builder()
        .map_err(|e| e.to_string())?
        .finish(settings::Flags::new(flags))
        .map_err(|e| e.to_string())
}

/// The alignment of each flow's code: a line of the cache.
const CODE_ALIGN: u64 = 64;

/// The machine code of one flow: no relocations, so it is used as it is.
pub(crate) struct Machine {
    pub align: u64,
    pub bytes: Vec<u8>,
    /// Where the flow's code starts in `bytes`: what comes before is
    /// padding, never run, that puts its hottest loop on a line of the
    /// cache (spec/typed.md §6.27).
    pub entry: usize,
    pub inline: usize,
    pub kernel: usize,
    /// The places of the instructions run through the kernel
    /// (`K::Slow`): known when compiled, not kept in the cache.
    pub slow: Vec<u32>,
}

impl Machine {
    fn encode(&self) -> Vec<u8> {
        let mut w = crate::cache::bytes::Writer::default();
        w.uint(self.align);
        w.len(self.entry);
        w.uint(self.inline as u64);
        w.uint(self.kernel as u64);
        w.len(self.bytes.len());
        w.buf.extend_from_slice(&self.bytes);
        w.buf
    }

    fn decode(bytes: &[u8]) -> Option<Machine> {
        let mut r = crate::cache::bytes::Reader::new(bytes);
        let align = r.uint()?;
        let entry = r.len()?;
        let inline = r.uint()? as usize;
        let kernel = r.uint()? as usize;
        let n = usize::try_from(r.uint()?).ok()?;
        let code = r.bytes(n)?.to_vec();
        let sound = align.is_power_of_two() && align <= 4096 && entry < code.len();
        (r.at_end() && sound).then_some(Machine {
            align,
            bytes: code,
            entry,
            inline,
            kernel,
            slow: vec![],
        })
    }
}

/// Whether flow `fl` is compiled: it runs typed, without `together`.
pub(super) fn compiles(fl: &Flow) -> bool {
    fl.mode == Mode::Typed
}

/// With `PROM_NATIVE_CLIF=<folder>`, each flow compiled here is written
/// there as Cranelift lowers it (`<flow>#<module>.clif`, after the
/// optimizations of a flow at `speed`) and as machine code with its
/// registers allocated (`<flow>#<module>.s`): to see what a flow keeps in
/// which register. Flows found in the cache are not compiled (`--no-cache`).
fn clif_dump() -> Option<&'static PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("PROM_NATIVE_CLIF").map(PathBuf::from))
        .as_ref()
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
    let speed = speed_isa(isa.flags().is_pic());
    generate_at(isa, speed, prog, k, cx, fctx)
}

/// [`generate`], a flow [`at_speed`] optimized for `speed` (when there is
/// one) and every flow lowered for `isa`: the same target at Cranelift's
/// levels `speed` and `none`.
fn generate_at(
    isa: &dyn TargetIsa,
    speed: Option<&dyn TargetIsa>,
    prog: &Program,
    k: usize,
    cx: &mut Context,
    fctx: &mut FunctionBuilderContext,
) -> Result<Machine, String> {
    let fl = &prog.flows[k];
    let base = isa;
    let isa = match at_speed(fl) {
        true => speed.unwrap_or(isa),
        false => isa,
    };
    let pool = codegen::pool_of(&fl.tir.consts);
    let cc = isa.default_call_conv();
    let (_, arity) = codegen::passes(&prog.layouts, fl);
    // A flow whose registers can all be held in machine registers is first
    // compiled without a frame; when its code asks for one even so (an
    // instruction run by the typed engine, an unwind, ...), again with one.
    let mut frameless = codegen::may_be_frameless(fl, &prog.layouts);
    let mut slow = vec![];
    let counts = loop {
        cx.clear();
        cx.func.signature = codegen::flow_signature(cc, arity);
        cx.func.name = UserFuncName::user(1, k as u32);
        let mut b = FunctionBuilder::new(&mut cx.func, fctx);
        let mut g = codegen::Gen::new(&mut b, fl, prog, &pool, cc, frameless);
        g.flow();
        let (counts, again) = (g.counts, g.wanted_frame);
        slow = std::mem::take(&mut g.slow);
        b.seal_all_blocks();
        b.finalize(isa.frontend_config());
        if !again {
            break counts;
        }
        frameless = false;
    };
    // At `speed`, the flow is optimized first, then what Cranelift made
    // once for the whole flow and would hold in a register calls keep (the
    // frame's addresses, constants) is made again where it is used
    // (spec/typed.md §6.29), and the function is lowered as it is then:
    // compiled at `base`'s level, `none`, which does not merge them back.
    let clif = clif_dump();
    if at_speed(fl) {
        let fail = |e: cranelift_codegen::CodegenError| format!("cranelift: {e:?}");
        cx.optimize(isa, &mut ControlPlane::default())
            .map_err(fail)?;
        codegen::after_optimizing(&mut cx.func);
    }
    if let Some(dir) = clif {
        let path = dir.join(format!("{}#{}.clif", fl.tir.name, fl.tir.module));
        let level = if at_speed(fl) { "speed" } else { "as built" };
        let _ = std::fs::write(path, format!("; {level}\n{}", cx.func.display()));
    }
    cx.set_disasm(clif.is_some());
    let code = cx
        .compile(base, &mut ControlPlane::default())
        .map_err(|e| format!("cranelift: {:?}", e.inner))?;
    if let (Some(dir), Some(asm)) = (clif, &code.vcode) {
        let path = dir.join(format!("{}#{}.s", fl.tir.name, fl.tir.module));
        let _ = std::fs::write(path, asm);
    }
    if !code.buffer.relocs().is_empty() {
        return Err(format!(
            "a relocation of kind {:?}",
            code.buffer.relocs()[0].kind
        ));
    }
    // Each flow starts on a line of the cache (spec/typed.md §6.24): where
    // its loops fall then depends on its own code alone, not on the size of
    // the flows loaded before it. Its hottest loop's head starts a line too
    // (§6.27): the code is moved by the padding put before it. In a flow
    // with a copy of a loop whose `add`s check nothing, that copy (§6.45).
    let loops = match isa.name() {
        "aarch64" => {
            let (starts, edges) = align::aarch64_blocks(code.code_buffer());
            align::loops(&starts, &edges)
        }
        _ => vec![],
    };
    let hot = match counts.roomy {
        true => align::hottest_first(&loops),
        false => align::hottest(&loops),
    };
    let entry = hot.map_or(0, |l| align::padding(l.head, CODE_ALIGN as u32));
    let mut bytes = Vec::with_capacity(entry as usize + code.code_buffer().len());
    for _ in 0..entry / 4 {
        // `brk #0`: never run.
        bytes.extend_from_slice(&0xd420_0000u32.to_le_bytes());
    }
    bytes.extend_from_slice(code.code_buffer());
    let m = Machine {
        align: u64::from(code.buffer.min_alignment).max(CODE_ALIGN),
        bytes,
        entry: entry as usize,
        inline: counts.inline,
        kernel: counts.kernel,
        slow,
    };
    cx.clear();
    Ok(m)
}

/// A hasher of 128 bits, fed by `Debug` text.
pub(super) struct Fp(
    std::collections::hash_map::DefaultHasher,
    std::collections::hash_map::DefaultHasher,
);

impl Fp {
    pub(super) fn new(what: &str) -> Fp {
        let mut a = std::collections::hash_map::DefaultHasher::new();
        let mut b = std::collections::hash_map::DefaultHasher::new();
        what.hash(&mut a);
        0x9e37_79b9_u32.hash(&mut b);
        what.hash(&mut b);
        Fp(a, b)
    }

    pub(super) fn finish(&self) -> u128 {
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

/// Bytes to hash: what [`Hash`] feeds it, written out as it comes (each
/// number at its width, each slice after its length, each variant after
/// its number), so that two values of one type feed the same bytes only
/// when they are the same.
#[derive(Default)]
struct Feed(Vec<u8>);

impl Hasher for Feed {
    fn write(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    fn finish(&self) -> u64 {
        unreachable!("hashed by `Feed::fingerprint`")
    }
}

impl Feed {
    fn konst(&mut self, k: &crate::runtime::tir::Konst) {
        use crate::runtime::tir::Konst;
        match k {
            Konst::Int(n) => {
                0u8.hash(self);
                n.hash(self);
            }
            Konst::Num(x) => {
                1u8.hash(self);
                x.to_bits().hash(self);
            }
            Konst::Bool(b) => {
                2u8.hash(self);
                b.hash(self);
            }
            Konst::Text(t) => {
                3u8.hash(self);
                t.as_str().hash(self);
            }
            Konst::Missing => 4u8.hash(self),
            Konst::Nothing => 5u8.hash(self),
            Konst::Option(o) => {
                6u8.hash(self);
                o.hash(self);
            }
            Konst::EmptyList => 7u8.hash(self),
            Konst::EmptyTable => 8u8.hash(self),
            Konst::Dyn(v) => {
                9u8.hash(self);
                format!("{v:?}").hash(self);
            }
        }
    }

    /// The bytes fed, hashed to 128 bits (two SipHash-1-3 of them, as
    /// [`Fp`] does).
    fn fingerprint(&self, what: &str) -> u128 {
        let mut h = Fp::new(what);
        h.0.write(&self.0);
        h.1.write(&self.0);
        h.finish()
    }
}

/// What the machine code of flow `k` is made from, hashed: what the code
/// generator reads of its TIR (registers, instructions, constants, records,
/// switches, unwinds, the inputs of the flows it runs, the registers to
/// zero). With the same layouts ([`layouts_fingerprint`]) and build of prom,
/// two flows with the same fingerprint compile to the same code. Each part
/// is fed by [`Hash`] (or, for constants, as [`Feed::konst`] writes them),
/// which writes a value whole and apart from the next.
pub(crate) fn fingerprint(prog: &Program, k: usize) -> u128 {
    let fl = &prog.flows[k];
    let t = &fl.tir;
    let mut h = Feed(Vec::with_capacity(4096));
    let h = &mut h;
    fl.slots.len().hash(h);
    for s in fl.slots.iter() {
        (s.at, s.size, s.ty.0).hash(h);
    }
    (&t.inputs, t.gives.0, t.frame, t.max_repeat).hash(h);
    t.blocks.len().hash(h);
    for b in &t.blocks {
        (&b.code, &b.end, &b.unwind).hash(h);
    }
    t.consts.len().hash(h);
    for c in &t.consts {
        h.konst(c);
    }
    t.lists.hash(h);
    t.records.len().hash(h);
    for r in &t.records {
        (r.option, &r.values).hash(h);
    }
    t.switches.len().hash(h);
    for s in &t.switches {
        s.cases.len().hash(h);
        for (c, b) in s.cases.iter() {
            match c {
                crate::runtime::tir::Case::Option(o) => (0u8, o).hash(h),
                crate::runtime::tir::Case::Text(x) => (1u8, x.as_str()).hash(h),
            }
            b.hash(h);
        }
        s.default.hash(h);
    }
    t.unwinds.hash(h);
    fl.zero().hash(h);
    t.calls.len().min(fl.callees.len()).hash(h);
    for (c, &callee) in t.calls.iter().zip(fl.callees.iter()) {
        let g = &prog.flows[callee as usize];
        c.args.hash(h);
        c.more.hash(h);
        g.tir.inputs.len().hash(h);
        for &r in &g.tir.inputs {
            let s = g.slots[r as usize];
            (s.at, s.size, s.ty.0).hash(h);
        }
        g.tir.gives.0.hash(h);
    }
    h.fingerprint("typed-native flow 21")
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
/// starting meanwhile on the typed engine; else before this returns. The
/// code read ahead, when it is bound to the program (read from where the
/// project keeps it, §6.36), is put in place before this returns either
/// way: that takes no longer than starting the thread, and the program
/// then runs on its code from its first flow (spec/typed.md §6.49).
fn compile_program(
    prog: &Program,
    background: bool,
    root: Option<PathBuf>,
    ahead: Option<std::thread::JoinHandle<Option<LoadedPack>>>,
) -> Box<Native> {
    let native = Box::new(make_native(prog));
    let ahead = match ahead {
        Some(h) if AHEAD.get().is_none() && pack_binding(prog) != 0 => {
            let started = Instant::now();
            match h.join().ok().flatten() {
                Some(l) if l.bound_to(prog) => {
                    let counts = put_in_place(prog, &native, l);
                    note_compiled(prog, counts, &[], true, started);
                    return native;
                }
                other => Some(PackAhead::Loaded(other.map(Box::new))),
            }
        }
        other => other.map(PackAhead::Thread),
    };
    if let Some(built) = AHEAD.get() {
        let mut why = vec![];
        let mut found = 0;
        for (k, fl) in prog.flows.iter().enumerate() {
            if !compiles(fl) {
                continue;
            }
            match built.get(&fingerprint(prog, k)) {
                Some(f) => {
                    native.env(prog, k).install(*f);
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
                compile_all(prog, native, root, ahead);
            });
        match worker {
            Ok(w) => *native.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(w),
            // The code read ahead, if any, is let go with the thread that
            // could not start.
            Err(_) => compile_all(prog, &native, fallback, None),
        }
    } else {
        compile_all(prog, &native, root, ahead);
    }
    native
}

/// What the code of each flow of a program is made from: its fingerprint
/// ([`fingerprint`]) and whether it is compiled at `speed` ([`at_speed`]);
/// `None` for a flow that is not compiled.
pub(super) type FlowCode = Vec<Option<(u128, bool)>>;

/// The text of the entry that keeps the code of a whole program (its
/// pack): one per key and project folder ([`pack_text`]), so one per
/// program for a project that keeps one program (or the selfhost
/// programs, whose folder is the user's cache); another program's code
/// there is a miss, and is written over. The code of each flow is in an
/// entry of its own, keyed by its content alone and shared by every
/// project (spec/system.md §15, typed.md §6.86).
const PACK: &str = "the code of the program";

/// The text of the pack of the program of the project at `root`: [`PACK`]
/// and the folder. Unlike every other entry of the store, a pack is not
/// found by its content (the program's code is known only once it is
/// read): it is the code last made for the project, checked against the
/// program before it is used ([`pack_is_for`]). Keyed by the folder, two
/// projects (two worktrees) whose types are laid out alike do not write
/// over each other's.
fn pack_text(root: &std::path::Path) -> String {
    format!("{PACK} for {}", root.display())
}

/// The version of the payload of a pack: 2 since a pack says which kept
/// TIR it is the code of (spec/typed.md §6.36).
const PACK_FORMAT: u64 = 2;

/// Where a pack's binding ([`pack_binding`]) is in its payload: after the
/// format's number (one byte).
const PACK_BOUND_AT: usize = 1;
const _: () = assert!(PACK_FORMAT < 0x80);

/// What binds a pack to the TIR of program `prog` when its flows were read
/// from where the project keeps them: the checksum of the bytes they were
/// read from, with the level they are compiled at (which picks the flows
/// compiled at `speed` without changing the cache's key); 0 for a program
/// made in this process. A pack bound to a program's binding is the code
/// of that program's TIR as it was checked when the binding was written:
/// the same key (build, sources, target, layouts) and the same bytes of
/// TIR read the same, so its flows' fingerprints are those the pack was
/// found to have, and need not be made again.
pub(super) fn pack_binding(prog: &Program) -> u64 {
    use crate::cache::bytes::{FNV_START, fnv};
    prog.kept_sum.map_or(0, |s| {
        fnv(fnv(FNV_START, &s.to_le_bytes()), opt_level().as_bytes()) | 1
    })
}

/// The fingerprint of a whole program's code: of every flow, whether it is
/// compiled and what from.
pub(super) fn program_fingerprint(fps: &FlowCode) -> u128 {
    let mut h = Feed::default();
    fps.hash(&mut h);
    h.fingerprint("typed-native program 1")
}

/// The flows compiled, in order: each one's number, fingerprint and level.
pub(super) fn compiled_flows(fps: &FlowCode) -> Vec<(usize, u128, bool)> {
    fps.iter()
        .enumerate()
        .filter_map(|(k, f)| f.map(|(fp, speed)| (k, fp, speed)))
        .collect()
}

/// The payload of a pack: its binding ([`pack_binding`], 0 for none), the
/// program's fingerprint, then for each flow compiled, in order, its
/// number, fingerprint, level and code.
pub(super) fn encode_pack(
    bound: u64,
    program: u128,
    fps: &FlowCode,
    code: &[Option<&Machine>],
) -> Vec<u8> {
    let mut w = crate::cache::bytes::Writer::default();
    w.uint(PACK_FORMAT);
    debug_assert_eq!(w.buf.len(), PACK_BOUND_AT);
    w.buf.extend_from_slice(&bound.to_le_bytes());
    w.buf.extend_from_slice(&program.to_le_bytes());
    w.len(fps.iter().flatten().count());
    for (k, (fp, m)) in fps.iter().zip(code).enumerate() {
        let (Some((fp, speed)), Some(m)) = (fp, m) else {
            continue;
        };
        w.len(k);
        w.buf.extend_from_slice(&fp.to_le_bytes());
        w.u8(u8::from(*speed));
        let m = m.encode();
        w.len(m.len());
        w.buf.extend_from_slice(&m);
    }
    w.buf
}

/// A pack read: its binding, the fingerprint of the program it is the code
/// of, and for each flow compiled, its number, fingerprint, level and code.
pub(super) struct Pack {
    pub bound: u64,
    pub program: u128,
    pub flows: Vec<(usize, u128, bool, Machine)>,
}

/// The pack in `bytes`, if they are one, whole and sound (the flows in
/// order, each once, each one's code sound).
pub(super) fn decode_pack(bytes: &[u8]) -> Option<Pack> {
    let mut r = crate::cache::bytes::Reader::new(bytes);
    let u128_of = |b: &[u8]| -> Option<u128> { Some(u128::from_le_bytes(b.try_into().ok()?)) };
    if r.uint()? != PACK_FORMAT {
        return None;
    }
    let bound = u64::from_le_bytes(r.bytes(8)?.try_into().ok()?);
    let program = u128_of(r.bytes(16)?)?;
    let n = r.len()?;
    let mut flows: Vec<(usize, u128, bool, Machine)> = Vec::with_capacity(n);
    for _ in 0..n {
        let k = r.len()?;
        if flows.last().is_some_and(|&(last, ..)| last >= k) {
            return None;
        }
        let fp = u128_of(r.bytes(16)?)?;
        let speed = match r.u8()? {
            0 => false,
            1 => true,
            _ => return None,
        };
        let len = r.len()?;
        flows.push((k, fp, speed, Machine::decode(r.bytes(len)?)?));
    }
    r.at_end().then_some(Pack {
        bound,
        program,
        flows,
    })
}

/// Whether a pack of the program of fingerprint `packed` with the code of
/// `flows` (each one's number, fingerprint and level) is the code of the
/// program of fingerprint `program`, whose flows are compiled from `fps`:
/// the same fingerprint, and the same flows compiled, each from the same.
pub(super) fn pack_is_for(
    packed: u128,
    flows: &[(usize, u128, bool)],
    program: u128,
    fps: &FlowCode,
) -> bool {
    packed == program && flows == compiled_flows(fps).as_slice()
}

/// The code of a whole program, read from its pack and loaded, before it
/// is known whether it is the code of the program made (it is put in place
/// only when it is: [`compile_all`]).
pub(crate) struct LoadedPack {
    /// The layouts its key was made with.
    layouts: Arc<Layouts>,
    bound: u64,
    program: u128,
    flows: Vec<(usize, u128, bool)>,
    /// The code of each of `flows`, in `jit`.
    code: Vec<TFn>,
    inline: usize,
    kernel: usize,
    jit: JITModule,
    /// Its entry: where it is, its key, its text and its payload (to bind
    /// it).
    entry: (PathBuf, String, String, crate::cache::Payload),
}

// SAFETY: the module is only ever used by one thread at a time (the one
// that loaded it, then the one that puts its code in place or frees it);
// its code is read-only.
unsafe impl Send for LoadedPack {}

impl LoadedPack {
    /// Whether this is the code of the program of layouts `layouts`, of
    /// fingerprint `program`, whose flows are compiled from `fps`.
    fn is_for(&self, layouts: &Arc<Layouts>, program: u128, fps: &FlowCode) -> bool {
        Arc::ptr_eq(&self.layouts, layouts) && pack_is_for(self.program, &self.flows, program, fps)
    }

    /// Whether this is bound to `prog` ([`pack_binding`]): the code of its
    /// TIR, its fingerprints not made. Its flows must still be those
    /// `prog` compiles, each once.
    fn bound_to(&self, prog: &Program) -> bool {
        let bound = pack_binding(prog);
        bound != 0
            && self.bound == bound
            && Arc::ptr_eq(&self.layouts, &prog.layouts)
            && self.flows.len() == prog.flows.iter().filter(|f| compiles(f)).count()
            && self
                .flows
                .iter()
                .all(|&(k, ..)| prog.flows.get(k).is_some_and(compiles))
    }

    /// Writes its entry again bound to `bound` (it was found to be the code
    /// of a program of that binding).
    fn bind(&self, bound: u64) {
        let (path, key, text, payload) = &self.entry;
        let mut bytes = payload.to_vec();
        bytes[PACK_BOUND_AT..PACK_BOUND_AT + 8].copy_from_slice(&bound.to_le_bytes());
        write_entry(path, key, text, &bytes);
    }

    /// Lets the code go: none of it was put in place.
    pub(crate) fn free(self) {
        // SAFETY: no function of the module was given out.
        unsafe { self.jit.free_memory() };
    }
}

/// The code of the program whose types have layouts `layouts`, read from
/// its pack under `root` and loaded for `isa`; `None` when there is none,
/// for this build, target and layouts (the key), whole and sound.
fn load_pack(
    layouts: &Arc<Layouts>,
    root: &std::path::Path,
    isa: &OwnedTargetIsa,
) -> Option<LoadedPack> {
    let key = cache_key(&**isa, layouts_fingerprint(layouts));
    let path = entry_path("native", &key, &pack_text(root));
    let payload = read_entry(&path, &key, &pack_text(root))?;
    let pack = decode_pack(&payload)?;
    let mut jit = JITModule::new(JITBuilder::with_isa(isa.clone(), default_libcall_names()));
    let sig = codegen::flow_signature(isa.default_call_conv(), 0);
    let (mut inline, mut kernel) = (0, 0);
    let mut ids = Vec::with_capacity(pack.flows.len());
    for (_, _, _, m) in &pack.flows {
        let id = jit.declare_anonymous_function(&sig).ok();
        let id = id.filter(|&id| {
            jit.define_function_bytes(id, m.align, &m.bytes, &[])
                .is_ok()
        });
        let Some(id) = id else {
            // SAFETY: no function of the module was given out.
            unsafe { jit.free_memory() };
            return None;
        };
        ids.push((id, m.entry));
        inline += m.inline;
        kernel += m.kernel;
    }
    if jit.finalize_definitions().is_err() {
        // SAFETY: as above.
        unsafe { jit.free_memory() };
        return None;
    }
    let code = ids
        .into_iter()
        // SAFETY: compiled with the signature of `TFn`.
        .map(|(id, entry)| unsafe {
            std::mem::transmute::<*const u8, TFn>(jit.get_finalized_function(id).add(entry))
        })
        .collect();
    Some(LoadedPack {
        layouts: layouts.clone(),
        bound: pack.bound,
        program: pack.program,
        flows: pack
            .flows
            .into_iter()
            .map(|(k, fp, speed, _)| (k, fp, speed))
            .collect(),
        code,
        inline,
        kernel,
        jit,
        entry: (path, key, pack_text(root), payload),
    })
}

/// Reads the code of the program whose types have layouts `layouts` from
/// its pack under `root` on a thread of its own, while the program is
/// made ([`Runtime::read_code_ahead`]).
fn load_pack_ahead(
    layouts: Arc<Layouts>,
    root: PathBuf,
) -> Option<std::thread::JoinHandle<Option<LoadedPack>>> {
    std::thread::Builder::new()
        .name("prom-code-ahead".into())
        .spawn(move || {
            let isa = host_isa(false).ok()?;
            load_pack(&layouts, &root, &isa)
        })
        .ok()
}

impl<'p> Runtime<'p, '_> {
    /// For `native`, before the typed program is made, when it is read from
    /// where the project keeps it ([`Shapes::keep_program_in`]): reads the
    /// code of the program from the cache and loads it meanwhile, on a
    /// thread of its own, for [`Runtime::tn_native`] to put in place if it
    /// is the code of the program made. Its types' layouts are those of
    /// the program kept, known before its flows are read.
    pub(in crate::runtime) fn read_code_ahead(&self) {
        let shapes = &self.p.shapes;
        if AHEAD.get().is_some() || shapes.typed.get().is_some() {
            return;
        }
        let Some(root) = shapes
            .code_cache()
            .map(std::path::Path::to_path_buf)
            .or_else(super::super::native::cache_root)
        else {
            return;
        };
        let Some(kept) = self.kept_program() else {
            return;
        };
        let mut ahead = shapes.code_ahead.lock().unwrap_or_else(|e| e.into_inner());
        if ahead.is_none() {
            *ahead = load_pack_ahead(kept.layouts.clone(), root);
        }
    }
}

/// With `PROM_PERF_MAP` set, appends the address of each flow's machine
/// code, with its name and module, to `/tmp/perf-<pid>.map` (the format
/// sampling profilers such as `samply` and `perf` read for code made at
/// run time), so that a profile names the flows. Each flow is taken to end
/// where the next one starts (the last, 4 KiB after its start). For
/// profiling prom itself; see `loop_check` in `tests/selfhost_bench.rs`.
/// With `PROM_NATIVE_DUMP=<folder>` as well, each flow's machine code (but
/// the last one's, whose end is not known) is written there as it is, to
/// `<flow>#<module>.bin`, for a disassembler.
fn perf_map(prog: &Program, code: impl Iterator<Item = (usize, *const u8)>) {
    if std::env::var_os("PROM_PERF_MAP").is_none() {
        return;
    }
    let mut at: Vec<(usize, usize)> = code.map(|(k, p)| (p.addr(), k)).collect();
    at.sort_unstable();
    let dump = std::env::var_os("PROM_NATIVE_DUMP").map(PathBuf::from);
    let mut out = String::new();
    for (i, &(p, k)) in at.iter().enumerate() {
        let size = at.get(i + 1).map_or(4096, |n| n.0 - p);
        let t = &prog.flows[k].tir;
        out.push_str(&format!("{p:x} {size:x} prom:{}#{}\n", t.name, t.module));
        if let Some(dir) = &dump
            && i + 1 < at.len()
            && size < 1 << 20
        {
            // SAFETY: the flow's machine code, loaded and never freed, up
            // to where the next flow's starts (the last one's end is not
            // known: not written).
            let bytes = unsafe { std::slice::from_raw_parts(p as *const u8, size) };
            let _ = std::fs::write(dir.join(format!("{}#{}.bin", t.name, t.module)), bytes);
        }
    }
    use std::io::Write;
    let path = format!("/tmp/perf-{}.map", std::process::id());
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(out.as_bytes());
    }
}

/// Compiles every flow of `prog` that runs typed (or finds its code in the
/// cache), loads the code, and puts it in place in `native`. The cache is
/// looked in for the whole program's code first (one entry, its pack: read
/// ahead, else now), then for each flow's; when the pack is not there, it
/// is written once every flow's code is in place.
fn compile_all(prog: &Program, native: &Native, root: Option<PathBuf>, ahead: Option<PackAhead>) {
    let started = Instant::now();
    let n = prog.flows.len();
    let (mut compiled, mut cached, mut inline, mut kernel) = (0, 0, 0, 0);
    let mut why: Vec<String> = vec![];
    let mut whole = false;
    match host_isa(false) {
        Ok(isa) => {
            let mut ahead = ahead;
            let mut take_pack = || match ahead.take() {
                Some(PackAhead::Thread(h)) => h.join().ok().flatten(),
                Some(PackAhead::Loaded(l)) => l.map(|l| *l),
                None => root
                    .as_ref()
                    .and_then(|r| load_pack(&prog.layouts, r, &isa)),
            };
            // A program read from where the project keeps it takes the pack
            // bound to the very bytes it was read from without making the
            // fingerprints of its flows (§6.36); any other looks for the
            // pack once they are made, while it is read.
            let bound = pack_binding(prog);
            let mut loaded = (bound != 0).then(&mut take_pack).flatten();
            let made = match &loaded {
                Some(l) if l.bound_to(prog) => None,
                _ => {
                    let mut fps: FlowCode = vec![None; n];
                    super::super::tir::par_each(&mut fps, |k, out| {
                        let fl = &prog.flows[k];
                        if compiles(fl) {
                            *out = Some((fingerprint(prog, k), at_speed(fl)));
                        }
                    });
                    let program = program_fingerprint(&fps);
                    if bound == 0 {
                        loaded = take_pack();
                    }
                    Some((fps, program))
                }
            };
            let fits = match (&loaded, &made) {
                (Some(_), None) => true,
                (Some(l), Some((fps, program))) => {
                    let fits = l.is_for(&prog.layouts, *program, fps);
                    if fits && bound != 0 {
                        l.bind(bound);
                    }
                    fits
                }
                _ => false,
            };
            match (loaded, made) {
                (Some(l), _) if fits => {
                    (compiled, cached, inline, kernel) = put_in_place(prog, native, l);
                    whole = true;
                }
                (other, made) => {
                    if let Some(l) = other {
                        l.free();
                    }
                    let (fps, program) = made.expect("fingerprints made for a pack not taken");
                    let flows =
                        compile_flows(prog, native, root.as_ref(), &isa, &fps, program, bound);
                    (compiled, cached, inline, kernel) = flows.0;
                    why = flows.1;
                }
            }
        }
        Err(e) => why.push(format!("no code generator for this machine: {e}")),
    }
    native.ready.store(true, Ordering::Release);
    note_compiled(
        prog,
        (compiled, cached, inline, kernel),
        &why,
        whole,
        started,
    );
}

/// The code read ahead of a program ([`load_pack_ahead`]), for
/// [`compile_all`]: still being read, or read (`None` when it was not
/// there).
enum PackAhead {
    Thread(std::thread::JoinHandle<Option<LoadedPack>>),
    Loaded(Option<Box<LoadedPack>>),
}

/// Puts the code of pack `l`, found to be the code of `prog`, in place:
/// how many flows it compiles, all found in the cache, and how many
/// instructions their code makes inline and through the kernel.
fn put_in_place(prog: &Program, native: &Native, l: LoadedPack) -> (usize, usize, usize, usize) {
    for (&(k, ..), &f) in l.flows.iter().zip(&l.code) {
        native.env(prog, k).install(f);
    }
    perf_map(
        prog,
        l.flows
            .iter()
            .zip(&l.code)
            .map(|(&(k, ..), &f)| (k, f as *const u8)),
    );
    let n = l.flows.len();
    let (inline, kernel) = (l.inline, l.kernel);
    *native.module.lock().unwrap_or_else(|e| e.into_inner()) = Some(l.jit);
    native.ready.store(true, Ordering::Release);
    (n, n, inline, kernel)
}

/// What compiling the program of `prog` did, for `PROM_NATIVE_STATS` and
/// `PROM_TYPED_STATS`: how many flows were compiled, found in the cache,
/// and the instructions their code makes inline and through the kernel;
/// why the others were not; whether the program's code was read whole.
fn note_compiled(
    prog: &Program,
    (compiled, cached, inline, kernel): (usize, usize, usize, usize),
    why: &[String],
    whole: bool,
    started: Instant,
) {
    let interpreted = prog.flows.iter().filter(|f| !compiles(f)).count();
    super::super::native::note_typed(
        compiled,
        cached,
        interpreted,
        why,
        inline,
        kernel,
        started.elapsed(),
    );
    if std::env::var_os("PROM_TYPED_STATS").is_some() {
        eprintln!(
            "typed-native: {compiled} of {} flows compiled ({cached} from the cache{}) in {} us",
            prog.flows.len(),
            if whole {
                ", the program's code read whole"
            } else {
                ""
            },
            started.elapsed().as_micros()
        );
        // Never compiled, by design: they run on the typed VM (`together`,
        // or every value `dyn`).
        if interpreted > 0 {
            eprintln!("typed-native:   {interpreted} on the typed VM");
        }
        for w in why {
            eprintln!("typed-native:   not compiled: {w}");
        }
    }
}

/// How many flows were compiled, how many of those were found in the
/// cache, and how many instructions their code makes inline and through the
/// kernel; and why the others were not.
type Compiled = ((usize, usize, usize, usize), Vec<String>);

/// [`compile_all`] when the pack is not the program's: the code of each
/// flow found in the cache or compiled (and kept there), loaded and put in
/// place; then the pack written, when every flow compiled has its code.
fn compile_flows(
    prog: &Program,
    native: &Native,
    root: Option<&PathBuf>,
    isa: &OwnedTargetIsa,
    fps: &FlowCode,
    program: u128,
    bound: u64,
) -> Compiled {
    let n = prog.flows.len();
    let (mut compiled, mut cached, mut inline, mut kernel) = (0, 0, 0, 0);
    let mut why: Vec<String> = vec![];
    let key = root.map(|_| cache_key(&**isa, layouts_fingerprint(&prog.layouts)));
    let mut made: Vec<Option<(Result<Machine, String>, bool)>> = (0..n).map(|_| None).collect();
    let shared = Shared(prog, native);
    let isa_shared = SharedIsa(&**isa);
    super::super::tir::par_each(&mut made, |k, out| {
        let (prog, native) = (shared.0, shared.1);
        let Some((fp, speed)) = fps[k] else {
            return;
        };
        if native.stop.load(Ordering::Relaxed) {
            return;
        }
        let isa = isa_shared.0;
        let entry = root.zip(key.as_ref()).map(|(_, key)| {
            // The level it is compiled at is part of its name.
            let fp = format!("{fp:032x}{}", if speed { "-speed" } else { "" });
            (entry_path("native", key, &fp), fp, key)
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
        return ((0, 0, 0, 0), why);
    }
    let mut jit = JITModule::new(JITBuilder::with_isa(isa.clone(), default_libcall_names()));
    let sig = codegen::flow_signature(isa.default_call_conv(), 0);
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
                        ids[k] = Some((id, m.entry));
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
    let loaded = jit.finalize_definitions().is_ok();
    if loaded {
        // SAFETY: each entry is within its flow's code.
        let at = |&(id, entry): &(_, usize)| unsafe { jit.get_finalized_function(id).add(entry) };
        for (k, id) in ids.iter().enumerate() {
            if let Some(id) = id {
                let p = at(id);
                // SAFETY: compiled with the signature of `TFn`.
                native
                    .env(prog, k)
                    .install(unsafe { std::mem::transmute::<*const u8, TFn>(p) });
            }
        }
        perf_map(
            prog,
            ids.iter()
                .enumerate()
                .filter_map(|(k, id)| Some((k, at(id.as_ref()?)))),
        );
    } else {
        compiled = 0;
        why.push("the code could not be loaded".into());
    }
    *native.module.lock().unwrap_or_else(|e| e.into_inner()) = Some(jit);
    native.ready.store(true, Ordering::Release);
    // The pack, when every flow compiled has its code: written once the
    // code is in place, so that the run does not wait for it.
    let code: Vec<Option<&Machine>> = made
        .iter()
        .map(|m| match m {
            Some((Ok(m), _)) => Some(m),
            _ => None,
        })
        .collect();
    let whole = fps
        .iter()
        .zip(&code)
        .all(|(f, m)| f.is_some() == m.is_some());
    if let (Some(root), Some(key), true, true) = (root, &key, whole, loaded) {
        let text = pack_text(root);
        let path = entry_path("native", key, &text);
        write_entry(&path, key, &text, &encode_pack(bound, program, fps, &code));
    }
    ((compiled, cached, inline, kernel), why)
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
    let calls: Vec<(Piece<Pass>, usize, bool)> = prog
        .flows
        .iter()
        .map(|f| {
            let (passes, arity) = codegen::passes(&prog.layouts, f);
            (passes.into(), arity, codegen::gives_word(&prog.layouts, f))
        })
        .collect();
    let code = vec![None; prog.flows.len()];
    let flows: Vec<(usize, &[u32])> = prog.flows.iter().map(|f| (f.words, &*f.callees)).collect();
    native_of(
        &flows,
        pools,
        |p, k| p[k].words.as_ptr(),
        calls,
        code,
        vec![],
    )
}

/// The compiled program of `prog`, its flows' pools and calls made, and
/// the code of each flow `code` has in place: the others run with
/// [`k_interpreted`] until theirs is.
fn native_of(
    flows: &[(usize, &[u32])],
    pools: Vec<Pool>,
    pool_of: impl Fn(&[Pool], usize) -> *const W,
    calls: Vec<(Piece<Pass>, usize, bool)>,
    code: Vec<Option<TFn>>,
    consts: Vec<Vec<crate::runtime::tir::Konst>>,
) -> Native {
    let head = native_part(0, flows, &|_| None, pools, pool_of, calls, code, consts)
        .expect("every flow a flow of the program");
    Native::new(head, None)
}

/// The `Env`s of flows `first`, `first + 1`, ... of a program (`flows`:
/// each one's frame, in words, and the flows it runs, by number), their
/// pools and calls made, and the code of each flow `code` has in place:
/// the others run with [`k_interpreted`] until theirs is. A flow it runs
/// that is not one of these has its `Env` where `outside` says. `None`
/// when one is nowhere.
#[allow(clippy::too_many_arguments)]
pub(super) fn native_part(
    first: usize,
    flows: &[(usize, &[u32])],
    outside: &dyn Fn(u32) -> Option<*const Env>,
    pools: Vec<Pool>,
    pool_of: impl Fn(&[Pool], usize) -> *const W,
    calls: Vec<(Piece<Pass>, usize, bool)>,
    code: Vec<Option<TFn>>,
    consts: Vec<Vec<crate::runtime::tir::Konst>>,
) -> Option<NativePart> {
    let mut envs: Box<[Env]> = flows
        .iter()
        .enumerate()
        .map(|(k, &(words, _))| Env {
            code: AtomicUsize::new(code[k].unwrap_or(INTERP[calls[k].1]) as usize),
            words: words as u64,
            pool: pool_of(&pools, k),
            callees: std::ptr::null(),
            flow: (first + k) as u32,
            compiled: AtomicBool::new(code[k].is_some()),
            interp: INTERP[calls[k].1],
        })
        .collect();
    let insts = flows.iter().map(|_| OnceLock::new()).collect();
    let base = envs.as_ptr();
    let here = first..first + flows.len();
    // Every flow's callees in one block, one flow's after another's.
    let mut callees = Vec::with_capacity(flows.iter().map(|(_, c)| c.len()).sum());
    let mut starts = Vec::with_capacity(flows.len());
    for &(_, cs) in flows {
        starts.push(callees.len());
        for &g in cs {
            callees.push(match here.contains(&(g as usize)) {
                // SAFETY: a flow of these.
                true => unsafe { base.add(g as usize - first) },
                false => outside(g)?,
            });
        }
    }
    let callees: Box<[*const Env]> = callees.into();
    for (e, s) in envs.iter_mut().zip(starts) {
        // SAFETY: at most one past the end of the block.
        e.callees = unsafe { callees.as_ptr().add(s) };
    }
    Some(NativePart {
        first,
        envs,
        callees,
        pools,
        insts,
        consts,
        calls,
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Texts of every way a text is kept: in the value (0 to 14 bytes),
    /// views of a long string (short and long, at any start), long texts
    /// of their own and constants.
    fn texts() -> Vec<Text> {
        let long = "héllo, a text longer than what is kept in place, wörld!".repeat(3);
        let whole = Text::new(long.clone());
        let mut out = vec![];
        for n in 0..=16 {
            out.push(Text::from(&"abcdefghijklmnopq"[..n]));
            out.push(Text::from(&"abcdefghijklmnopX"[..n]));
        }
        let chars = long.chars().count();
        for from in [1, 2, 3, 8, 9] {
            for len in [0, 1, 7, 8, 9, 14, 15, 16, 17, 40, 100] {
                let to = (from + len).min(chars + 1) - 1;
                out.push(whole.chars_range(from, to));
                let own: String = long.chars().skip(from - 1).take(to + 1 - from).collect();
                out.push(Text::new(own));
            }
        }
        out.push(Text::constant(
            "a constant text of more than fourteen bytes",
        ));
        out.push(Text::new(
            "a constant text of more than fourteen bytes".to_string(),
        ));
        out.push(Text::new(long.replace('w', "W")));
        // The same length, a byte apart at each place: one of any length
        // from 1 to 40 bytes changed at its first, middle and last byte
        // (`shifted left by` and `rotated left by`).
        for n in 1..=40usize {
            let base: String = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGH"[..n].to_string();
            out.push(Text::new(base.clone()));
            for at in [0, n / 2, n - 1] {
                let mut b = base.clone().into_bytes();
                b[at] = b'#';
                out.push(Text::new(String::from_utf8(b).unwrap()));
            }
        }
        out.push(Text::new("shifted left by".to_string()));
        out.push(Text::new("rotated left by".to_string()));
        out.push(whole);
        out
    }

    /// `k_text_eq` written in prom (`selfhost/kernel.prom`, spec/system.md
    /// §14.4), compiled apart and linked into prom (`bare`): the same
    /// answer as the Rust one for every pair of [`texts`].
    #[test]
    fn k_text_eq_in_prom_is_the_rust_one() {
        let Some(f) = crate::selfhost::exported("k_text_eq") else {
            assert!(
                !crate::selfhost::has_linked_code(),
                "the selfhost code is linked without `k_text_eq`"
            );
            return;
        };
        // SAFETY: the code of `k_text_eq`, a C function of two addresses.
        let prom: unsafe extern "C" fn(*const Text, *const Text) -> i64 =
            unsafe { std::mem::transmute(f) };
        let all = texts();
        let mut same = 0;
        for a in &all {
            for b in &all {
                // SAFETY: two texts alive here.
                let (want, got) = unsafe { (k_text_eq(a, b), prom(a, b)) };
                assert_eq!(got, want, "{:?} and {:?}", a.as_str(), b.as_str());
                same += want;
            }
        }
        assert!(same > all.len() as i64, "pairs that are the same: {same}");
    }

    /// The frames of compiled flows (spec/typed.md §6.20): pushed and let
    /// go in turn, none crossing a megabyte, each written whole, the stack
    /// moving to the next chunk (made larger for a frame larger than a
    /// chunk) and back. Pure Rust: run under Miri too (`cargo +nightly miri
    /// test --lib tvm::tnative::tests`).
    #[test]
    fn frames_never_cross_a_megabyte() {
        let mut st = NStack::default();
        let sizes: &[usize] = if cfg!(miri) {
            &[24, 300_000, 400_000, 500_000, 16, CHUNK + 8, 8]
        } else {
            &[
                24,
                300_000,
                400_000,
                500_000,
                16,
                CHUNK + 8,
                8,
                700_000,
                900_000,
            ]
        };
        let mut held = vec![];
        for &n in sizes {
            let fr = st.push(n);
            assert!(!fr.is_null());
            let inside = st.chunks.iter().any(|&(p, size)| {
                p <= fr && fr.addr() + n < p.addr() + size && st.cur.addr() == fr.addr() + n
            });
            assert!(inside, "a frame of {n} bytes in one chunk");
            // SAFETY: the frame's bytes are the stack's, nothing else's.
            unsafe {
                std::ptr::write_bytes(fr, 0xab, n);
            }
            held.push(fr);
        }
        for (&fr, &n) in held.iter().zip(sizes).rev() {
            // SAFETY: as above: written whole, still there.
            assert_eq!(unsafe { fr.add(n - 1).read() }, 0xab);
            st.cur = fr;
        }
        assert_eq!(st.cur, held[0]);
        // Pushed again: the same chunks, none made.
        let chunks = st.chunks.len();
        for &n in sizes {
            st.push(n);
        }
        assert_eq!(st.chunks.len(), chunks);
    }

    /// After Cranelift's optimizations (spec/typed.md §6.29), an address in
    /// the frame given on (to a call, or stored) is made from the slot in
    /// the block of its use, after the last call before it, and what a load
    /// or a store takes as its address is a slot's address (which it folds
    /// in); each constant an instruction uses is made in its block, after
    /// the last call before it.
    #[test]
    fn frame_addresses_and_constants_are_made_where_used() {
        use cranelift_codegen::ir::{
            AbiParam, InstBuilder, InstructionData, Opcode, Signature, StackSlotData,
            StackSlotKind, types,
        };
        use cranelift_frontend::FunctionBuilder;
        let isa = host_isa(false).expect("this machine");
        let mut func = cranelift_codegen::ir::Function::new();
        func.signature.params = vec![AbiParam::new(types::I64); 2];
        func.signature.returns = vec![AbiParam::new(types::I64)];
        let mut fctx = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut func, &mut fctx);
        let mut sig = Signature::new(isa.default_call_conv());
        sig.params = vec![AbiParam::new(types::I64); 2];
        let sig = b.import_signature(sig);
        let (entry, cold, hot, out) = (
            b.create_block(),
            b.create_block(),
            b.create_block(),
            b.create_block(),
        );
        b.append_block_params_for_function_params(entry);
        b.append_block_param(out, types::I64);
        b.switch_to_block(entry);
        let (ctx, x) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let slot = StackSlotData::new(StackSlotKind::ExplicitSlot, 64, 3);
        let ss = b.create_sized_stack_slot(slot);
        let fr = b.ins().stack_addr(types::I64, ss, 0);
        let reg = b.ins().iadd_imm_s(fr, 16);
        let zero = b.ins().iconst(types::I64, 0);
        let five = b.ins().iconst(types::I64, 5);
        let m = cranelift_codegen::ir::MemFlagsData::trusted();
        b.ins().store(m, zero, fr, 8);
        b.ins().store(m, five, reg, 0);
        b.ins().store(m, reg, ctx, 0);
        b.ins().call_indirect(sig, x, &[reg, zero]);
        b.ins().store(m, zero, fr, 24);
        b.ins().brif(x, cold, &[], hot, &[]);
        b.switch_to_block(cold);
        b.set_cold_block(cold);
        b.ins().store(m, five, ctx, 8);
        let sum = b.ins().iadd(x, five);
        b.ins().store(m, sum, ctx, 16);
        b.ins().jump(out, &[zero.into()]);
        b.switch_to_block(hot);
        b.ins().call_indirect(sig, x, &[fr, reg]);
        b.ins().jump(out, &[five.into()]);
        b.switch_to_block(out);
        let r = b.block_params(out)[0];
        b.ins().return_(&[r]);
        b.seal_all_blocks();
        b.finalize(isa.frontend_config());
        codegen::after_optimizing(&mut func);
        let flags = cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder());
        cranelift_codegen::verify_function(&func, &flags).expect("a sound function");
        let (mut given, mut taken, mut constants) = (0, 0, 0);
        for bl in func.layout.blocks() {
            let insts: Vec<_> = func.layout.block_insts(bl).collect();
            for (k, &i) in insts.iter().enumerate() {
                let op = func.dfg.insts[i].opcode();
                if op == Opcode::StackAddr || op == Opcode::Iconst {
                    continue;
                }
                if func.dfg.inst_results(i).first() == Some(&reg) {
                    continue;
                }
                let address = match func.dfg.insts[i] {
                    InstructionData::Load { arg, .. } => Some(arg),
                    InstructionData::Store { args, .. } => Some(args[1]),
                    _ => None,
                };
                let values: Vec<_> = func.dfg.inst_values(i).collect();
                for v in values {
                    assert_ne!(v, reg, "an address made from the frame's, given on");
                    let Some(d) = func.dfg.value_def(v).inst() else {
                        continue;
                    };
                    // Made in this block, after its last call before `i`.
                    let here = || {
                        let at = insts[..k].iter().position(|&p| p == d);
                        let at = at.expect("made in the block");
                        let mut calls = insts[at..k].iter();
                        assert!(calls.all(|&p| !func.dfg.insts[p].opcode().is_call()));
                    };
                    match func.dfg.insts[d] {
                        InstructionData::StackAddr { .. } if address == Some(v) => {
                            // Folded into the load's or the store's address.
                            assert!(v == fr || insts[..k].contains(&d));
                            taken += 1;
                        }
                        InstructionData::StackAddr { .. } => {
                            here();
                            given += 1;
                        }
                        InstructionData::UnaryImm {
                            opcode: Opcode::Iconst,
                            ..
                        } => {
                            here();
                            constants += 1;
                        }
                        _ => {}
                    }
                }
            }
        }
        // Given: `reg` stored and passed, `fr` passed and `reg` with it.
        assert_eq!(given, 4);
        // Taken: the stores at 8, through `reg` and at 24.
        assert_eq!(taken, 3);
        assert_eq!(constants, 8);
        let mut cx = Context::for_function(func);
        cx.compile(&*isa, &mut ControlPlane::default())
            .expect("compiled");
    }
}
