//! The typed virtual machine (spec/typed.md §6.3, §6.6; M9 T6):
//! `PROM_ENGINE=vm`.
//!
//! It runs TIR ([`super::tir`]) with ownership explicit (§4.6) directly:
//!
//! - **Frames of typed slots.** A frame is a block of words on the
//!   engine's stack ([`Stack`]); each register is at the offset lowering
//!   gave it (`RegInfo::at`) and holds a value laid out as its type's
//!   layout says (`crate::typed`). Nothing is allocated per instruction;
//!   values are read and written in place.
//! - **One dispatch per instruction**, a `match` on [`Inst`]; the commonest
//!   ones are in the loop ([`Runtime::t_exec`]), the others in functions of
//!   their own, so that the loop stays small.
//! - **Counts** change only at `Dup`, `Drop` and `DropField` (and inside
//!   the instructions given values: records, lists, `with`, `add`, ...):
//!   views and moves are the same bytes.
//! - **Calls** follow §5.1: the values given are copied into the callee's
//!   frame; an input the callee borrows stays the caller's, one it takes is
//!   the callee's. Failures are returned (`Err(Halt)`), never unwound: the
//!   flow that fails drops what its unwind list says it holds.
//! - **Bridges** (§3.9, §5.3). A flow that cannot run typed (see [`Mode`])
//!   runs with every value `dyn` ([`Runtime::dynamic_program`], with the
//!   flows it runs): a typed flow that runs it gives it its values made
//!   `Value`s and adopts what it gives. Runs start
//!   through the flow's bridge ([`super::tir::Bridge`]), with today's
//!   checks and messages; what a run gives goes back through `ToDyn`.
//! - **Kernel functions** ([`kernel`]) and the operations on `dyn` values
//!   ([`dynops`]) are today's, with today's messages: on typed values where
//!   that is simple, through today's functions on `Value`s elsewhere.
//!
//! The TIR of every flow of a project is made, ownership made explicit and
//! verified once, the first time a flow of the project runs on this engine,
//! and kept with the project ([`Program`]; see [`cache`] for the copy kept
//! on disk).

use super::tir::{
    BlockId, Case, CmpOp, Conv, EXTRA, Inst, IntOp, Konst, Own, Part, Reg, Term, Tir, WHOLE, Why,
};
use super::*;
use crate::typed::layout::Body;
use crate::typed::{Kind, Layouts, Made, Niche, TKey, track, wr_ptr};
use crate::types::{Keys, TypeId};

mod dynops;
mod kernel;
pub(crate) use kernel::integer_of;
pub(crate) mod linked;
mod ops;
#[cfg(prom_native)]
mod tnative;
mod widen;
#[cfg(prom_native)]
pub(crate) use tnative::{LoadedPack, Native, TFn, ahead_of_time, host_isa, set_ahead_of_time};

/// Whether the typed native engine (`PROM_ENGINE=native`) compiles a
/// project's flows on a thread of its own while the program starts on the
/// typed virtual machine (the default; `PROM_NATIVE_BACKGROUND=0` turns it
/// off), or before the first run: for tests, which must run the compiled
/// code.
pub fn compile_in_background(on: bool) {
    #[cfg(prom_native)]
    tnative::set_background(on);
    #[cfg(not(prom_native))]
    let _ = on;
}
use ops::Op;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod carry_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod keep_tests;
#[cfg(test)]
mod tests;

/// A register as the engine reaches it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Slot {
    /// Its offset in the frame.
    at: u32,
    /// The size of its type's layout.
    size: u32,
    ty: TypeId,
}

/// Whether a flow runs on this engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Typed,
    /// Typed, with `together`: its branches run on threads of their own
    /// (unless [`Runtime::in_order`]), the values they read marked shared
    /// first (spec/typed.md §4.5). Not compiled to native code.
    Together,
    /// Lowered with every value `dyn`, for the reason given, as is every
    /// flow it runs: on the program [`Runtime::dynamic_program`] makes
    /// (spec/typed.md §6.74).
    Dynamic(&'static str),
}

/// [`Mode::Dynamic`]: the checker warned of a value that may be missing,
/// used unchecked (W0280), so its types may not hold where the flow runs
/// (spec/typed.md §6.6).
pub(crate) const UNSOUND: &str = "the checker warned of a value that may be missing (W0280)";
/// [`Mode::Dynamic`]: the flow gives a place a value that is never of the
/// checker's type for it (`Types::never_widens`), which the checker leaves
/// to the runtime's checks (spec/typed.md §2.4, §6.9).
pub(crate) const NEVER_FITS: &str = "a value that is never of the checker's type for its place";
/// [`Mode::Dynamic`]: the flow runs one that is [`UNSOUND`] or [`NEVER_FITS`].
pub(crate) const RUNS_UNSOUND: &str = "runs a flow whose types may not hold";
/// [`Mode::Dynamic`]: two inputs of one name (the last one is kept).
pub(crate) const SAME_NAMES: &str = "two inputs of one name";

/// How each flow of `tirs` (every flow of project `p`, in order) runs:
/// `unsound` says which flows' types may not hold (W0280).
pub(crate) fn modes(p: &Project, tirs: &[Tir], unsound: &[bool]) -> Vec<Mode> {
    let together: Vec<bool> = tirs.iter().map(runs_together).collect();
    modes_of(p, tirs, unsound, &together)
}

/// Whether `tir` runs branches together (`together`).
pub(crate) fn runs_together(tir: &Tir) -> bool {
    tir.blocks
        .iter()
        .any(|b| b.code.iter().any(|i| matches!(i, Inst::Together { .. })))
}

/// [`modes`], `together` saying which flows run branches together
/// ([`runs_together`]): worked out where each flow was read, while it was
/// at hand (`tir::keep::decode_flows_alone`).
pub(crate) fn modes_of(
    p: &Project,
    tirs: &[Tir],
    unsound: &[bool],
    together: &[bool],
) -> Vec<Mode> {
    let by_decl: HashMap<(usize, usize), usize> = tirs
        .iter()
        .enumerate()
        .map(|(k, t)| ((t.module, t.decl), k))
        .collect();
    let mut modes: Vec<Mode> = tirs
        .iter()
        .zip(unsound)
        .zip(together)
        .map(|((tir, &unsound), &together)| {
            let Decl::Flow(decl) = &p.modules[tir.module].decls().decls[tir.decl] else {
                unreachable!("the TIR of a flow")
            };
            let distinct = {
                let mut names: Vec<&str> = decl.inputs.iter().map(|i| i.name.as_str()).collect();
                names.sort_unstable();
                names.windows(2).all(|w| w[0] != w[1])
            };
            if unsound {
                Mode::Dynamic(UNSOUND)
            } else if tir.reasons.contains_key(super::tir::R_NEVER) {
                Mode::Dynamic(NEVER_FITS)
            } else if !distinct {
                Mode::Dynamic(SAME_NAMES)
            } else if together {
                Mode::Together
            } else {
                Mode::Typed
            }
        })
        .collect();
    // A flow that runs one whose types may not hold may not hold either.
    loop {
        let mut changed = false;
        for k in 0..modes.len() {
            if matches!(modes[k], Mode::Dynamic(_)) {
                continue;
            }
            let taints = tirs[k].calls.iter().any(|c| {
                matches!(modes[by_decl[&(c.module, c.decl)]], Mode::Dynamic(w) if w == UNSOUND || w == NEVER_FITS || w == RUNS_UNSOUND)
            });
            if taints {
                modes[k] = Mode::Dynamic(RUNS_UNSOUND);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    modes
}

/// An input of a flow of [`Runtime::dynamic_program`]: its name, the
/// shape its declaration names, and the key a value of that shape
/// remembers ([`Schema::shape_key`]).
pub(super) type InputShape = (String, Schema, Option<u64>);

/// The fields of the records `DynOp::Record(k)` makes, for list `k`: each
/// name, in order, and the value it takes (see [`Flow::records`]).
pub(super) type RecordLayout = (u32, Box<[(crate::value::Name, u32)]>);

#[cfg(test)]
thread_local! {
    /// For unit tests: runs started on this thread run with every value
    /// `dyn`, as [`every_flow_dyn`] makes every run do.
    pub(super) static EVERY_FLOW_DYN_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Set by [`every_flow_dyn`].
static EVERY_FLOW_DYN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes every run that starts from now on run with every value `dyn`
/// ([`Runtime::dynamic_program`]), as the flows the typed engines do not
/// run typed do: the lowering that does not trust the checker's types,
/// which `tests/engines.rs` compares the typed engines with.
/// `PROM_EVERY_FLOW_DYN=1` does the same for a whole process, a debugging
/// aid.
#[doc(hidden)]
pub fn every_flow_dyn(on: bool) {
    EVERY_FLOW_DYN.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether a run that starts now runs with every value `dyn`
/// ([`every_flow_dyn`]).
#[inline]
fn runs_every_flow_dyn() -> bool {
    #[cfg(test)]
    if EVERY_FLOW_DYN_HERE.with(|c| c.get()) {
        return true;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *ENV.get_or_init(|| std::env::var("PROM_EVERY_FLOW_DYN").is_ok_and(|v| v == "1")) {
            return true;
        }
    }
    EVERY_FLOW_DYN.load(std::sync::atomic::Ordering::Relaxed)
}

/// A part of a list shared by several owners: what each flow keeps of a
/// list made for all of them at once (one block rather than one each,
/// spec/typed.md §6.52). Reads as the slice.
#[derive(Clone)]
pub(crate) struct Piece<T> {
    all: Arc<[T]>,
    at: usize,
    len: usize,
}

impl<T> Piece<T> {
    /// The items of `all` from `at`, `len` of them.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn part(all: &Arc<[T]>, at: usize, len: usize) -> Piece<T> {
        assert!(at + len <= all.len(), "a part of the list");
        Piece {
            all: all.clone(),
            at,
            len,
        }
    }
}

impl<T> std::convert::From<Vec<T>> for Piece<T> {
    fn from(v: Vec<T>) -> Piece<T> {
        let len = v.len();
        Piece {
            all: v.into(),
            at: 0,
            len,
        }
    }
}

impl<T> std::ops::Deref for Piece<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        &self.all[self.at..self.at + self.len]
    }
}

pub(crate) struct Flow {
    /// Made with the program, or read from the binary when first needed
    /// (the selfhost programs', [`linked`]).
    pub tir: linked::LazyTir,
    slots: linked::LazySlots,
    /// What a run on machine code needs of its TIR, apart from it, for a
    /// flow linked into prom ([`Flow::apart`]).
    apart: linked::LazyApart,
    /// For each call, the flow it runs (its number in [`Program::flows`]).
    callees: Piece<u32>,
    /// The operations the engine runs ([`ops`]), made the first time it
    /// runs them ([`Flow::code`]): a flow whose machine code is in place
    /// before it first runs never needs them.
    code: std::sync::OnceLock<Box<ops::Code>>,
    /// The bytes of a new frame to zero ([`ops::zeroed`]), worked out the
    /// first time a frame is made on this engine ([`Flow::zero`]).
    zero: std::sync::OnceLock<Box<[(u32, u32)]>>,
    /// The size of a frame, in words.
    words: usize,
    pub mode: Mode,
}

impl Flow {
    fn runs_typed(&self) -> bool {
        !matches!(self.mode, Mode::Dynamic(_))
    }

    /// The operations of the flow, made the first time (`prog` is the
    /// program it is a flow of: the layouts, and where each flow it runs
    /// keeps its inputs).
    #[inline]
    fn code(&self, prog: &Program) -> &ops::Code {
        self.code.get_or_init(|| {
            let callees: Vec<ops::Callee> = self
                .callees
                .iter()
                .map(|&g| {
                    let c = &prog.flows[g as usize];
                    ops::Callee {
                        flow: ops::FlowRef(c),
                        // From what is kept apart from the TIR of a flow
                        // linked into prom: a flow called but not run yet
                        // has its TIR read only when it runs (spec/typed.md
                        // §6.63).
                        inputs: c.inputs().iter().map(|&r| c.slots[r as usize]).collect(),
                        own: std::ptr::eq(c, self),
                    }
                })
                .collect();
            let code = Box::new(ops::decode(
                &self.tir,
                &prog.layouts,
                &self.slots,
                &callees,
                self.zero(),
            ));
            // A debugging aid, as `PROM_TIR_DUMP`: the operations of the
            // flows named, as the typed engine first makes them.
            #[cfg(not(target_arch = "wasm32"))]
            if let Ok(names) = std::env::var("PROM_OPS_DUMP")
                && names.split(',').any(|n| n == self.tir.name)
            {
                eprintln!("ops flow {}: (zero {:?})", self.tir.name, code.zero);
                for (i, op) in code.ops.iter().enumerate() {
                    eprintln!("  {i:4} {op:?}");
                }
                for (i, r) in code.records.iter().enumerate() {
                    eprintln!(
                        "  record {i}: at {} {:?}, {} bytes; copies {:?}, bytes {:?}, words at {:?}, zero {:?}",
                        r.dst,
                        r.how,
                        r.size,
                        r.copies,
                        r.bytes,
                        r.words.iter().map(|w| w.0).collect::<Vec<_>>(),
                        r.zero
                    );
                }
            }
            code
        })
    }

    /// The bytes of a new frame of the flow to zero.
    #[inline]
    pub(crate) fn zero(&self) -> &[(u32, u32)] {
        if let Some(a) = self.apart() {
            return &a.zero;
        }
        self.zero
            .get_or_init(|| ops::zeroed(&self.tir, &self.slots))
    }

    /// What is kept apart from the TIR of a flow linked into prom: what a
    /// run on machine code needs of it (spec/typed.md §6.52). The methods
    /// below read it there, or in the TIR for any other flow.
    #[inline]
    fn apart(&self) -> Option<&tir::Apart> {
        self.apart.get()
    }

    /// [`Tir::texts`].
    pub(super) fn texts(&self) -> &[Text] {
        match self.apart() {
            Some(a) => &a.texts,
            None => &self.tir.texts,
        }
    }

    /// [`Tir::lists`].
    pub(super) fn lists(&self) -> &[Box<[Reg]>] {
        match self.apart() {
            Some(a) => &a.lists,
            None => &self.tir.lists,
        }
    }

    /// Unwind `u` ([`Tir::unwinds`]).
    #[cfg_attr(not(prom_native), allow(dead_code))]
    pub(super) fn unwind(&self, u: u32) -> &[Part] {
        match self.apart() {
            Some(a) => &a.unwinds[u as usize],
            None => &self.tir.unwinds[u as usize],
        }
    }

    /// [`Tir::switches`].
    pub(super) fn switches(&self) -> &[tir::SwitchInfo] {
        match self.apart() {
            Some(a) => &a.switches,
            None => &self.tir.switches,
        }
    }

    /// [`Tir::inputs`].
    pub(super) fn inputs(&self) -> &[Reg] {
        match self.apart() {
            Some(a) => &a.inputs,
            None => &self.tir.inputs,
        }
    }

    /// The [`Own`] of the `k`th input.
    pub(super) fn input_own(&self, k: usize) -> Own {
        match self.apart() {
            Some(a) => a.owns[k],
            None => self.tir.regs[self.tir.inputs[k] as usize].own,
        }
    }

    /// [`Tir::gives`].
    pub(super) fn gives(&self) -> TypeId {
        match self.apart() {
            Some(a) => a.gives,
            None => self.tir.gives,
        }
    }

    /// [`Bridge::inputs`].
    pub(super) fn bridge_inputs(&self) -> &[(String, TypeId, Option<Schema>)] {
        match self.apart() {
            Some(a) => &a.bridge,
            None => &self.tir.bridge.inputs,
        }
    }

    /// [`Bridge::flow`].
    pub(super) fn bridge_flow(&self) -> &str {
        match self.apart() {
            Some(a) => &a.flow,
            None => &self.tir.bridge.flow,
        }
    }

    /// The instruction at place `at` among the flow's, when it is one its
    /// machine code runs through the kernel and was kept apart; `None`
    /// otherwise (the TIR has it).
    #[cfg_attr(not(prom_native), allow(dead_code))]
    pub(super) fn kernel_inst(&self, at: u32) -> Option<&Inst> {
        let k = &self.apart()?.kernel;
        let i = k.binary_search_by_key(&at, |(a, _)| *a).ok()?;
        Some(&k[i].1)
    }
}

/// The hasher of [`Program::by_decl`]: its keys are the places of flows (a
/// module's number and a declaration's), made by prom and never read from
/// outside, so mixing the two numbers is enough; SipHash, the default,
/// takes longer than the lookup it is for (spec/typed.md §6.54).
#[derive(Default, Clone, Copy)]
pub(crate) struct DeclHasher(u64);

impl std::hash::Hasher for DeclHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

/// Flows by module and declaration ([`Program::by_decl`]).
pub(crate) type DeclMap = HashMap<(usize, usize), u32, std::hash::BuildHasherDefault<DeclHasher>>;

/// Each flow of a program by module and declaration ([`Program::by_decl`]).
pub(crate) enum ByDecl {
    Made(DeclMap),
    /// For a program linked into prom in parts: a table in the binary,
    /// sorted by module and declaration, so that a flow not read yet is
    /// found too ([`linked::flow_at`], spec/typed.md §6.70).
    #[cfg(not(target_arch = "wasm32"))]
    Linked(&'static [u8]),
}

impl ByDecl {
    /// The number of the flow that is declaration `decl` of module `m`.
    #[inline]
    pub(crate) fn get(&self, m: usize, decl: usize) -> Option<u32> {
        match self {
            ByDecl::Made(map) => map.get(&(m, decl)).copied(),
            #[cfg(not(target_arch = "wasm32"))]
            ByDecl::Linked(table) => linked::flow_at(table, m, decl),
        }
    }
}

/// The flows of a program, by number ([`Flow::callees`]): those made or
/// read with it, then, for a program linked into prom, its other parts,
/// each read the first time one of its flows is needed (a tool's flows,
/// `prom fmt`'s say, that a check never runs; spec/typed.md §6.70). In
/// the browser playground, whose program has one part, those read with
/// it.
pub(crate) struct Flows {
    head: Vec<Flow>,
    #[cfg(not(target_arch = "wasm32"))]
    tail: Option<Box<linked::Tail>>,
}

impl Flows {
    /// The flows `head`, every flow of the program.
    pub(crate) fn made(head: Vec<Flow>) -> Flows {
        Flows {
            head,
            #[cfg(not(target_arch = "wasm32"))]
            tail: None,
        }
    }

    /// The flows `head`, then those of `tail`, read when first needed.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn linked(head: Vec<Flow>, tail: Option<Box<linked::Tail>>) -> Flows {
        Flows { head, tail }
    }

    /// How many flows the program has, read or not.
    #[inline]
    pub(crate) fn len(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(t) = &self.tail {
            return t.len();
        }
        self.head.len()
    }

    /// Flow `k`, its part read now if it was not; `None` past the last.
    #[cfg_attr(not(prom_native), allow(dead_code))]
    #[inline]
    pub(crate) fn get(&self, k: usize) -> Option<&Flow> {
        match self.head.get(k) {
            Some(f) => Some(f),
            #[cfg(not(target_arch = "wasm32"))]
            None => self.tail.as_ref()?.flow(k),
            #[cfg(target_arch = "wasm32")]
            None => None,
        }
    }

    /// Every flow, in order: every part read.
    pub(crate) fn iter(&self) -> FlowsIter<'_> {
        FlowsIter {
            flows: self,
            next: 0,
        }
    }

    /// The number of `fl`, a flow of these.
    pub(crate) fn index_of(&self, fl: &Flow) -> usize {
        let at = (fl as *const Flow).addr();
        let head = self.head.as_ptr_range();
        if (head.start.addr()..head.end.addr()).contains(&at) {
            return (at - head.start.addr()) / std::mem::size_of::<Flow>();
        }
        #[cfg(not(target_arch = "wasm32"))]
        return self
            .tail
            .as_ref()
            .and_then(|t| t.index_of(at))
            .expect("a flow of the program");
        // Nothing is linked into the playground: every flow is in `head`.
        #[cfg(target_arch = "wasm32")]
        unreachable!("a flow of the program")
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cold]
    #[inline(never)]
    fn tail_flow(&self, k: usize) -> &Flow {
        self.tail
            .as_ref()
            .and_then(|t| t.flow(k))
            .unwrap_or_else(|| panic!("no flow {k} in a program of {}", self.len()))
    }
}

impl std::ops::Index<usize> for Flows {
    type Output = Flow;

    #[inline]
    fn index(&self, k: usize) -> &Flow {
        #[cfg(not(target_arch = "wasm32"))]
        return match self.head.get(k) {
            Some(f) => f,
            None => self.tail_flow(k),
        };
        #[cfg(target_arch = "wasm32")]
        return &self.head[k];
    }
}

/// Changed only in a program made in this process (tests), which has no
/// part read later.
impl std::ops::IndexMut<usize> for Flows {
    fn index_mut(&mut self, k: usize) -> &mut Flow {
        &mut self.head[k]
    }
}

/// [`Flows::iter`].
pub(crate) struct FlowsIter<'a> {
    flows: &'a Flows,
    next: usize,
}

impl<'a> Iterator for FlowsIter<'a> {
    type Item = &'a Flow;

    fn next(&mut self) -> Option<&'a Flow> {
        let f = self.flows.get(self.next)?;
        self.next += 1;
        Some(f)
    }
}

impl<'a> IntoIterator for &'a Flows {
    type Item = &'a Flow;
    type IntoIter = FlowsIter<'a>;

    fn into_iter(self) -> FlowsIter<'a> {
        self.iter()
    }
}

/// The TIR of every flow of a project, made ready for this engine, with
/// the layouts of its types. Made once per project ([`Runtime::typed_program`])
/// and kept with it.
pub(crate) struct Program {
    /// Shared with the project ([`Runtime::typed_layouts`]).
    pub layouts: Arc<Layouts>,
    pub flows: Flows,
    /// Each flow's number, by module and declaration (where a run starts).
    by_decl: ByDecl,
    /// For each type that a value given to an input is checked against
    /// (`FromDyn` of an input), today's shape of it (by `TypeId`).
    schemas: Vec<Option<Schema>>,
    /// How long making it took, in microseconds (`PROM_TYPED_STATS`).
    pub made_us: u128,
    /// For a program linked into prom ([`linked`]): the type table its TIR
    /// names.
    linked: Option<Arc<linked::LinkedTypes>>,
    /// Whether its flows were read from where the project keeps them
    /// between processes ([`Shapes::keep_program_in`]): then its TIR names
    /// the table kept with them, else the checker's ([`Program::types`]).
    kept: bool,
    /// When its flows were read from where the project keeps them: the
    /// checksum of the bytes they were read from. Code made for a program
    /// read from bytes of the same checksum, under the same key, is this
    /// program's (spec/typed.md §6.36).
    pub(crate) kept_sum: Option<u64>,
    /// The crossings ([`crate::typed::Crossings`]) runs of the project
    /// keep from one to the next.
    crossings: std::sync::Mutex<crate::typed::Crossings>,
    /// Whether it is [`Runtime::dynamic_program`]: every value `dyn`, run
    /// on the typed virtual machine only.
    pub(crate) dynamic: bool,
    /// For each flow: what its `dyn` operations work out once, made the
    /// first time one runs ([`Program::dyn_parts`]). Kept apart from
    /// [`Flow`], whose size the calls of every typed flow pay for
    /// (measured, spec/typed.md §6.74).
    dyn_parts: std::sync::OnceLock<Box<[DynParts]>>,
    /// Whether its flows were carried lowered by what runs the project (an
    /// executable made by `prom build`, [`Runtime::carry_program`]): then
    /// its type table is the one lowering takes, as for a program made in
    /// this process, and the flows lowered with every value `dyn` share
    /// its layouts.
    carried: bool,
    /// The signatures ownership gave its flows and which flows' types may
    /// not hold, for a program made here or read from bytes: what writing
    /// it as a lowered program needs besides it ([`Runtime::lowered_program`]).
    signed: Option<Box<(super::tir::Signatures, Vec<bool>)>>,
}

/// What the `dyn` operations of a flow work out once
/// ([`Program::dyn_parts`]).
#[derive(Default)]
pub(super) struct DynParts {
    /// The name of each input and the shape its declaration names, which
    /// `DynOp::Input` gives the value given (made the first time).
    pub(super) shapes: std::sync::OnceLock<Box<[InputShape]>>,
    /// The fields of each record the flow makes (`DynOp::Record`), by the
    /// list of their names: each name once, in order, with the value it
    /// takes (the last one given), made the first time one runs.
    pub(super) records: std::sync::OnceLock<Box<[RecordLayout]>>,
}

impl Program {
    /// What the `dyn` operations of `fl`, a flow of this program, work out
    /// once ([`DynParts`]).
    pub(super) fn dyn_parts(&self, fl: &Flow) -> &DynParts {
        let all = self
            .dyn_parts
            .get_or_init(|| (0..self.flows.len()).map(|_| DynParts::default()).collect());
        &all[self.flows.index_of(fl)]
    }

    /// The type table its TIR names.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn types<'s>(&'s self, rt: &'s Runtime<'_, '_>) -> &'s crate::types::Types {
        if let Some(t) = &self.linked {
            return t.get();
        }
        match rt.kept_program() {
            Some(k) if self.kept => &k.types,
            _ => rt.checked_types(),
        }
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let cx = self.crossings.get_mut().unwrap_or_else(|e| e.into_inner());
        cx.clear(&self.layouts);
    }
}

// SAFETY: the layouts hold blocks of options without fields, made once,
// immortal and never changed; everything else is plain data.
unsafe impl Send for Program {}
// SAFETY: as above: nothing in a program changes once it is made.
unsafe impl Sync for Program {}

/// A typed program read from where the project keeps it between processes
/// ([`Runtime::program_types`]; spec/typed.md §6.10): its type table and the
/// layouts of its types, read first, and its flows, read when the program
/// is made of them ([`Runtime::typed_program`]) or since the process
/// started ([`KeptAhead`]).
pub(crate) struct KeptProgram {
    types: Arc<crate::types::Types>,
    layouts: Arc<Layouts>,
    /// The checksum of the entry's payload: which bytes its flows are
    /// read from ([`Program::kept_sum`]).
    sum: u64,
    #[cfg(not(target_arch = "wasm32"))]
    flows: Mutex<Option<KeptFlows>>,
    /// Carried by what runs the project ([`Runtime::carry_program`]), not
    /// read from its cache.
    #[cfg(not(target_arch = "wasm32"))]
    carried: bool,
}

/// The flows of a typed program kept between processes: the entry's bytes
/// and where they start in them, read when the program is made; or the
/// thread that has been reading and verifying them since the process
/// started ([`KeptAhead`]), checked against the project when the program
/// is made.
#[cfg(not(target_arch = "wasm32"))]
enum KeptFlows {
    Bytes(crate::cache::Payload, usize),
    Ahead(std::thread::JoinHandle<Option<super::tir::keep::FlowsAlone>>),
    /// Read and checked against the project already: a lowered program's
    /// ([`Runtime::carry_program`]).
    Checked(super::tir::keep::Flows),
}

/// The type table of a typed program kept between processes and its
/// layouts, not yet checked against a project's declarations
/// (`tir::keep::types_declared`), with its flows.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct KeptRead {
    types: Arc<crate::types::Types>,
    layouts: Arc<Layouts>,
    sum: u64,
    flows: KeptFlows,
}

/// A lowered program the project carries ([`Runtime::carry_program`]):
/// the bytes of its typed program, which give lowering its types
/// ([`carried_types`]), and of its flows lowered with every value `dyn`,
/// read the first time one runs so ([`Runtime::carried_dynamic`]).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Carried {
    typed: &'static [u8],
    dynamic: &'static [u8],
    read: std::sync::OnceLock<Result<CarriedDyn, &'static str>>,
}

/// The flows lowered with every value `dyn` a project carries, by module
/// and declaration ([`Runtime::carried_dynamic`]).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type CarriedDyn = HashMap<(usize, usize), Tir>;

/// Why a project's carried program cannot run a flow with every value
/// `dyn` (its bytes passed the checksum but are not such flows): a run
/// time error, as an executable refuses a program it cannot read when it
/// starts (spec/tir-codec.md §6.2).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn carried_damaged(why: &str) -> Halt {
    Halt::Error(format!(
        "the program in this executable cannot be read: {why}; build it again with `prom build`"
    ))
}

/// The types lowering takes for a project that carries its lowered
/// program ([`Shapes::type_with`]): the table the program names, read
/// again (checked when it was given, [`Runtime::carry_program`]).
#[cfg(not(target_arch = "wasm32"))]
fn carried_types(p: &Project) -> crate::types::Types {
    let typed = p.shapes.carried.get().map_or(&[][..], |c| c.typed);
    super::tir::keep::decode_types_alone(typed)
        .expect("the type table carried was read when it was given")
        .0
}

/// The typed program kept with `key` in the store, read: its entry whole
/// and its type table one; its layouts made.
#[cfg(not(target_arch = "wasm32"))]
fn read_kept(key: &str) -> Option<KeptRead> {
    let (payload, types, closed, at) = read_kept_types(key)?;
    Some(KeptRead {
        layouts: Arc::new(Layouts::with_closed(&types, &closed)),
        types: Arc::new(types),
        sum: payload.sum(),
        flows: KeptFlows::Bytes(payload, at),
    })
}

/// Whether there is an entry of a typed program kept with `key` in the
/// store (not read: it may still not be whole). A run that finds one reads
/// its program from there rather than lowering, so needs no types from the
/// checker (spec/typed.md §6.56).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn kept_program_there(key: &str) -> bool {
    crate::cache::entry_there(&crate::cache::entry_path("typed", key, KEPT_TEXT))
}

/// The entry of the typed program kept with `key` in the store, whole, its
/// type table, which record types are closed, and where the flows start.
#[cfg(not(target_arch = "wasm32"))]
fn read_kept_types(
    key: &str,
) -> Option<(crate::cache::Payload, crate::types::Types, Vec<bool>, usize)> {
    let path = crate::cache::entry_path("typed", key, KEPT_TEXT);
    let payload = crate::cache::read_entry(&path, key, KEPT_TEXT)?;
    let (types, closed, at) = super::tir::keep::decode_types_alone(&payload)?;
    Some((payload, types, closed, at))
}

/// The types of a typed program read ahead ([`KeptAhead`]): the table, its
/// layouts and the checksum of the entry's payload.
#[cfg(not(target_arch = "wasm32"))]
type TypesRead = (Arc<crate::types::Types>, Arc<Layouts>, u64);

/// A typed program being read on a thread of its own before the project
/// it is for is made ([`KeptAhead::start`]), so that its types are ready
/// when the trees are and its flows are read and verified meanwhile: the
/// selfhost programs' (`crate::selfhost`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct KeptAhead {
    root: std::path::PathBuf,
    key: String,
    /// The types, given as soon as they are read.
    types: std::sync::mpsc::Receiver<Option<TypesRead>>,
    /// The same thread, which then reads and verifies the flows.
    flows: std::thread::JoinHandle<Option<super::tir::keep::FlowsAlone>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl KeptAhead {
    /// Starts reading the typed program kept under `root` with `key`;
    /// `None` when no thread can be started. Given to the project with
    /// [`Shapes::read_program_ahead`], it is used only when the project
    /// keeps its program there with that key ([`Shapes::keep_program_in`]),
    /// and checked against its declarations then. Once its types are
    /// given, the thread reads and verifies its flows, which needs no
    /// project (`tir::keep::decode_flows_alone`, spec/typed.md §6.49); what
    /// does is checked when the program is made of them.
    pub(crate) fn start(root: std::path::PathBuf, key: String) -> Option<KeptAhead> {
        let k = key.clone();
        let (give, types) = std::sync::mpsc::sync_channel(1);
        let flows = std::thread::Builder::new()
            .name("prom-kept".into())
            .spawn(move || {
                let Some((payload, types, closed, at)) = read_kept_types(&k) else {
                    let _ = give.send(None);
                    return None;
                };
                // The flows are read on threads while the layouts are made
                // here; they are verified once the layouts are there.
                let types = Arc::new(types);
                let flows = std::thread::scope(|scope| {
                    let read = std::thread::Builder::new()
                        .name("prom-kept-read".into())
                        .spawn_scoped(scope, || {
                            super::tir::keep::read_flows(&types, &payload[at..])
                        });
                    let layouts = Arc::new(Layouts::with_closed(&types, &closed));
                    let _ = give.send(Some((types.clone(), layouts.clone(), payload.sum())));
                    let read = match read {
                        Ok(h) => h.join().ok().flatten(),
                        Err(_) => super::tir::keep::read_flows(&types, &payload[at..]),
                    };
                    Some((read?, layouts))
                });
                let (read, layouts) = flows?;
                super::tir::keep::verify_flows(read, &types, &layouts)
            })
            .ok()?;
        Some(KeptAhead {
            root,
            key,
            types,
            flows,
        })
    }

    /// What was read: the types once they are, the flows read on meanwhile.
    fn read(self) -> Option<KeptRead> {
        let (types, layouts, sum) = self.types.recv().ok()??;
        Some(KeptRead {
            types,
            layouts,
            sum,
            flows: KeptFlows::Ahead(self.flows),
        })
    }
}

/// The flows of a typed program kept between processes, read and checked
/// ([`Runtime::kept_flows`]): the TIR of each, which ones' types may not
/// hold, and how each runs ([`modes`]).
type KeptTirs = (Vec<Tir>, Vec<bool>, Vec<Mode>, super::tir::Signatures);

/// What writing a typed program made in this process needs besides it: the
/// signatures ownership gave its flows, and which flows' types may not hold.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct ToKeep {
    sigs: super::tir::Signatures,
    unsound: Vec<bool>,
}

/// The source text of the entry of a typed program (its key names the
/// project and the build): one entry per key.
#[cfg(not(target_arch = "wasm32"))]
const KEPT_TEXT: &str = "typed program";

/// The engine's stack of frames: chunks of words that never move, so that
/// the address of a frame stays good while flows it runs push theirs.
pub(crate) struct Stack {
    /// Each chunk's words and how many: reached only through these
    /// pointers (frames below the top keep theirs while others are made).
    chunks: Vec<(*mut u64, usize)>,
    chunk: usize,
    top: usize,
    /// `chunks[chunk]` (null and 0 before the first frame), so that a
    /// frame that fits is one comparison away.
    cur: *mut u64,
    cur_len: usize,
    /// The values that crossed between typed memory and `Value`s in this
    /// run, so that one that crosses again is not converted again.
    cx: crate::typed::Crossings,
    /// The layouts the crossings were made with (the program's).
    layouts: Option<std::ptr::NonNull<Layouts>>,
    /// The frames of compiled flows (`PROM_ENGINE=native`).
    #[cfg(prom_native)]
    native: tnative::NStack,
    /// What the next run is given typed ([`Runtime::give_typed`]).
    given: Option<GivenTyped>,
    /// The field of what the next run gives to take typed
    /// ([`Runtime::take_typed`]), and what was taken.
    take: Option<&'static str>,
    taken: Option<TakenTyped>,
}

/// The items of a list that a run gave in a field of its record
/// ([`Runtime::take_typed`]), typed: each in memory of its own, holding a
/// count of what it holds, dropped with this.
pub(crate) struct TakenTyped {
    pub layouts: Arc<Layouts>,
    pub ty: TypeId,
    items: Vec<Box<[u64]>>,
}

// SAFETY: the run that made the items is over, and the items are only read
// (written as images, `crate::typed::image::encode`, on several threads)
// until this is dropped, on the thread that asked for them, before another
// run: no count of what they hold changes meanwhile.
unsafe impl Send for TakenTyped {}
// SAFETY: as above.
unsafe impl Sync for TakenTyped {}

impl TakenTyped {
    /// Item `i`, at its address: to be read, never dropped or changed.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn get(&self, i: usize) -> Option<*const u8> {
        self.items.get(i).map(|m| m.as_ptr() as *const u8)
    }

    /// How many items were taken.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn count(&self) -> usize {
        self.items.len()
    }
}

impl Drop for TakenTyped {
    fn drop(&mut self) {
        for m in &mut self.items {
            // SAFETY: a value of `ty`, made with `layouts`, held here.
            unsafe { self.layouts.drop_value(self.ty, m.as_mut_ptr() as *mut u8) };
        }
    }
}

impl Engine {
    /// Whether runs on this engine take values made typed before them
    /// ([`GivenTyped`], [`Runtime::adopt_ahead`]): unless blocks are
    /// counted (a run then starts with none made before it).
    pub(crate) fn takes_typed(self) -> bool {
        !counting()
    }
}

/// Values given typed to the next [`Runtime::run`], in place of field
/// `field` of items of its input `input` (a list of records whose field is
/// optional and left out in the `Value`s given): for each, the item and
/// the value, loaded with `layouts` (`crate::typed::image`). On the typed
/// engines, when the flow runs typed with those layouts, each is written
/// into the item made typed; anywhere else, each is made a `Value` and put
/// in the item first. Either way the run sees the same items.
pub(crate) struct GivenTyped {
    pub input: &'static str,
    pub field: &'static str,
    pub layouts: Arc<Layouts>,
    pub items: Vec<(usize, crate::typed::image::Loaded)>,
}

impl GivenTyped {
    /// Puts each value, made a `Value`, in its item of `inputs[k]`.
    fn into_values(self, k: usize, inputs: &mut [Option<Value>]) {
        let Some(Some(Value::List(list))) = inputs.get(k) else {
            return;
        };
        let mut items: Vec<Value> = list.iter().cloned().collect();
        for (i, v) in &self.items {
            // SAFETY: loaded with these layouts, a value of its type.
            let v = unsafe { self.layouts.to_dyn(v.ty(), v.as_ptr()) };
            if let Some(Value::Record(r)) = items.get(*i) {
                let mut fields = r.to_fields();
                fields.insert_str(self.field, v);
                items[*i] = Value::from_fields(fields);
            }
        }
        inputs[k] = Some(Value::list(items));
    }
}

/// What [`Runtime::t_enter`] did.
enum Entered {
    /// Ran the flow: what it gave, or how it failed.
    Ran(Result<Value, Halt>),
    /// Did not run it: a value given holds a field a closed record type
    /// does not declare (spec/typed.md §6.35). The values given, back.
    Closed(Vec<Option<Value>>, Option<(usize, GivenTyped)>),
}

/// A flow the loop of the typed engine runs another one in
/// ([`Runtime::t_exec`]): where to come back to. Kept in the words just
/// before the callee's frame ([`Stack::push_linked`]), so that its `Ret`
/// finds it from its own frame, with no other load first.
struct Saved {
    fl: *const Flow,
    /// The flow's operations (`fl.code`, found once), and their first.
    code: *const ops::Code,
    /// The operation after the `Call`, in the caller's operations.
    pc: *const Op,
    fr: *mut u8,
    /// Where what the callee gives goes: the `Call`'s register, in `fr`.
    out: *mut u8,
    /// Where the stack was before the callee's frame.
    mark: Mark,
    /// How many levels deeper than the caller the callee runs: 1, or more
    /// for a call made below the caller's own level (`CallPlan::more`).
    levels: u32,
}

/// The bytes of a [`Saved`] before a frame ([`Stack::push_linked`]), in
/// whole words (64 bytes; 40 in WebAssembly, whose pointers are 4).
const LINK: usize = std::mem::size_of::<Saved>().next_multiple_of(8);
const _: () = assert!(std::mem::align_of::<Saved>() <= 8);

/// Where the stack was before a frame was pushed ([`Stack::pop`]).
#[derive(Clone, Copy)]
struct Mark {
    chunk: usize,
    top: usize,
}

const CHUNK_WORDS: usize = 1 << 16;

impl Default for Stack {
    fn default() -> Stack {
        Stack {
            chunks: vec![],
            chunk: 0,
            top: 0,
            cur: std::ptr::null_mut(),
            cur_len: 0,
            cx: Default::default(),
            layouts: None,
            #[cfg(prom_native)]
            native: Default::default(),
            given: None,
            take: None,
            taken: None,
        }
    }
}

impl Stack {
    #[inline(always)]
    fn mark(&self) -> Mark {
        Mark {
            chunk: self.chunk,
            top: self.top,
        }
    }

    /// A frame of `words` words, those of `zero` (byte ranges) zeroed: the
    /// registers some path reads before it writes them (zeroes are a value
    /// of every type that dropping frees nothing for). The others are
    /// written before they are read (the verifier proves it): in debug
    /// builds they are filled with a pattern no value has instead.
    #[inline(always)]
    fn push(&mut self, words: usize, zero: &[(u32, u32)]) -> *mut u8 {
        self.push_after(0, words, zero)
    }

    /// [`Stack::push`] of a frame with room for a [`Saved`] just before
    /// it (in the same chunk), left for the caller to write.
    #[inline(always)]
    fn push_linked(&mut self, words: usize, zero: &[(u32, u32)]) -> *mut u8 {
        self.push_after(LINK / 8, words, zero)
    }

    /// [`Stack::push`] of a frame `before` words past the top.
    #[inline(always)]
    fn push_after(&mut self, before: usize, words: usize, zero: &[(u32, u32)]) -> *mut u8 {
        if self.top + before + words > self.cur_len {
            self.next_chunk(before + words);
        }
        self.top += before;
        // SAFETY: `words` words of the chunk from `top` are free.
        unsafe {
            let frame = self.cur.add(self.top);
            if cfg!(debug_assertions) {
                std::ptr::write_bytes(frame, 0xAB, words);
            }
            for &(from, to) in zero {
                let (at, n) = (from as usize / 8, (to - from) as usize / 8);
                match n {
                    1 => frame.add(at).write(0),
                    _ => zero_bytes(frame.add(at) as *mut u8, n * 8),
                }
            }
            self.top += words;
            frame as *mut u8
        }
    }

    /// Room for a frame of `words` words: the next chunk, made (or made
    /// larger) if it must be.
    #[cold]
    #[inline(never)]
    fn next_chunk(&mut self, words: usize) {
        let new_chunk = |n: usize| {
            let n = CHUNK_WORDS.max(n);
            (
                Box::into_raw(vec![0u64; n].into_boxed_slice()) as *mut u64,
                n,
            )
        };
        if self.chunks.is_empty() {
            self.chunks.push(new_chunk(words));
        }
        if self.top + words > self.chunks[self.chunk].1 {
            self.chunk += 1;
            self.top = 0;
            if self.chunk == self.chunks.len() {
                self.chunks.push(new_chunk(words));
            } else if self.chunks[self.chunk].1 < words {
                // No frame is in it: a larger one in its place.
                let (old, n) = self.chunks[self.chunk];
                // SAFETY: made by `new_chunk`, of `n` words.
                drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(old, n)) });
                self.chunks[self.chunk] = new_chunk(words);
            }
        }
        (self.cur, self.cur_len) = self.chunks[self.chunk];
    }

    #[inline(always)]
    fn pop(&mut self, m: Mark) {
        if m.chunk != self.chunk {
            self.chunk = m.chunk;
            (self.cur, self.cur_len) = self.chunks[m.chunk];
        }
        self.top = m.top;
    }
}

// SAFETY: the stack's frames (and crossings) hold typed values whose blocks
// are this stack's, or shared (counted atomically, spec/typed.md §4.7): a
// stack moves whole, with every count of one thread it holds; the layouts it
// points to are shared and never changed.
unsafe impl Send for Stack {}

impl Drop for Stack {
    fn drop(&mut self) {
        for &(c, n) in &self.chunks {
            // SAFETY: made in `push`, of `n` words; no frame is used now.
            drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(c, n)) });
        }
        // The crossings hold counts of typed blocks: let them go with the
        // layouts they were made with.
        if let Some(l) = self.layouts {
            // SAFETY: the layouts are the program's, kept by the project,
            // which outlives every runtime of it (and so this stack).
            self.cx.clear(unsafe { l.as_ref() });
        }
    }
}

/// Whether runs on this engine count their blocks (debug builds): set by
/// tests, or `PROM_TYPED_TRACK=1`. A run that leaves a block, frees one
/// twice or touches a freed one panics.
static TRACK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Makes runs on the typed engine count their blocks (in debug builds; in
/// release builds blocks are never counted): a run that ends with a block
/// it made still there panics, naming how many, and so does one that frees
/// a block twice. For tests (`tests/engines.rs`).
#[doc(hidden)]
pub fn count_blocks(on: bool) {
    TRACK.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
}

/// The program linked into prom read: since the process started, on a
/// thread of its own ([`Linked::ahead`]), or now. In the browser
/// playground, now (spec/typed.md §6.63).
fn linked_read(l: &Linked) -> Option<linked::Read> {
    #[cfg(not(target_arch = "wasm32"))]
    return l.ahead.take().or_else(|| linked::read(l.program));
    #[cfg(target_arch = "wasm32")]
    return linked::read(l.program);
}

fn counting() -> bool {
    if !cfg!(debug_assertions) {
        return false;
    }
    match TRACK.load(std::sync::atomic::Ordering::Relaxed) {
        0 => {
            let on = std::env::var("PROM_TYPED_TRACK").is_ok_and(|v| v == "1");
            count_blocks(on);
            on
        }
        n => n == 2,
    }
}

fn too_deep(limit: usize) -> Halt {
    Halt::Error(says::too_deep(limit))
}

/// A word copied as it is, pointers with their provenance.
type W = std::mem::MaybeUninit<u64>;

/// `Op::DropExtra` of an `extra` word that is not null: out of the loop,
/// as it almost never is.
///
/// # Safety
///
/// An `extra` word at `p`, held by the frame.
#[cold]
#[inline(never)]
unsafe fn drop_extra_cold(l: &Layouts, p: *mut u8) {
    // SAFETY: as the caller promises.
    unsafe { l.drop_extra_at(p) }
}

/// The block a switch on text `x` goes to (`Op::SwitchText`): a case of
/// at most `INLINE` bytes found by its words, a longer one compared in
/// turn.
#[inline(never)]
fn t_switch_text(tir: &Tir, s: &ops::TextSwitch, x: &Text) -> BlockId {
    match x.short_words() {
        Some(w) => s.find(w).unwrap_or(s.default),
        None => {
            let cases = &tir.switches[s.table as usize].cases;
            for &i in s.long.iter() {
                if let (Case::Text(t), b) = &cases[i as usize]
                    && x.same(t)
                {
                    return *b;
                }
            }
            s.default
        }
    }
}

/// Makes a record by its plan (`Op::Record`): the values given are moved
/// into it, the fields left out made `missing`.
///
/// # Safety
///
/// `plan` is that of an `Inst::Record` of the flow whose frame is `fr`,
/// whose values are there to be given.
#[inline(never)]
unsafe fn t_record_plan(l: &Layouts, plan: &ops::RecordPlan, fr: *mut u8) {
    let size = plan.size as usize;
    // SAFETY: as the caller promises; the body is zeroed before its
    // fields are written (a new block is).
    unsafe {
        let base = match plan.how {
            ops::RecordHow::InPlace | ops::RecordHow::InPlaceVariant { .. } => {
                return t_record_in(plan, fr, fr.add(plan.dst as usize));
            }
            ops::RecordHow::Boxed => {
                let b = Layouts::new_block(8 + size);
                wr_ptr(fr.add(plan.dst as usize), b);
                b.add(8)
            }
            ops::RecordHow::Variant { o } => {
                let b = Layouts::new_block(8 + size);
                (b.add(8) as *mut u64).write(o);
                wr_ptr(fr.add(plan.dst as usize), b);
                b.add(8)
            }
            ops::RecordHow::Fixed { ty, o } => {
                let b = l.option_block(ty, o as usize).expect("an option's block");
                wr_ptr(fr.add(plan.dst as usize), b);
                return;
            }
        };
        record_fields(plan, fr, base);
    }
}

/// [`t_record_plan`] of a record kept in place, made at `at` (in the frame,
/// or in a list's room).
///
/// # Safety
///
/// As [`t_record_plan`]'s; `plan.size` bytes at `at`, aligned to 8.
#[inline(always)]
unsafe fn t_record_in(plan: &ops::RecordPlan, fr: *mut u8, at: *mut u8) {
    // SAFETY: as the caller promises.
    unsafe {
        for &(off, n) in plan.zero.iter() {
            zero_bytes(at.add(off as usize), n as usize);
        }
        if let ops::RecordHow::InPlaceVariant { w } = plan.how {
            (at as *mut u64).write(w);
        }
        record_fields(plan, fr, at);
    }
}

/// The fields of a record made by `plan`, written to its body at `base`.
///
/// # Safety
///
/// As [`t_record_plan`]'s; the body at `base` zeroed.
#[inline(always)]
unsafe fn record_fields(plan: &ops::RecordPlan, fr: *mut u8, base: *mut u8) {
    // SAFETY: as the caller promises.
    unsafe {
        for &(off, src, n) in plan.copies.iter() {
            copy_bytes(base.add(off as usize), fr.add(src as usize), n as usize);
        }
        for &(off, b) in plan.bytes.iter() {
            *base.add(off as usize) = b;
        }
        for &(off, w) in plan.words.iter() {
            (base.add(off as usize) as *mut W).write(w);
        }
    }
}

/// Runs `Inst::With`s by their plan (`Op::With`): the record moved from
/// `src` to `dst` (a block held more than once copied), each field given
/// its value.
///
/// # Safety
///
/// `plan` is that of the flow whose frame is `fr`; the record and the
/// values are there to be given.
#[inline(always)]
unsafe fn t_with_plan(l: &Layouts, plan: &ops::WithPlan, fr: *mut u8) {
    // SAFETY: as the caller promises.
    unsafe {
        let size = plan.size as usize;
        let base = if plan.boxed {
            let b = block_of(fr.add(plan.src as usize));
            let b = if Layouts::held_once(b) {
                b
            } else {
                with_copy(l, plan.ty, b)
            };
            wr_ptr(fr.add(plan.dst as usize), b);
            b.add(8)
        } else {
            if plan.dst != plan.src {
                copy_bytes(fr.add(plan.dst as usize), fr.add(plan.src as usize), size);
            }
            fr.add(plan.dst as usize)
        };
        with_fields(l, plan, fr, base);
    }
}

/// The fields `plan` gives values, written to the record's body at `base`.
///
/// # Safety
///
/// As [`t_with_plan`]'s; the record's body at `base`.
#[inline(always)]
unsafe fn with_fields(l: &Layouts, plan: &ops::WithPlan, fr: *mut u8, base: *mut u8) {
    // SAFETY: as the caller promises.
    unsafe {
        if !plan.words.is_empty() {
            for &(off, val) in plan.words.iter() {
                (base.add(off as usize) as *mut W).write((fr.add(val as usize) as *const W).read());
            }
            return;
        }
        for f in plan.fields.iter() {
            let (to, from) = (base.add(f.off as usize), fr.add(f.val as usize));
            match f.drop {
                false => copy_bytes(to, from, f.size as usize),
                true => with_drop(l, f, to, from),
            }
            if let Some(bit) = f.bit {
                Layouts::put_bit(base.add(plan.absent as usize), bit, false);
            }
        }
    }
}

/// A copy of the boxed record `b` of type `ty` in a block of its own
/// (`b` held more than once: one count of it let go).
#[inline(never)]
unsafe fn with_copy(l: &Layouts, ty: TypeId, b: *mut u8) -> *mut u8 {
    let (body, _) = record_of(l, ty);
    // SAFETY: a block of a record of `ty`.
    unsafe {
        let copy = Layouts::new_block(8 + body.size);
        l.copy_body(body, b.add(8), copy.add(8));
        l.release_block(ty, b);
        copy
    }
}

/// A field that holds pointers given the value at `from`: the value kept
/// aside first (it may be a view inside the old one), the old one dropped.
#[inline(never)]
unsafe fn with_drop(l: &Layouts, f: &ops::WithField, to: *mut u8, from: *const u8) {
    let size = f.size as usize;
    let mut tmp = [0u64; 32];
    let mut big = vec![];
    let keep: *mut u8 = if size <= 256 {
        tmp.as_mut_ptr() as *mut u8
    } else {
        big = vec![0u64; size.div_ceil(8)];
        big.as_mut_ptr() as *mut u8
    };
    // SAFETY: a field of `size` bytes at `to`, a value of its type at
    // `from`.
    unsafe {
        std::ptr::copy_nonoverlapping(from, keep, size);
        l.drop_value(f.ty, to);
        std::ptr::copy_nonoverlapping(keep, to, size);
    }
    drop(big);
}

/// The room for one more item of `size` bytes at the end of list block
/// `b`, its length counted already, when the list is held once and has
/// room; else `None` (`push_item` then adds it).
///
/// # Safety
///
/// `b` is the block of a list of items of `size` bytes, held by the
/// caller; the item must be written to the room before the list is read.
#[inline(always)]
unsafe fn list_room(b: *mut u8, size: usize) -> Option<*mut u8> {
    // SAFETY: as the caller promises.
    unsafe {
        if b != Layouts::empty_list_block() && Layouts::held_once(b) {
            let (len, cap) = Layouts::list_len_cap(b);
            if len < cap {
                (b.add(8) as *mut u64).write((len + 1) as u64);
                return Some(b.add(24 + len * size));
            }
        }
        None
    }
}

/// Zeroes `size` bytes at `p` (aligned to 8 when `size` is a multiple of
/// 8): of 8 to 64 bytes in at most two writes, which may overlap, not a
/// call of `memset`.
#[inline(always)]
unsafe fn zero_bytes(p: *mut u8, size: usize) {
    // SAFETY: as the caller promises.
    unsafe {
        if size.is_multiple_of(8) && size.wrapping_sub(8) < 64 {
            if size <= 16 {
                (p as *mut u64).write(0);
                (p.add(size - 8) as *mut u64).write(0);
            } else if size <= 32 {
                (p as *mut [u64; 2]).write([0; 2]);
                (p.add(size - 16) as *mut [u64; 2]).write([0; 2]);
            } else {
                (p as *mut [u64; 4]).write([0; 4]);
                (p.add(size - 32) as *mut [u64; 4]).write([0; 4]);
            }
        } else {
            std::ptr::write_bytes(p, 0, size);
        }
    }
}

/// Copies `size` bytes (a register's value) from `src` to `dst`; the two
/// may be the same.
#[inline(always)]
unsafe fn copy_bytes(dst: *mut u8, src: *const u8, size: usize) {
    // SAFETY: as the caller promises: both hold `size` bytes, aligned to 8
    // when `size` is a multiple of 8.
    // Tests in turn, not a `match` (which would be a table of places, a
    // jump the processor often guesses wrong in the engine's loop).
    unsafe {
        let (s, d) = (src as *const W, dst as *mut W);
        if size == 8 {
            d.write(s.read());
        } else if size.is_multiple_of(8) && size.wrapping_sub(16) <= 48 {
            // Of 16 to 64 bytes: the first and the last 16 or 32 bytes,
            // which may overlap (`dst` is `src` or apart from it, so each
            // byte gets its value either way): no loop, and no call of
            // `memmove` (each copy of a size known here is a load and a
            // store of registers).
            if size <= 32 {
                std::ptr::copy(s as *const [W; 2], d as *mut [W; 2], 1);
                let (s, d) = (s.byte_add(size - 16), d.byte_add(size - 16));
                std::ptr::copy(s as *const [W; 2], d as *mut [W; 2], 1);
            } else {
                std::ptr::copy(s as *const [W; 4], d as *mut [W; 4], 1);
                let (s, d) = (s.byte_add(size - 32), d.byte_add(size - 32));
                std::ptr::copy(s as *const [W; 4], d as *mut [W; 4], 1);
            }
        } else if size == 1 {
            *dst = *src;
        } else {
            std::ptr::copy(src, dst, size);
        }
    }
}

impl Flow {
    #[inline(always)]
    fn slot(&self, r: Reg) -> Slot {
        debug_assert!((r as usize) < self.slots.len());
        // SAFETY: the TIR is verified: every register it names is in the
        // frame.
        unsafe { *self.slots.get_unchecked(r as usize) }
    }

    /// Where register `r` is in frame `fr`.
    #[inline(always)]
    fn at(&self, fr: *mut u8, r: Reg) -> *mut u8 {
        // SAFETY: the register's offset is inside the frame.
        unsafe { fr.add(self.slot(r).at as usize) }
    }

    #[inline(always)]
    fn ty(&self, r: Reg) -> TypeId {
        self.slot(r).ty
    }

    #[inline(always)]
    fn int(&self, fr: *mut u8, r: Reg) -> i64 {
        // SAFETY: an integer register.
        unsafe { (self.at(fr, r) as *const i64).read() }
    }

    #[inline(always)]
    fn set_int(&self, fr: *mut u8, r: Reg, v: i64) {
        // SAFETY: an integer register.
        unsafe { (self.at(fr, r) as *mut i64).write(v) }
    }

    #[inline(always)]
    fn set_bool(&self, fr: *mut u8, r: Reg, v: bool) {
        // SAFETY: a yes/no register.
        unsafe { *self.at(fr, r) = u8::from(v) }
    }

    #[inline(always)]
    fn text<'f>(&self, fr: *mut u8, r: Reg) -> &'f Text {
        // SAFETY: a text register, alive while the instruction runs.
        unsafe { &*(self.at(fr, r) as *const Text) }
    }

    /// The key in register `r` of a table keyed by `keys`.
    #[inline(always)]
    fn key<'f>(&self, fr: *mut u8, r: Reg, keys: Keys) -> TKey<'f> {
        match keys {
            Keys::Text => TKey::Text(self.text(fr, r)),
            Keys::Integer => TKey::Int(self.int(fr, r)),
        }
    }

    #[inline(always)]
    fn bytes<'f>(&self, fr: *mut u8, r: Reg) -> &'f crate::value::Bytes {
        // SAFETY: a register of bytes, alive while the instruction runs.
        unsafe { &*(self.at(fr, r) as *const crate::value::Bytes) }
    }

    /// A number register as a `Value` (whole or not).
    #[inline(always)]
    fn number_value(&self, fr: *mut u8, r: Reg) -> Value {
        let p = self.at(fr, r);
        // SAFETY: a number register: its tag, then an `i64` or an `f64`.
        unsafe {
            match *p {
                crate::typed::layout::NUMBER_WHOLE => Value::Int((p.add(8) as *const i64).read()),
                _ => Value::Num((p.add(8) as *const f64).read()),
            }
        }
    }

    #[inline(always)]
    fn value<'f>(&self, fr: *mut u8, r: Reg) -> &'f Value {
        // SAFETY: a `dyn` register, alive while the instruction runs.
        unsafe { &*(self.at(fr, r) as *const Value) }
    }

    /// Copies the bytes of register `src` into `dst` (of one size).
    #[inline(always)]
    fn copy(&self, fr: *mut u8, dst: Reg, src: Reg) {
        let size = self.slot(dst).size as usize;
        // SAFETY: two registers of one type.
        unsafe { copy_bytes(self.at(fr, dst), self.at(fr, src), size) }
    }
}

/// The body of record type `t` and whether it is boxed.
#[inline(always)]
fn record_of(l: &Layouts, t: TypeId) -> (&Body, bool) {
    match &l.get(t).kind {
        Kind::Record { body, boxed } => (body, *boxed),
        _ => unreachable!("a record"),
    }
}

/// Where the body of the record of type `t` at `p` is: `p`, or its block.
#[inline(always)]
unsafe fn body_at(boxed: bool, p: *mut u8) -> *mut u8 {
    if boxed {
        // SAFETY: a boxed record's word: the address of its block.
        unsafe { (p as *const *mut u8).read().add(8) }
    } else {
        p
    }
}

/// The list block in the word at `p`.
#[inline(always)]
unsafe fn block_of(p: *const u8) -> *mut u8 {
    // SAFETY: a list's, table's or boxed value's word.
    unsafe { (p as *const *mut u8).read() }
}

#[inline(always)]
unsafe fn list_len(b: *const u8) -> usize {
    // SAFETY: a list's block: the count, then the length.
    unsafe { (b.add(8) as *const u64).read() as usize }
}

/// What `Ret` or `Yield` gives: the register.
type Out = Result<Reg, Halt>;

impl<'p> Runtime<'p, '_> {
    /// Gives the next run values typed ([`GivenTyped`]).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn give_typed(&mut self, g: GivenTyped) {
        self.tvm.given = Some(g);
    }

    /// Asks the next run, when it runs typed, for the items of the list in
    /// field `field` of the record it gives, typed ([`TakenTyped`],
    /// [`Runtime::taken_typed`]): the field is then the empty list in the
    /// `Value` it gives. Where the run is not typed, nothing is taken and
    /// the `Value` holds them all.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_typed(&mut self, field: &'static str) {
        self.tvm.take = Some(field);
    }

    /// What the last run gave typed ([`Runtime::take_typed`]).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn taken_typed(&mut self) -> Option<TakenTyped> {
        self.tvm.taken.take()
    }

    /// The record type `name` declared in module `m`, as the typed engines
    /// lay it out: its id in [`Runtime::program_types`] and the layouts
    /// ([`Runtime::typed_layouts`]; waits for them).
    pub(crate) fn typed_record(&self, m: usize, name: &str) -> Option<(TypeId, &'p Arc<Layouts>)> {
        let decl = self
            .decls(m)
            .iter()
            .position(|d| matches!(d, Decl::Record(r) if r.name == name))?;
        self.typed_record_at(m, decl)
    }

    /// [`Runtime::typed_record`] of the record that is declaration `decl`
    /// of module `m`.
    pub(crate) fn typed_record_at(
        &self,
        m: usize,
        decl: usize,
    ) -> Option<(TypeId, &'p Arc<Layouts>)> {
        // A program linked into prom knows its records without its table
        // (spec/typed.md §6.51).
        if self.p.shapes.linked().is_some()
            && let Some(t) = &self.typed_program().linked
        {
            return Some((t.record(m, decl)?, self.typed_layouts()));
        }
        let t = self
            .program_types()
            .find(&crate::types::Type::Record { module: m, decl })?;
        Some((t, self.typed_layouts()))
    }

    /// The fingerprint of the layout of record type `t` of
    /// [`Runtime::typed_layouts`] (`crate::typed::image::fingerprint`):
    /// for a program linked into prom, made when it was.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn record_fingerprint(&self, t: TypeId) -> u64 {
        if self.p.shapes.linked().is_some()
            && let Some(l) = &self.typed_program().linked
            && let Some(fp) = l.fingerprint(t)
        {
            return fp;
        }
        crate::typed::image::fingerprint(self.typed_layouts(), t)
    }

    /// The layouts of [`Runtime::program_types`]: those kept with the
    /// program between processes, read before its flows, which are the
    /// typed program's ([`Runtime::typed_program`]) but when the flows kept
    /// with them are not sound (then the program is made again, of the
    /// checker's types, with layouts of its own); else the typed program's,
    /// made first (which record types are closed is known once its flows
    /// are lowered, spec/typed.md §6.35).
    pub(crate) fn typed_layouts(&self) -> &'p Arc<Layouts> {
        if self.p.shapes.linked().is_some() {
            return &self.typed_program().layouts;
        }
        match self.kept_program() {
            Some(k) => &k.layouts,
            None => &self.typed_program().layouts,
        }
    }

    /// The type table values are made typed with before the typed program
    /// is ready ([`Runtime::adopt_ahead`]) and that the program names: the
    /// one kept with the program between processes when there is one
    /// ([`Shapes::keep_program_in`]), else the checker's
    /// ([`Runtime::checked_types`]). The two are never mixed: the TIR of a
    /// program names the table it was kept with, or the checker's when it
    /// is made in this process ([`Program::types`]).
    pub(crate) fn program_types(&self) -> &'p crate::types::Types {
        if self.p.shapes.linked().is_some()
            && let Some(t) = &self.typed_program().linked
        {
            return t.get();
        }
        match self.kept_program() {
            Some(k) => &k.types,
            None => self.checked_types(),
        }
    }

    /// The typed program kept where the project keeps it
    /// ([`Shapes::keep_program_in`]): its type table, read and checked
    /// once (`tir::keep`), and its flows, read when the program is made;
    /// `None` when the project keeps none, there is no entry for its key,
    /// or the entry is not whole or not one.
    fn kept_program(&self) -> Option<&'p KeptProgram> {
        self.p
            .shapes
            .kept
            .get_or_init(|| self.read_kept_program())
            .as_ref()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn read_kept_program(&self) -> Option<KeptProgram> {
        let (root, key) = self.p.shapes.program_cache.get()?;
        let started = std::time::Instant::now();
        // Read ahead for this very entry, or read here.
        let ahead = self
            .p
            .shapes
            .kept_ahead
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .filter(|a| a.root == *root && a.key == *key)
            .map(KeptAhead::read);
        let read = match ahead {
            Some(read) => read,
            None => read_kept(key),
        };
        let kept = read
            .filter(|r| super::tir::keep::types_declared(self.p, &r.types))
            .map(|r| KeptProgram {
                types: r.types,
                layouts: r.layouts,
                sum: r.sum,
                flows: Mutex::new(Some(r.flows)),
                carried: false,
            });
        if std::env::var_os("PROM_TYPED_STATS").is_some() {
            eprintln!(
                "typed: the types kept with the program in {}: {} in {} us",
                root.display(),
                if kept.is_some() { "read" } else { "not found" },
                started.elapsed().as_micros()
            );
        }
        kept
    }

    #[cfg(target_arch = "wasm32")]
    fn read_kept_program(&self) -> Option<KeptProgram> {
        None
    }

    /// The flows kept with the program's types ([`Runtime::kept_program`]),
    /// read and checked, once: the TIR of each and which flows' types may
    /// not hold. `None` when there are none, or they are not the project's
    /// or not sound: then the program is made in this process.
    #[cfg(not(target_arch = "wasm32"))]
    fn kept_flows(&self, k: &KeptProgram) -> Option<KeptTirs> {
        let flows = k.flows.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        let started = std::time::Instant::now();
        use super::tir::keep;
        let flows = match flows {
            KeptFlows::Bytes(payload, at) => {
                keep::decode_flows(self, &k.types, &k.layouts, &payload[at..])
            }
            // Read and verified since the process started: what needs the
            // project is checked now.
            KeptFlows::Ahead(h) => h
                .join()
                .ok()
                .flatten()
                .and_then(|f| keep::flows_of_project(self, &k.types, &k.layouts, f)),
            KeptFlows::Checked(f) => Some(f),
        };
        if std::env::var_os("PROM_TYPED_STATS").is_some() {
            eprintln!(
                "typed: the flows kept with the program: {} in {} us",
                if flows.is_some() {
                    "read and verified"
                } else {
                    "not sound"
                },
                started.elapsed().as_micros()
            );
        }
        flows.map(|f| (f.tirs, f.unsound, f.modes, f.sigs))
    }

    #[cfg(target_arch = "wasm32")]
    fn kept_flows(&self, _: &KeptProgram) -> Option<KeptTirs> {
        None
    }

    /// Runs the project on the lowered program `typed` and `dynamic`
    /// carry (the parts of a lowered program, `tir::lowered`, whose
    /// declarations the project's modules have): what an executable made
    /// by `prom build` runs (spec/typed.md §6.79). Its type table, the TIR
    /// of every flow and their signatures are read and verified now, and
    /// checked against the project's declarations, as a program kept
    /// between processes is (`tir::keep`); the flows lowered with every
    /// value `dyn` are read when one first runs so
    /// ([`Runtime::tir_dynamic_from`]). The project is never lowered: its
    /// modules need no tree. Why not, when the bytes are not such a
    /// program for this project. Set before the first run.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn carry_program(
        &self,
        typed: &'static [u8],
        dynamic: &'static [u8],
    ) -> Result<(), &'static str> {
        use super::tir::keep;
        let (types, closed, at) =
            keep::decode_types_alone(typed).ok_or("its type table cannot be read")?;
        if !keep::types_declared(self.p, &types) {
            return Err("its types are not those the project declares");
        }
        let layouts = Arc::new(Layouts::with_closed(&types, &closed));
        let flows = keep::decode_flows(self, &types, &layouts, &typed[at..])
            .ok_or("its flows are not sound, or not the project's")?;
        let carried = Carried {
            typed,
            dynamic,
            read: std::sync::OnceLock::new(),
        };
        if self.p.shapes.carried.set(carried).is_err() {
            return Err("the project carries a lowered program already");
        }
        // Lowering's types, for the flows lowered with every value `dyn`,
        // are the table the program names.
        self.p.shapes.carry_types(carried_types);
        let kept = KeptProgram {
            types: Arc::new(types),
            layouts,
            sum: crate::cache::bytes::sum(typed),
            flows: Mutex::new(Some(KeptFlows::Checked(flows))),
            carried: true,
        };
        self.p
            .shapes
            .kept
            .set(Some(kept))
            .map_err(|_| "the project's typed program was read already")
    }

    /// The flows lowered with every value `dyn` that the project's lowered
    /// program carries ([`Runtime::carry_program`]), by module and
    /// declaration, read the first time; `None` when it carries none, why
    /// not when they cannot be read (checked by the checksum, so only bytes
    /// made to pass it).
    /// Whether the project is prom's own programs (the selfhost project,
    /// linked into prom or with every tree): its types are carried, and no
    /// flow lowered with every value `dyn` with them, as an executable has
    /// (spec/typed.md §6.96).
    fn own_program(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        return self.p.shapes.carries_types() && self.p.shapes.carried.get().is_none();
        #[cfg(target_arch = "wasm32")]
        self.p.shapes.carries_types()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn carried_dynamic(&self) -> Option<Result<&'p CarriedDyn, &'static str>> {
        let c = self.p.shapes.carried.get()?;
        let read = c.read.get_or_init(|| {
            let types = self.checked_types();
            let read = super::tir::lowered::read_dynamic(types.len(), c.dynamic)
                .ok_or("its flows lowered with every value `dyn` are damaged")?;
            read.into_iter()
                .map(|(mut t, shaped)| {
                    super::tir::keep::shapes_of_project(self, types, &mut t, &shaped)
                        .ok_or("its flows lowered with every value `dyn` are not the project's")?;
                    Ok(((t.module, t.decl), t))
                })
                .collect()
        });
        Some(read.as_ref().map_err(|e| *e))
    }

    /// The lowered program of the project (`tir::lowered`, spec/tir-codec.md),
    /// for `prom build`: its declarations, its typed program as it runs
    /// here ([`Runtime::typed_program`]), and every flow of it lowered with
    /// every value `dyn` with its layouts, before ownership. `None` when
    /// the program is linked into prom, a constant cannot be written, or
    /// `rel` gives no file for a module.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn lowered_program(&self, rel: &dyn Fn(usize) -> String) -> Option<Vec<u8>> {
        use super::tir::{keep, lowered};
        let prog = self.typed_program();
        let (sigs, unsound) = prog.signed.as_deref()?;
        let flows: Vec<(&Tir, bool)> = prog
            .flows
            .iter()
            .zip(unsound)
            .map(|(f, &u)| (&*f.tir, u))
            .collect();
        let typed = keep::encode(prog.types(self), prog.layouts.closed(), &flows, sigs)?;
        let roots: Vec<(usize, usize)> = prog
            .flows
            .iter()
            .map(|f| (f.tir.module, f.tir.decl))
            .collect();
        let dynamic = lowered::encode_dynamic(&self.tir_dynamic_each(&prog.layouts, &roots).ok()?)?;
        let modules: Vec<(String, Vec<u8>)> = (0..self.p.modules.len())
            .map(|m| {
                (
                    rel(m),
                    crate::decls::codec::encode(self.p.modules[m].decls()),
                )
            })
            .collect();
        Some(lowered::encode(&modules, &typed, &dynamic))
    }

    /// Writes the typed program where the project keeps it between
    /// processes ([`Shapes::keep_program_in`]), when it was made in this
    /// process rather than read from there; once. `Runtime::prepare` calls
    /// it once the program is made, so the runs need not wait for it.
    pub(crate) fn keep_program(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some((_, key)) = self.p.shapes.program_cache.get() else {
                return;
            };
            let Some(prog) = self.p.shapes.typed.get() else {
                return;
            };
            let Some(k) = self
                .p
                .shapes
                .to_keep
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            else {
                return;
            };
            let flows: Vec<(&Tir, bool)> = prog
                .flows
                .iter()
                .zip(&k.unsound)
                .map(|(f, &u)| (&*f.tir, u))
                .collect();
            if let Some(payload) =
                super::tir::keep::encode(prog.types(self), prog.layouts.closed(), &flows, &k.sigs)
            {
                let path = crate::cache::entry_path("typed", key, KEPT_TEXT);
                crate::cache::write_entry(&path, key, KEPT_TEXT, &payload);
            }
        }
    }

    /// For the typed engines, while the typed program is being made
    /// (`Runtime::prepare` on another thread): makes `values`, each a
    /// value of the record type `name` declared in module `m`, typed
    /// meanwhile, before the run that is given them (only the layouts are
    /// waited for); then keeps them among the crossings of the project's
    /// runs ([`Program`]), so that the next run finds each part made when
    /// it is given the same `Value` (`FromDyn` of a value that crossed
    /// before). `crate::selfhost` gives what it read from
    /// `.prom-cache/selfhost/` this way. The values are trusted to have
    /// the type ([`Runtime::trusted`]): a part that does not is left out,
    /// and the run makes it as it would. Nothing is done on the other
    /// engines, once the typed program is made (the run makes the values
    /// typed as soon), or when blocks are counted (the run starts with no
    /// crossings then).
    pub fn adopt_ahead(&self, m: usize, name: &str, values: &[Value]) {
        // Without a program kept between processes, the layouts are known
        // only once the program is made (spec/typed.md §6.35): the run
        // makes the values typed then.
        if !self.engine.takes_typed()
            || self.p.shapes.typed.get().is_some()
            || values.is_empty()
            || (self.p.shapes.linked().is_none() && self.kept_program().is_none())
        {
            return;
        }
        let Some((t, layouts)) = self.typed_record(m, name) else {
            return;
        };
        let layouts: &Layouts = layouts;
        let one = |v: &Value| {
            let mut made = Made::default();
            layouts.adopt_parts(t, v, &mut made);
            made
        };
        let threads = if cfg!(target_arch = "wasm32") {
            1
        } else {
            std::thread::available_parallelism()
                .map_or(1, usize::from)
                .min(values.len())
                // When the flows are lowered meanwhile, they take most of
                // the cores: two threads are done before them (spec/typed.md
                // §6.8). A program read from the cache is ready sooner than
                // the values: then every core (§6.10).
                .min(
                    if self.p.shapes.linked().is_some() || self.kept_program().is_some() {
                        8
                    } else {
                        2
                    },
                )
        };
        let mut made = Made::default();
        if threads <= 1 {
            for v in values {
                made.append(&mut one(v));
            }
        } else {
            // Each thread takes the next value when it is done with one (so
            // the largest are best given first).
            let next = std::sync::atomic::AtomicUsize::new(0);
            let take = || {
                let mut got = Made::default();
                loop {
                    let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(v) = values.get(k) else { break };
                    got.append(&mut one(v));
                }
                got
            };
            std::thread::scope(|scope| {
                let workers: Vec<_> = (0..threads)
                    .map(|_| {
                        std::thread::Builder::new()
                            .name("prom-adopt".into())
                            // Making a value typed recurses as deep as it
                            // is nested, as in a run.
                            .stack_size(STACK_BYTES)
                            .spawn_scoped(scope, take)
                    })
                    .collect();
                for w in workers.into_iter().flatten() {
                    match w.join() {
                        Ok(mut got) => made.append(&mut got),
                        Err(e) => std::panic::resume_unwind(e),
                    }
                }
                // What no thread took (none could be started) is made here.
                made.append(&mut take());
            });
        }
        let prog = self.typed_program();
        if !std::ptr::eq(&*prog.layouts, layouts) {
            // The program was made again (the flows kept with the types
            // these values were made of are not sound): let them go.
            let mut cx = crate::typed::Crossings::default();
            // SAFETY: made with `layouts`, which outlive this.
            unsafe { cx.keep_made(layouts, made) };
            cx.clear(layouts);
            return;
        }
        let mut cx = prog.crossings.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: made with the program's layouts.
        unsafe { cx.keep_made(&prog.layouts, made) };
    }

    /// The operations of every flow of `prog` read with it and the bytes of
    /// its frames to zero ([`Flow::code`], [`Flow::zero`]), made on threads, the
    /// longest flows first: `Runtime::prepare` makes them meanwhile for the
    /// virtual machine, whose runs would otherwise make each the first time
    /// it runs (a run that comes to one being made waits for it).
    pub(super) fn ops_ahead(prog: &Program) {
        // Of a program linked into prom in parts, the first part's: a
        // later one is read, and its operations made, when it first runs
        // (spec/typed.md §6.70).
        let mut order: Vec<usize> = (0..prog.flows.head.len()).collect();
        order.sort_by_key(|&k| std::cmp::Reverse(prog.flows[k].tir.size()));
        let next = std::sync::atomic::AtomicUsize::new(0);
        let work = || {
            while let Some(&k) = order.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
            {
                let f = &prog.flows[k];
                if f.runs_typed() {
                    f.code(prog);
                    f.zero();
                }
            }
        };
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8);
        std::thread::scope(|scope| {
            for _ in 1..threads {
                let _ = std::thread::Builder::new()
                    .name("prom-ops".into())
                    .spawn_scoped(scope, work);
            }
            work();
        });
    }

    /// The flows of the project ready for the typed engine, made the first
    /// time a flow of it runs there.
    pub(super) fn typed_program(&self) -> &'p Program {
        self.p
            .shapes
            .typed
            .get_or_init(|| Box::new(self.make_program()))
    }

    /// Makes the [`Program`] of the project: lowering every flow, making its
    /// ownership explicit and verifying it.
    fn make_program(&self) -> Program {
        #[cfg(not(target_arch = "wasm32"))]
        let started = std::time::Instant::now();
        let lap = |what: &str| {
            #[cfg(not(target_arch = "wasm32"))]
            if std::env::var_os("PROM_TYPED_STATS").is_some() {
                eprintln!("typed: {what} at {} us", started.elapsed().as_micros());
            }
            let _ = what;
        };
        // The selfhost programs' program, linked into prom (spec/typed.md
        // §6.50) or into the browser playground (§6.63): read, not made.
        if let Some(l) = self.p.shapes.linked()
            && let Some(mut read) = linked_read(l)
            && let Some(mut prog) = read.program(self)
        {
            #[cfg(prom_native)]
            if let Some(native) = read.native.take() {
                *l.native_read.lock().unwrap_or_else(|e| e.into_inner()) = Some(native);
            }
            #[cfg(not(target_arch = "wasm32"))]
            let made_us = started.elapsed().as_micros();
            #[cfg(target_arch = "wasm32")]
            let made_us = 0;
            prog.made_us = made_us;
            if std::env::var_os("PROM_TYPED_STATS").is_some() {
                eprintln!(
                    "typed: {} flows linked into prom ({} read now), read in {} us",
                    prog.flows.len(),
                    prog.flows.head.len(),
                    prog.made_us
                );
            }
            return prog;
        }
        let kept = self.kept_program();
        let flows = kept.and_then(|k| self.kept_flows(k));
        lap("kept");
        let (types, layouts, tirs, unsound, modes, from_kept, sigs) = match (kept, flows) {
            (Some(k), Some((tirs, unsound, modes, sigs))) => (
                &*k.types,
                k.layouts.clone(),
                tirs,
                unsound,
                Some(modes),
                true,
                sigs,
            ),
            // A lowered program carried is checked when it is given
            // (`Runtime::carry_program`): its flows are always there.
            #[cfg(not(target_arch = "wasm32"))]
            (Some(k), None) if k.carried => {
                panic!("the lowered program carried was checked when it was given")
            }
            _ => {
                let types = self.checked_types();
                lap("types");
                // The layouts are the program's: which record types are
                // closed is known once its flows are lowered (§6.35).
                let (layouts, tirs, sigs, unsound) = self.tir_closed_all();
                let layouts = Arc::new(layouts);
                if self.p.shapes.program_cache.get().is_some() {
                    *self
                        .p
                        .shapes
                        .to_keep
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(ToKeep {
                        sigs: sigs.clone(),
                        unsound: unsound.clone(),
                    });
                }
                lap("tir");
                (types, layouts, tirs, unsound, None, false, sigs)
            }
        };
        // Debugging aids (spec/ir.md §7): the typed IR and the checker's
        // types of the flows named, as the dynamic engines printed them when
        // they lower a flow.
        #[cfg(not(target_arch = "wasm32"))]
        for (var, tir) in [("PROM_TYPES_DUMP", false), ("PROM_TIR_DUMP", true)] {
            let Ok(names) = std::env::var(var) else {
                continue;
            };
            for t in &tirs {
                if names.split(',').any(|n| n == t.name) {
                    match tir {
                        true => eprint!("{}", t.dump(types, &layouts, self.p)),
                        false => eprint!("{}", self.types_dump(t.module, t.decl)),
                    }
                }
            }
        }
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut prog = self.program_of(types, layouts, tirs, &unsound, modes);
        prog.kept = from_kept;
        prog.kept_sum = kept.filter(|_| from_kept).map(|k| k.sum);
        #[cfg(not(target_arch = "wasm32"))]
        {
            prog.carried = kept.is_some_and(|k| from_kept && k.carried);
        }
        prog.signed = Some(Box::new((sigs, unsound)));
        lap("code");
        #[cfg(not(target_arch = "wasm32"))]
        {
            prog.made_us = started.elapsed().as_micros();
        }
        if std::env::var_os("PROM_TYPED_STATS").is_some() {
            let typed = prog.flows.iter().filter(|f| f.runs_typed()).count();
            eprintln!(
                "typed: {} of {} flows typed; made in {} us",
                typed,
                prog.flows.len(),
                prog.made_us,
            );
            let records: Vec<TypeId> = (0..types.len() as u32)
                .map(TypeId)
                .filter(|&t| matches!(prog.layouts.get(t).kind, Kind::Record { .. }))
                .collect();
            let closed: Vec<TypeId> = records
                .iter()
                .copied()
                .filter(|&t| prog.layouts.is_closed(t))
                .collect();
            eprintln!(
                "typed: {} of {} record types closed",
                closed.len(),
                records.len()
            );
            if std::env::var("PROM_TYPED_STATS").is_ok_and(|v| v == "2") {
                for &t in &records {
                    let how = if prog.layouts.is_closed(t) {
                        "closed"
                    } else {
                        "open"
                    };
                    eprintln!("typed:   {how} {}", types.show(t, self.p));
                }
            }
            for f in &prog.flows {
                if let Mode::Dynamic(why) = f.mode {
                    eprintln!("typed:   {} runs with every value `dyn`: {why}", f.tir.name);
                }
                if std::env::var("PROM_TYPED_STATS").is_ok_and(|v| v == "2") {
                    for b in &f.tir.blocks {
                        for i in &b.code {
                            let (d, s, what) = match *i {
                                Inst::FromDyn { dst, src, why } => {
                                    (dst, src, format!("from_dyn {why:?}"))
                                }
                                Inst::ToDyn { dst, src } => (dst, src, "to_dyn".to_string()),
                                Inst::Convert {
                                    dst,
                                    src,
                                    how: Conv::Widen,
                                    ..
                                } => (dst, src, "widen".to_string()),
                                _ => continue,
                            };
                            eprintln!(
                                "typed:   {}: {what} {} -> {}",
                                f.tir.name,
                                types.show(f.tir.regs[s as usize].ty, self.p),
                                types.show(f.tir.regs[d as usize].ty, self.p)
                            );
                        }
                    }
                }
            }
        }
        prog
    }

    /// The flows of `tirs` made ready to run: their slots, the flow each
    /// call runs, and whether each runs typed (`modes`, when known).
    fn program_of(
        &self,
        types: &crate::types::Types,
        layouts: Arc<Layouts>,
        tirs: Vec<Tir>,
        unsound: &[bool],
        modes: Option<Vec<Mode>>,
    ) -> Program {
        let p = self.p;
        let by_decl: DeclMap = tirs
            .iter()
            .enumerate()
            .map(|(k, t)| ((t.module, t.decl), k as u32))
            .collect();
        let mut schemas: Vec<Option<Schema>> = vec![None; types.len()];
        let modes = modes.unwrap_or_else(|| self::modes(p, &tirs, unsound));
        let flows: Vec<Flow> = tirs
            .into_iter()
            .zip(modes)
            .map(|(tir, mode)| {
                let slots = tir
                    .regs
                    .iter()
                    .map(|r| Slot {
                        at: r.at,
                        size: layouts.get(r.ty).size as u32,
                        ty: r.ty,
                    })
                    .collect();
                let callees = tir
                    .calls
                    .iter()
                    .map(|c| by_decl[&(c.module, c.decl)])
                    .collect::<Vec<_>>()
                    .into();
                for b in &tir.blocks {
                    for i in &b.code {
                        if let Inst::FromDyn {
                            dst,
                            why: Why::Input(_),
                            ..
                        } = *i
                        {
                            let ty = tir.regs[dst as usize].ty;
                            if schemas[ty.0 as usize].is_none() {
                                schemas[ty.0 as usize] =
                                    crate::typed::schema_of(self, p, types, ty);
                            }
                        }
                    }
                }
                Flow {
                    words: (tir.frame as usize).div_ceil(8).max(1),
                    tir: linked::LazyTir::ready(tir),
                    slots: linked::LazySlots::ready(slots),
                    apart: linked::LazyApart::none(),
                    callees,
                    code: std::sync::OnceLock::new(),
                    zero: std::sync::OnceLock::new(),
                    mode,
                }
            })
            .collect();
        Program {
            layouts,
            flows: Flows::made(flows),
            by_decl: ByDecl::Made(by_decl),
            schemas,
            made_us: 0,
            kept: false,
            kept_sum: None,
            linked: None,
            crossings: Default::default(),
            dynamic: false,
            dyn_parts: std::sync::OnceLock::new(),
            carried: false,
            signed: None,
        }
    }

    /// The program the flow that is declaration `decl` of module `m` runs
    /// on when it does not run typed, made the first time one runs so:
    /// flows lowered with every value `dyn` (`Runtime::tir_dynamic_from`),
    /// so that their types hold whatever the checker said, each checking
    /// the values it is given as it starts (spec/typed.md §6.74). For a
    /// flow the typed program runs this way ([`Mode::Dynamic`]), one
    /// program for every such flow and every flow they run; for another (a
    /// record given from outside with a field its closed type does not
    /// declare, or every flow with [`every_flow_dyn`]), one for it and the
    /// flows it runs. Only those are lowered, as the dynamic virtual
    /// machine lowered each flow as it first ran. It shares the typed
    /// program's layouts when that is made here (the values that cross are
    /// `dyn`, or lists of them, laid out alike in both).
    ///
    /// An error when the flows the project carries lowered so cannot be
    /// read ([`Runtime::tir_dynamic_from`]): only bytes made to pass the
    /// executable's checksum.
    fn dynamic_program(&self, m: usize, decl: usize) -> Result<&'p Program, Halt> {
        let typed = self.p.shapes.typed.get().filter(|_| !runs_every_flow_dyn());
        let shared = typed.is_some_and(|t| {
            t.by_decl
                .get(m, decl)
                .is_some_and(|k| matches!(t.flows[k as usize].mode, Mode::Dynamic(_)))
        });
        // The one program of the flows the typed program runs so, or one of
        // this flow's own.
        let key = match shared {
            true => (usize::MAX, usize::MAX),
            false => (m, decl),
        };
        let mut made = self
            .p
            .shapes
            .dynamic
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let std::collections::hash_map::Entry::Vacant(slot) = made.entry(key) {
            #[cfg(not(target_arch = "wasm32"))]
            let started = std::time::Instant::now();
            let types = self.checked_types();
            let layouts = match self.p.shapes.typed.get() {
                Some(t) if t.linked.is_none() && (!t.kept || t.carried) => t.layouts.clone(),
                _ => Arc::new(Layouts::new(types)),
            };
            let roots: Vec<(usize, usize)> = match (typed, shared) {
                (Some(t), true) => t
                    .flows
                    .iter()
                    .filter(|f| matches!(f.mode, Mode::Dynamic(_)))
                    .map(|f| (f.tir.module, f.tir.decl))
                    .collect(),
                _ => vec![(m, decl)],
            };
            #[cfg(not(target_arch = "wasm32"))]
            let (tirs, _) = self
                .tir_dynamic_from(&layouts, &roots)
                .map_err(|why| carried_damaged(&why))?;
            #[cfg(target_arch = "wasm32")]
            let (tirs, _) = self
                .tir_dynamic_from(&layouts, &roots)
                .map_err(Halt::Error)?;
            // A debugging aid, as for the typed program: the TIR of the
            // flows named.
            #[cfg(not(target_arch = "wasm32"))]
            if let Ok(names) = std::env::var("PROM_TIR_DUMP") {
                for t in tirs
                    .iter()
                    .filter(|t| names.split(',').any(|n| n == t.name))
                {
                    eprint!("(every value `dyn`) {}", t.dump(types, &layouts, self.p));
                }
            }
            let modes = tirs
                .iter()
                .map(|t| match runs_together(t) {
                    true => Mode::Together,
                    false => Mode::Typed,
                })
                .collect();
            let n = tirs.len();
            let mut prog = self.program_of(types, layouts, tirs, &[], Some(modes));
            prog.dynamic = true;
            #[cfg(not(target_arch = "wasm32"))]
            if std::env::var_os("PROM_TYPED_STATS").is_some() {
                eprintln!(
                    "typed: {n} flow(s) lowered with every value `dyn` for {} in {} us",
                    prog.flows[prog.by_decl.get(m, decl).expect("a flow of the program") as usize]
                        .tir
                        .name,
                    started.elapsed().as_micros()
                );
            }
            #[cfg(target_arch = "wasm32")]
            let _ = n;
            slot.insert(Box::new(prog));
        }
        let prog: *const Program = &**made.get(&key).expect("made above");
        // SAFETY: the program is boxed, and the box is never taken out of
        // the map nor replaced while the project is lent (only
        // `Shapes::clear_types`, which takes it whole, clears it).
        Ok(unsafe { &*prog })
    }

    /// The inputs of the flow that is declaration `decl` of module `m` in
    /// the typed program, in order, taken from `given` by their names;
    /// `None` when the program has no such flow.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn typed_inputs_at(
        &self,
        m: usize,
        decl: usize,
        given: &mut HashMap<String, Value>,
    ) -> Option<Vec<Option<Value>>> {
        let prog = self.typed_program();
        let fl = &prog.flows[prog.by_decl.get(m, decl)? as usize];
        Some(
            fl.bridge_inputs()
                .iter()
                .map(|(name, ..)| given.remove(name))
                .collect(),
        )
    }

    /// Runtime entry point of the typed engine: runs the flow that is
    /// declaration `decl` of module `m` with `inputs` (one for each input
    /// it declares, in order), checked as today (`vm_start`), on this
    /// engine or, for a flow that does not run typed, on the dynamic one.
    pub(super) fn typed_run_at(
        &mut self,
        m: usize,
        decl: usize,
        mut inputs: Vec<Option<Value>>,
    ) -> Result<Value, Halt> {
        // The tasks a program's run starts end before it does (spec/
        // system.md §12.3).
        let _tasks = (self.depth == 0).then(crate::value::task::Scope::enter);
        let (given, take) = match self.depth {
            0 => (self.tvm.given.take(), self.tvm.take.take()),
            _ => (None, None),
        };
        let prog = self.typed_program();
        let fl = &prog.flows[prog.by_decl.get(m, decl).expect("a flow of the program") as usize];
        // What was given typed is written into the input made typed when
        // the flow runs typed with the layouts it was loaded with; else it
        // is given as `Value`s, so the run sees it either way. A flow run
        // with every value `dyn` (`PROM_EVERY_FLOW_DYN=1`) is given them as
        // `Value`s too: dropped, the run would read those files again and
        // give back more reads than the caller asked for, which it would
        // pair with the wrong files (PROM-166, spec/typed.md §6.80).
        // Not prom's own programs, which always run typed (spec/typed.md
        // §6.93, §6.96): `selfhost/lower.prom` lowers the flows that run
        // with every value `dyn`, and it lowers no flow of its own so.
        let runs_dyn = !fl.runs_typed() || (runs_every_flow_dyn() && !self.own_program());
        let given = match given {
            Some(g) => match fl.bridge_inputs().iter().position(|(n, ..)| n == g.input) {
                Some(k) if !runs_dyn && Arc::ptr_eq(&g.layouts, &prog.layouts) => Some((k, g)),
                Some(k) => {
                    g.into_values(k, &mut inputs);
                    None
                }
                None => None,
            },
            None => None,
        };
        if runs_dyn {
            return self.dyn_run(m, decl, inputs);
        }
        self.tvm.layouts = Some(std::ptr::NonNull::from(&*prog.layouts));
        let outer = self.depth == 0;
        let count = outer && counting() && !track::counting();
        if outer {
            // The crossings of the runs of the project before (a value a
            // run gives is often given to the next one), unless blocks are
            // counted: then each run starts and ends with none.
            let mut kept = prog.crossings.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::swap(&mut self.tvm.cx, &mut kept);
            if count {
                self.tvm.cx.clear(&prog.layouts);
            } else {
                // What the callers have let go of since goes now, while
                // this thread's caches can take its blocks again.
                self.tvm.cx.prune(&prog.layouts);
            }
        }
        if count {
            track::start();
        }
        let out = match self.t_enter(prog, fl, inputs, given, take) {
            Entered::Ran(out) => out,
            // A value given holds a field a closed record type does not
            // declare (spec/typed.md §6.35): no typed value is that value,
            // so the flow runs with every value `dyn` (§6.74), which gives
            // what the typed engines would.
            Entered::Closed(mut inputs, given) => {
                if let Some((k, g)) = given {
                    g.into_values(k, &mut inputs);
                }
                if std::env::var_os("PROM_TYPED_STATS").is_some() {
                    eprintln!(
                        "typed: {} given a field a closed record type does not declare: runs with every value `dyn`",
                        fl.tir.name
                    );
                }
                self.dyn_run(m, decl, inputs)
            }
        };
        if count {
            self.tvm.cx.clear(&prog.layouts);
            let live = track::live();
            track::stop();
            assert_eq!(
                live, 0,
                "the typed engine left {live} block(s) of a run of `{}`",
                fl.tir.name
            );
        }
        if outer {
            let mut kept = prog.crossings.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::swap(&mut self.tvm.cx, &mut kept);
            // What another runtime kept meanwhile goes.
            self.tvm.cx.clear(&prog.layouts);
        }
        out
    }

    /// Runs the flow that is declaration `decl` of module `m` on the
    /// program of flows whose values are all `dyn`
    /// ([`Runtime::dynamic_program`]). A project whose program is linked
    /// into prom may have only the declarations of its flows, not their
    /// bodies (the selfhost programs', spec/typed.md §6.50): the flow then
    /// runs on the project with every tree, the same declaration of the
    /// same module.
    fn dyn_run(
        &mut self,
        m: usize,
        decl: usize,
        inputs: Vec<Option<Value>>,
    ) -> Result<Value, Halt> {
        let Some(l) = self.p.shapes.linked() else {
            return self.dyn_run_here(m, decl, inputs);
        };
        let whole = (l.whole)();
        let mut rt = Runtime::new(whole, self.ai);
        rt.depth = self.depth;
        rt.in_order = self.in_order;
        rt.record = self.record;
        let out = rt.dyn_run_here(m, decl, inputs);
        self.trace.append(&mut rt.trace);
        out
    }

    /// [`Runtime::dyn_run`] on this project, which has every tree.
    fn dyn_run_here(
        &mut self,
        m: usize,
        decl: usize,
        inputs: Vec<Option<Value>>,
    ) -> Result<Value, Halt> {
        let prog = self.dynamic_program(m, decl)?;
        let fl = &prog.flows[prog.by_decl.get(m, decl).expect("a flow of the program") as usize];
        let was = self
            .tvm
            .layouts
            .replace(std::ptr::NonNull::from(&*prog.layouts));
        let outer = self.depth == 0;
        if outer {
            let mut kept = prog.crossings.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::swap(&mut self.tvm.cx, &mut kept);
            self.tvm.cx.prune(&prog.layouts);
        }
        let out = match self.t_enter(prog, fl, inputs, None, None) {
            Entered::Ran(out) => out,
            Entered::Closed(..) => unreachable!("no record type is closed to a `dyn` value"),
        };
        if outer {
            let mut kept = prog.crossings.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::swap(&mut self.tvm.cx, &mut kept);
            self.tvm.cx.clear(&prog.layouts);
        }
        self.tvm.layouts = was;
        out
    }

    /// The input shapes of flow `fl` of [`Runtime::dynamic_program`]
    /// `prog` ([`DynParts::shapes`]).
    pub(super) fn input_shapes<'f>(&self, prog: &'f Program, fl: &Flow) -> &'f [InputShape] {
        prog.dyn_parts(fl).shapes.get_or_init(|| {
            let Decl::Flow(flow) = &self.decls(fl.tir.module)[fl.tir.decl] else {
                unreachable!("the TIR of a flow")
            };
            flow.inputs
                .iter()
                .map(|i| {
                    let s = self.input_schema_in(fl.tir.module, i, true);
                    let key = s.shape_key();
                    (i.name.clone(), s, key)
                })
                .collect()
        })
    }

    /// Runs flow `fl` on `Value`s given by a dynamic caller: the checks of
    /// `vm_start`, in its order and with its messages, then the flow; what
    /// it gives, as a `Value`.
    fn t_enter(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        inputs: Vec<Option<Value>>,
        given: Option<(usize, GivenTyped)>,
        take: Option<&'static str>,
    ) -> Entered {
        if self.depth >= self.max_depth() {
            return Entered::Ran(Err(too_deep(self.max_depth())));
        }
        let l = &prog.layouts;
        let bridge = fl.bridge_inputs();
        for ((name, ..), v) in bridge.iter().zip(&inputs) {
            if v.is_none() {
                return Entered::Ran(Err(Halt::Error(format!(
                    "flow `{}` needs input `{name}`",
                    fl.bridge_flow()
                ))));
            }
        }
        let mark = self.tvm.mark();
        let fr = self.tvm.push(fl.words, fl.zero());
        // The values given are found among the crossings, not kept there,
        // unless the caller gives the same ones run after run
        // ([`Runtime::keep_given`]).
        self.tvm.cx.set_found_only(!self.keep_given);
        for (k, (name, ty, schema)) in bridge.iter().enumerate() {
            let Some(Some(v)) = inputs.get(k) else {
                unreachable!("checked above")
            };
            // The program linked into prom has no shapes of inputs: the
            // selfhost programs are given what they made (`trusted`). Any
            // other run makes the shape now, from the declarations.
            let linked_schema;
            let schema = match schema {
                None if !self.trusted && prog.linked.is_some() => {
                    linked_schema = crate::typed::schema_of(self, self.p, prog.types(self), *ty);
                    &linked_schema
                }
                s => s,
            };
            let made = match schema {
                Some(schema) if !self.trusted => schema.conform(v).and_then(|v| {
                    // SAFETY: the input's register, zeroed.
                    let dst = fl.at(fr, fl.inputs()[k]);
                    unsafe {
                        std::ptr::write_bytes(dst, 0, l.get(*ty).size);
                        l.adopt_in(*ty, &v, dst, Some(&mut self.tvm.cx))
                            .map_err(|e| {
                                assert!(
                                    crate::typed::is_closed_error(&e),
                                    "a value that has the type ({e}): {v:?}"
                                );
                                e
                            })
                    }
                }),
                _ => {
                    // SAFETY: as above.
                    let dst = fl.at(fr, fl.inputs()[k]);
                    unsafe {
                        std::ptr::write_bytes(dst, 0, l.get(*ty).size);
                        l.adopt_in(*ty, v, dst, Some(&mut self.tvm.cx))
                    }
                }
            };
            let made = made.and_then(|()| match &given {
                Some((gk, g)) if *gk == k => {
                    let items: Vec<_> = g
                        .items
                        .iter()
                        .map(|(i, v)| (*i, v.ty(), v.as_ptr()))
                        .collect();
                    let dst = fl.at(fr, fl.inputs()[k]);
                    // SAFETY: the input just made, and values loaded with
                    // the program's layouts.
                    match unsafe { l.give_fields(*ty, dst, g.field, &items) } {
                        true => Ok(()),
                        false => {
                            // SAFETY: made above.
                            unsafe { l.drop_value(*ty, dst) };
                            Err(format!("the values given typed do not fit `{}`", g.field))
                        }
                    }
                }
                _ => Ok(()),
            });
            if let Err(e) = made {
                self.tvm.cx.set_found_only(false);
                let closed = crate::typed::is_closed_error(&e);
                if closed {
                    // SAFETY: made in part, the rest zero.
                    unsafe { l.drop_value(fl.ty(fl.inputs()[k]), fl.at(fr, fl.inputs()[k])) };
                }
                for &r in &fl.inputs()[..k] {
                    // SAFETY: made above.
                    unsafe { l.drop_value(fl.ty(r), fl.at(fr, r)) };
                }
                self.tvm.pop(mark);
                if closed {
                    return Entered::Closed(inputs, given);
                }
                return Entered::Ran(Err(Halt::Error(format!("input `{name}`: {e}"))));
            }
        }
        self.tvm.cx.set_found_only(false);
        // What the run was given is the caller's; the run has its own.
        drop(inputs);
        // On the flow's machine code (`native`), what it gives at
        // `room`; else on this engine, in the register `Ret` names.
        let mut small = [0u64; 16];
        let mut big = vec![];
        let size = l.get(fl.gives()).size;
        let room: *mut u8 = if size <= 128 {
            small.as_mut_ptr() as *mut u8
        } else {
            big = vec![0u64; size.div_ceil(8)];
            big.as_mut_ptr() as *mut u8
        };
        let out = match self.tn_run(prog, fl, fr, room) {
            Some(r) => r.map(|()| room),
            None => {
                self.depth += 1;
                let out = self.t_exec(prog, fl, fr, 0);
                self.depth -= 1;
                out.map(|src| fl.at(fr, src))
            }
        };
        let out = out.map(|p| {
            let ty = fl.gives();
            // SAFETY: `Ret` gave the flow's value away: it is the caller's.
            unsafe {
                if let Some(field) = take
                    && let Some((item, items)) = l.take_list_field(ty, p, field)
                {
                    self.tvm.taken = Some(TakenTyped {
                        layouts: prog.layouts.clone(),
                        ty: item,
                        items,
                    });
                }
                l.take_dyn_in(ty, p, Some(&mut self.tvm.cx))
            }
        });
        drop(big);
        // The inputs the flow borrows are still the caller's.
        for (k, &r) in fl.inputs().iter().enumerate() {
            if fl.input_own(k) == Own::Borrowed {
                // SAFETY: made above, and borrowed: the flow left them.
                unsafe { l.drop_value(fl.ty(r), fl.at(fr, r)) };
            }
        }
        self.tvm.pop(mark);
        Entered::Ran(out)
    }

    /// Runs the operations of flow `fl` on frame `fr` from the start of
    /// block `entry` until the flow (or a branch of `together`) ends: the
    /// register `Ret` or `Yield` gives.
    ///
    /// A `Call` of a flow that runs typed does not call this again: the
    /// callee's frame is made, the caller's place kept just before it
    /// ([`Saved`]), and the loop goes on in the callee; its `Ret` comes
    /// back. A failure unwinds each flow it went through.
    fn t_exec(&mut self, prog: &'p Program, fl: &'p Flow, fr: *mut u8, entry: BlockId) -> Out {
        let (mut fl, mut fr) = (fl, fr);
        let mut code = fl.code(prog);
        // The operations, held here: the frame's words are written through
        // raw pointers, which could otherwise be `code`'s.
        let mut ops: *const Op = code.ops.as_ptr();
        let l = &prog.layouts;
        // The level of the loop's first flow: each call the loop makes
        // runs deeper, until its `Ret`.
        let base = self.depth;
        // The next operation (a place in `ops`).
        // SAFETY: the first block's place is an operation of the flow.
        let mut pc: *const Op = unsafe { ops.add(code.start(entry, self.depth, self.max_depth())) };
        // `native`: a callee may be compiled by now (`t_call` runs its code).
        let native = self.engine == Engine::Native && !prog.dynamic;
        #[inline(always)]
        unsafe fn rd(fr: *mut u8, at: u32) -> u64 {
            // SAFETY: a word of the frame.
            unsafe { (fr.add(at as usize) as *const u64).read() }
        }
        #[inline(always)]
        unsafe fn wr(fr: *mut u8, at: u32, w: u64) {
            // SAFETY: a word of the frame.
            unsafe { (fr.add(at as usize) as *mut u64).write(w) }
        }
        #[inline(always)]
        unsafe fn rdw(fr: *mut u8, at: u32) -> W {
            // SAFETY: a word of the frame.
            unsafe { (fr.add(at as usize) as *const W).read() }
        }
        #[inline(always)]
        unsafe fn wrw(fr: *mut u8, at: u32, w: W) {
            // SAFETY: a word of the frame.
            unsafe { (fr.add(at as usize) as *mut W).write(w) }
        }
        #[inline(always)]
        unsafe fn rdp(fr: *mut u8, at: u32) -> *mut u8 {
            // SAFETY: a pointer word of the frame.
            unsafe { (fr.add(at as usize) as *const *mut u8).read() }
        }
        #[inline(always)]
        unsafe fn int(fr: *mut u8, at: u32) -> i64 {
            // SAFETY: an integer of the frame.
            unsafe { (fr.add(at as usize) as *const i64).read() }
        }
        #[inline(always)]
        unsafe fn byte(fr: *mut u8, at: u32) -> u8 {
            // SAFETY: a byte of the frame.
            unsafe { *fr.add(at as usize) }
        }
        const DATA: u32 = crate::value::TEXT_DATA_AT as u32;
        loop {
            // SAFETY: every jump goes to an operation of the flow, and every
            // block ends with one that jumps, returns or fails.
            debug_assert!(unsafe { pc.offset_from(ops) } < code.ops.len() as isize);
            let op = pc;
            pc = unsafe { pc.add(1) };
            // SAFETY (each arm): the TIR is verified, so each operand holds a
            // value of its type where it is read, and the counts balance
            // (spec/typed.md §2.5, §4.6); the offsets are those of its
            // registers in the frame. Each arm reads the operands it uses
            // where it uses them (a match on the place, not on a copy of
            // the whole operation).
            let failed = unsafe {
                match *op {
                    Op::Copy8 { dst, src } => {
                        wrw(fr, dst, rdw(fr, src));
                        continue;
                    }
                    Op::Copy16 { dst, src } => {
                        let (a, b) = (rdw(fr, src), rdw(fr, src + 8));
                        wrw(fr, dst, a);
                        wrw(fr, dst + 8, b);
                        continue;
                    }
                    Op::Copy24 { dst, src } => {
                        let (a, b, c) = (rdw(fr, src), rdw(fr, src + 8), rdw(fr, src + 16));
                        wrw(fr, dst, a);
                        wrw(fr, dst + 8, b);
                        wrw(fr, dst + 16, c);
                        continue;
                    }
                    Op::CopyN { dst, src, size } => {
                        copy_bytes(fr.add(dst as usize), fr.add(src as usize), size as usize);
                        continue;
                    }
                    Op::Boxed8 { dst, src, off } => {
                        let b = rdp(fr, src);
                        wrw(fr, dst, (b.add(off as usize) as *const W).read());
                        continue;
                    }
                    Op::Boxed24 { dst, src, off } => {
                        let b = rdp(fr, src).add(off as usize) as *const W;
                        let (x, y, z) = (b.read(), b.add(1).read(), b.add(2).read());
                        wrw(fr, dst, x);
                        wrw(fr, dst + 8, y);
                        wrw(fr, dst + 16, z);
                        continue;
                    }
                    Op::BoxedN {
                        dst,
                        src,
                        off,
                        size,
                    } => {
                        let b = rdp(fr, src).add(off as usize);
                        copy_bytes(fr.add(dst as usize), b, size as usize);
                        continue;
                    }
                    Op::Word { dst, w } => {
                        wr(fr, dst, w);
                        continue;
                    }
                    Op::EmptyList { dst } => {
                        wr_ptr(fr.add(dst as usize), Layouts::empty_list_block());
                        continue;
                    }
                    Op::Words { dst, k, n } => {
                        let from = code.pool.as_ptr().add(k as usize) as *const u8;
                        copy_bytes(fr.add(dst as usize), from, n as usize * 8);
                        continue;
                    }
                    Op::IAdd { dst, a, b } => match int(fr, a).checked_add(int(fr, b)) {
                        Some(v) => {
                            wr(fr, dst, v as u64);
                            continue;
                        }
                        None => too_large(),
                    },
                    // In turn, as the two `IAdd`s (the second may read
                    // what the first wrote).
                    Op::IAdd2 { dst, a, b } => match int(fr, a).checked_add(int(fr, b)) {
                        Some(v) => {
                            wr(fr, dst, v as u64);
                            match int(fr, a + 8).checked_add(int(fr, b + 8)) {
                                Some(v) => {
                                    wr(fr, dst + 8, v as u64);
                                    continue;
                                }
                                None => too_large(),
                            }
                        }
                        None => too_large(),
                    },
                    Op::ISub { dst, a, b } => match int(fr, a).checked_sub(int(fr, b)) {
                        Some(v) => {
                            wr(fr, dst, v as u64);
                            continue;
                        }
                        None => too_large(),
                    },
                    Op::IMul { dst, a, b } => match int(fr, a).checked_mul(int(fr, b)) {
                        Some(v) => {
                            wr(fr, dst, v as u64);
                            continue;
                        }
                        None => too_large(),
                    },
                    Op::ICmp { op, dst, a, b } => {
                        // As today: by value, as numbers.
                        let c = cmp_num(op, int(fr, a), int(fr, b));
                        wr(fr, dst, u64::from(c));
                        continue;
                    }
                    Op::ICmpX { op, dst, a, b } => {
                        let c = cmp_i64(op, int(fr, a), int(fr, b));
                        wr(fr, dst, u64::from(c));
                        continue;
                    }
                    Op::BrICmp {
                        op,
                        exact,
                        a,
                        b,
                        t,
                        f,
                    } => {
                        let c = match exact {
                            true => cmp_i64(op, int(fr, a), int(fr, b)),
                            false => cmp_num(op, int(fr, a), int(fr, b)),
                        };
                        pc = ops.add(way(c, t, f));
                        continue;
                    }
                    Op::CopyBrICmp {
                        op,
                        exact,
                        dst,
                        a,
                        b,
                        t,
                        f,
                    } => {
                        let x = int(fr, a);
                        wr(fr, dst, x as u64);
                        let c = match exact {
                            true => cmp_i64(op, x, int(fr, b)),
                            false => cmp_num(op, x, int(fr, b)),
                        };
                        pc = ops.add(way(c, t, f));
                        continue;
                    }
                    Op::ForStep {
                        i,
                        n,
                        k,
                        body,
                        exit,
                    } => {
                        let (x, n) = (int(fr, i), int(fr, n));
                        if x == n {
                            pc = ops.add(exit as usize);
                            continue;
                        }
                        match x.checked_add(i64::from(k)) {
                            Some(x) => {
                                wr(fr, i, x as u64);
                                pc = ops.add(way(x <= n, body, exit));
                                continue;
                            }
                            None => too_large(),
                        }
                    }
                    Op::IAddK { dst, a, k } => match int(fr, a).checked_add(i64::from(k)) {
                        Some(v) => {
                            wr(fr, dst, v as u64);
                            continue;
                        }
                        None => too_large(),
                    },
                    Op::ISubK { dst, a, k } => match int(fr, a).checked_sub(i64::from(k)) {
                        Some(v) => {
                            wr(fr, dst, v as u64);
                            continue;
                        }
                        None => too_large(),
                    },
                    Op::IMulK { dst, a, k } => match int(fr, a).checked_mul(k) {
                        Some(v) => {
                            wr(fr, dst, v as u64);
                            continue;
                        }
                        None => too_large(),
                    },
                    Op::IDiv { dst, a, b } => {
                        let (x, y) = (int(fr, a), int(fr, b));
                        if y != 0 && !(y == -1 && x == i64::MIN) {
                            let q = x / y;
                            let q = if x % y != 0 && ((x < 0) != (y < 0)) {
                                q - 1
                            } else {
                                q
                            };
                            wr(fr, dst, q as u64);
                            continue;
                        }
                        div_rem_failure("div", y)
                    }
                    Op::IRem { dst, a, b } => {
                        let (x, y) = (int(fr, a), int(fr, b));
                        if y != 0 && !(y == -1 && x == i64::MIN) {
                            let r = x % y;
                            let r = if r != 0 && ((r < 0) != (y < 0)) {
                                r + y
                            } else {
                                r
                            };
                            wr(fr, dst, r as u64);
                            continue;
                        }
                        div_rem_failure("rem", y)
                    }
                    Op::IDivK { dst, a, k } => {
                        // Above zero (`ops::decode` makes no other): never
                        // fails, and rounding down is Euclid's.
                        std::hint::assert_unchecked(k > 0);
                        // `div_euclid` written out (a call of its own where
                        // the code is made small).
                        let x = int(fr, a);
                        let q = x / k;
                        wr(fr, dst, (if x % k < 0 { q - 1 } else { q }) as u64);
                        continue;
                    }
                    Op::IRemK { dst, a, k } => {
                        std::hint::assert_unchecked(k > 0);
                        // `rem_euclid` written out, as `div_euclid` above.
                        let r = int(fr, a) % k;
                        wr(fr, dst, (if r < 0 { r + k } else { r }) as u64);
                        continue;
                    }
                    Op::IArithRemK { mul, dst, a, b, k } => {
                        let (x, y) = (int(fr, a), int(fr, b));
                        match if mul {
                            x.checked_mul(y)
                        } else {
                            x.checked_add(y)
                        } {
                            Some(v) => {
                                std::hint::assert_unchecked(k > 0);
                                let r = v % k;
                                wr(fr, dst, (if r < 0 { r + k } else { r }) as u64);
                                continue;
                            }
                            None => too_large(),
                        }
                    }
                    Op::IAddKCopy {
                        dup,
                        dst,
                        a,
                        k,
                        d2,
                        s2,
                    } => match int(fr, a).checked_add(i64::from(k)) {
                        Some(v) => {
                            wr(fr, dst, v as u64);
                            if dup {
                                let b = rdp(fr, s2);
                                wr_ptr(fr.add(d2 as usize), b);
                                if !b.is_null() {
                                    Layouts::retain_block(b);
                                }
                            } else {
                                wrw(fr, d2, rdw(fr, s2));
                            }
                            continue;
                        }
                        None => too_large(),
                    },
                    Op::Word2 { d1, d2, w1, w2 } => {
                        wr(fr, d1, u64::from(w1));
                        wr(fr, d2, u64::from(w2));
                        continue;
                    }
                    Op::JmpTick { to, counter } => {
                        // The `Tick` at `to`, made here.
                        let n = int(fr, counter) + 1;
                        wr(fr, counter, n as u64);
                        if n as u64 <= fl.tir.max_repeat {
                            pc = ops.add(to as usize + 1);
                            continue;
                        }
                        let Op::Tick { msg, .. } = *ops.add(to as usize) else {
                            unreachable!("a tick")
                        };
                        Halt::Error(fl.tir.texts[msg as usize].to_string())
                    }
                    Op::IShrK { dst, a, s } => {
                        wr(fr, dst, (int(fr, a) >> s) as u64);
                        continue;
                    }
                    Op::IAndK { dst, a, m } => {
                        wr(fr, dst, (int(fr, a) & m) as u64);
                        continue;
                    }
                    Op::IBits { dst, a, b, op } => {
                        let y = int(fr, b);
                        match op.bits(int(fr, a), y) {
                            Some(v) => {
                                wr(fr, dst, v as u64);
                                continue;
                            }
                            None => Halt::Error(says::shifted_by(op.bits_name(), y)),
                        }
                    }
                    Op::BrICmpK { op, a, k, t, f } => {
                        let c = cmp_i64(op, int(fr, a), i64::from(k));
                        pc = ops.add(way(c, t, f));
                        continue;
                    }
                    Op::BrICmpKTick {
                        op,
                        a,
                        k,
                        t,
                        f,
                        counter,
                    } => {
                        if !cmp_i64(op, int(fr, a), i64::from(k)) {
                            pc = ops.add(f as usize);
                            continue;
                        }
                        // The `Tick` at `t`, made here.
                        let n = int(fr, counter) + 1;
                        wr(fr, counter, n as u64);
                        if n as u64 <= fl.tir.max_repeat {
                            pc = ops.add(t as usize + 1);
                            continue;
                        }
                        let Op::Tick { msg, .. } = *ops.add(t as usize) else {
                            unreachable!("a tick")
                        };
                        Halt::Error(fl.tir.texts[msg as usize].to_string())
                    }
                    Op::BrIRangeK { a, lo, hi, t, f } => {
                        let (lo, hi) = (i64::from(lo), i64::from(hi));
                        let inside = (int(fr, a).wrapping_sub(lo) as u64) <= (hi - lo) as u64;
                        pc = ops.add(way(inside, t, f));
                        continue;
                    }
                    Op::BrItemAt { i, n, t, f } => {
                        let k = int(fr, i);
                        if k >= int(fr, n) {
                            pc = ops.add(f as usize);
                            continue;
                        }
                        // The `ItemAt` at `t`, made here, then its `IAddK`.
                        let Op::ItemAt {
                            dst, list, size, ..
                        } = *ops.add(t as usize)
                        else {
                            unreachable!("an item read")
                        };
                        let b = rdp(fr, list);
                        let size = size as usize;
                        copy_bytes(fr.add(dst as usize), b.add(24 + k as usize * size), size);
                        wr(fr, i, (k + 1) as u64);
                        pc = ops.add(t as usize + 2);
                        continue;
                    }
                    Op::BrTick {
                        cond,
                        t,
                        f,
                        counter,
                    } => {
                        if byte(fr, cond) == 0 {
                            pc = ops.add(f as usize);
                            continue;
                        }
                        // The `Tick` at `t`, made here.
                        let n = int(fr, counter) + 1;
                        wr(fr, counter, n as u64);
                        if n as u64 <= fl.tir.max_repeat {
                            pc = ops.add(t as usize + 1);
                            continue;
                        }
                        let Op::Tick { msg, .. } = *ops.add(t as usize) else {
                            unreachable!("a tick")
                        };
                        Halt::Error(fl.tir.texts[msg as usize].to_string())
                    }
                    Op::BrIndexTextEqK {
                        list,
                        at,
                        k,
                        ne,
                        t,
                        f,
                    } => {
                        let b = rdp(fr, list);
                        let n = list_len(b);
                        let i = int(fr, at);
                        if i >= 1 && i as u64 <= n as u64 {
                            let y = code.pool.as_ptr().add(k as usize) as *const u8;
                            let item = b.add(24 + (i - 1) as usize * 24);
                            let c = text_eq(item, y) != ne;
                            pc = ops.add(way(c, t, f));
                            continue;
                        }
                        index_failure(i, n)
                    }
                    Op::BrAndK { a, m, k, eq, t, f } => {
                        let c = (int(fr, a) & i64::from(m) == i64::from(k)) == eq;
                        pc = ops.add(way(c, t, f));
                        continue;
                    }
                    Op::IMulAddK { dst, a, m, c } => {
                        match int(fr, a)
                            .checked_mul(i64::from(m))
                            .and_then(|x| x.checked_add(i64::from(c)))
                        {
                            Some(v) => {
                                wr(fr, dst, v as u64);
                                continue;
                            }
                            None => too_large(),
                        }
                    }
                    Op::TextEqK { dst, a, k, ne } => {
                        let y = code.pool.as_ptr().add(k as usize) as *const u8;
                        let same = text_eq(fr.add(a as usize), y);
                        wr(fr, dst, u64::from(same != ne));
                        continue;
                    }
                    Op::BrTextEq {
                        a,
                        b,
                        ne,
                        konst,
                        t,
                        f,
                    } => {
                        let y = match konst {
                            true => code.pool.as_ptr().add(b as usize) as *const u8,
                            false => fr.add(b as usize) as *const u8,
                        };
                        let c = text_eq(fr.add(a as usize), y) != ne;
                        pc = ops.add(way(c, t, f));
                        continue;
                    }
                    Op::BrWord { src, w, t, f } => {
                        pc = ops.add(way(rd(fr, src) == w, t, f));
                        continue;
                    }
                    Op::BrByte { src, b, t, f } => {
                        pc = ops.add(way(byte(fr, src) == b, t, f));
                        continue;
                    }
                    Op::BrVariant { src, o, t, f } => {
                        let b = rdp(fr, src) as *const u64;
                        pc = ops.add(way(b.add(1).read() == u64::from(o), t, f));
                        continue;
                    }
                    Op::BrCharTest { x, f, t, no } => {
                        let x = &*(fr.add(x as usize) as *const Text);
                        let f = match f {
                            0 => super::text_fn::TextFn::IsLetter,
                            1 => super::text_fn::TextFn::IsNumeric,
                            _ => super::text_fn::TextFn::IsMark,
                        };
                        pc = ops.add(way(char_test(f, x), t, no));
                        continue;
                    }
                    Op::Not { dst, a } => {
                        wr(fr, dst, u64::from(byte(fr, a) == 0));
                        continue;
                    }
                    Op::TextEq { dst, a, b, ne } => {
                        let same = text_eq(fr.add(a as usize), fr.add(b as usize));
                        wr(fr, dst, u64::from(same != ne));
                        continue;
                    }
                    Op::ItemAt {
                        dst,
                        list,
                        at,
                        size,
                    } => {
                        let b = rdp(fr, list);
                        let k = int(fr, at) as usize;
                        let size = size as usize;
                        copy_bytes(fr.add(dst as usize), b.add(24 + k * size), size);
                        continue;
                    }
                    Op::ListLen { dst, src } => {
                        wr(fr, dst, list_len(rdp(fr, src)) as u64);
                        continue;
                    }
                    Op::TextLen { dst, src } => {
                        let n = (*(fr.add(src as usize) as *const Text)).char_len();
                        wr(fr, dst, n as u64);
                        continue;
                    }
                    Op::IsNull { dst, src } => {
                        wr(fr, dst, u64::from(rd(fr, src) == 0));
                        continue;
                    }
                    Op::IsByte { dst, src, b } => {
                        wr(fr, dst, u64::from(byte(fr, src) == b));
                        continue;
                    }
                    Op::IsNoText { dst, src } => {
                        wr(fr, dst, u64::from(rd(fr, src) == 1));
                        continue;
                    }
                    Op::IsWord { dst, src, w } => {
                        wr(fr, dst, u64::from(rd(fr, src) == w));
                        continue;
                    }
                    Op::IsVariant { dst, src, o } => {
                        let b = rdp(fr, src) as *const u64;
                        wr(fr, dst, u64::from(b.add(1).read() == u64::from(o)));
                        continue;
                    }
                    Op::DupBlock { src } => {
                        let b = rdp(fr, src);
                        if !b.is_null() {
                            Layouts::retain_block(b);
                        }
                        continue;
                    }
                    Op::CopyDupBlock { dst, src } => {
                        let b = rdp(fr, src);
                        wr_ptr(fr.add(dst as usize), b);
                        if !b.is_null() {
                            Layouts::retain_block(b);
                        }
                        continue;
                    }
                    Op::DropBlock { src, ty } => {
                        l.release_block(ty, rdp(fr, src));
                        continue;
                    }
                    Op::DupText { src } => {
                        if rd(fr, src + DATA) > 1 {
                            std::mem::forget((*(fr.add(src as usize) as *const Text)).clone());
                        }
                        continue;
                    }
                    Op::DropText { src } => {
                        if rd(fr, src + DATA) > 1 {
                            std::ptr::drop_in_place(fr.add(src as usize) as *mut Text);
                        }
                        continue;
                    }
                    Op::DupDyn { src } => {
                        std::mem::forget((*(fr.add(src as usize) as *const Value)).clone());
                        continue;
                    }
                    Op::DropDyn { src } => {
                        std::ptr::drop_in_place(fr.add(src as usize) as *mut Value);
                        continue;
                    }
                    Op::DropText2 { a, b } => {
                        if rd(fr, a + DATA) > 1 {
                            std::ptr::drop_in_place(fr.add(a as usize) as *mut Text);
                        }
                        if rd(fr, b + DATA) > 1 {
                            std::ptr::drop_in_place(fr.add(b as usize) as *mut Text);
                        }
                        continue;
                    }
                    Op::DropExtra { src } => {
                        // Null but for a record given fields its type does
                        // not declare: those dropped out of the loop.
                        if !rdp(fr, src).is_null() {
                            drop_extra_cold(l, fr.add(src as usize));
                        }
                        continue;
                    }
                    Op::Dup { src, ty } => {
                        l.dup_at(ty, fr.add(src as usize));
                        continue;
                    }
                    Op::Drop { src, ty } => {
                        l.drop_value(ty, fr.add(src as usize));
                        continue;
                    }
                    Op::Widen { dst, src, a, b } => {
                        // Given its value: copied widened, then dropped.
                        let s = fr.add(src as usize);
                        widen::widen_copy(l, a, b, s, fr.add(dst as usize));
                        l.drop_value(a, s);
                        continue;
                    }
                    Op::Deep { more } => {
                        if self.depth + more as usize >= self.max_depth() {
                            too_deep(self.max_depth())
                        } else {
                            continue;
                        }
                    }
                    Op::Tick { counter, msg } => {
                        let n = int(fr, counter) + 1;
                        wr(fr, counter, n as u64);
                        if n as u64 > fl.tir.max_repeat {
                            Halt::Error(fl.tir.texts[msg as usize].to_string())
                        } else {
                            continue;
                        }
                    }
                    Op::Index {
                        dst,
                        list,
                        at,
                        size,
                    } => {
                        let b = rdp(fr, list);
                        let n = list_len(b);
                        let i = int(fr, at);
                        if i >= 1 && i as u64 <= n as u64 {
                            let size = size as usize;
                            copy_bytes(
                                fr.add(dst as usize),
                                b.add(24 + (i - 1) as usize * size),
                                size,
                            );
                            continue;
                        }
                        index_failure(i, n)
                    }
                    Op::PartText { dst, t, from, to } => {
                        let x = &*(fr.add(t as usize) as *const Text);
                        let (skip, take) = part_range(int(fr, from), int(fr, to));
                        let part = x.chars_range(skip, skip.saturating_add(take));
                        std::ptr::write(fr.add(dst as usize) as *mut Text, part);
                        continue;
                    }
                    Op::CharAt { dst, t, at } => {
                        let x = &*(fr.add(t as usize) as *const Text);
                        // From 1: below 1 wraps past every length.
                        let k = (int(fr, at) as u64).wrapping_sub(1);
                        let c = match usize::try_from(k).ok().and_then(|k| x.ascii_byte(k)) {
                            Some(b) => Text::ascii_char(b),
                            None => {
                                let (skip, take) = part_range(int(fr, at), int(fr, at));
                                x.chars_range(skip, skip.saturating_add(take))
                            }
                        };
                        std::ptr::write(fr.add(dst as usize) as *mut Text, c);
                        continue;
                    }
                    Op::CharTest { dst, t, f } => {
                        let x = &*(fr.add(t as usize) as *const Text);
                        let f = match f {
                            0 => super::text_fn::TextFn::IsLetter,
                            1 => super::text_fn::TextFn::IsNumeric,
                            _ => super::text_fn::TextFn::IsMark,
                        };
                        wr(fr, dst, u64::from(char_test(f, x)));
                        continue;
                    }
                    Op::TextTest { dst, a, b, f } => {
                        // The kernel's (spec/system.md §14.4).
                        let x = fr.add(a as usize) as *const Text;
                        let y = fr.add(b as usize) as *const Text;
                        let v = (crate::runtime::kfns::kernel().text_test)(x, y, i64::from(f));
                        wr(fr, dst, u64::from(v != 0));
                        continue;
                    }
                    Op::Concat { dst, a, b } => {
                        let (x, y) = (fr.add(a as usize), fr.add(b as usize));
                        let d = fr.add(dst as usize) as *mut Text;
                        (crate::runtime::kfns::kernel().concat)(
                            d,
                            x as *const Text,
                            y as *const Text,
                        );
                        continue;
                    }
                    Op::ConcatTake { dst, a, b } => {
                        let (x, y) = (fr.add(a as usize), fr.add(b as usize));
                        let d = fr.add(dst as usize) as *mut Text;
                        (crate::runtime::kfns::kernel().concat_take)(
                            d,
                            x as *const Text,
                            y as *const Text,
                        );
                        continue;
                    }
                    Op::Call { call } => {
                        debug_assert!((call as usize) < code.plans.len());
                        let plan = code.plans.get_unchecked(call as usize);
                        // SAFETY: a flow of the program, which outlives the run.
                        let callee: &'p Flow = &*plan.flow.0;
                        // `native`: the callee may be compiled by now
                        // (`t_call` runs its code).
                        if !callee.runs_typed()
                            || self.depth + plan.more as usize >= self.max_depth()
                            || native
                        {
                            match self.t_call(prog, fl, fr, call) {
                                Ok(()) => continue,
                                Err(h) => h,
                            }
                        } else {
                            let cc = callee.code(prog);
                            let mark = self.tvm.mark();
                            let nf = self.tvm.push_linked(callee.words, &cc.zero);
                            for &(from, to, size) in plan.args.iter() {
                                copy_bytes(
                                    nf.add(to as usize),
                                    fr.add(from as usize),
                                    size as usize,
                                );
                            }
                            (nf.sub(LINK) as *mut Saved).write(Saved {
                                fl: fl as *const Flow,
                                code: code as *const ops::Code,
                                pc,
                                fr,
                                out: fr.add(plan.out as usize),
                                mark,
                                levels: 1 + plan.more,
                            });
                            self.depth += 1 + plan.more as usize;
                            fl = callee;
                            fr = nf;
                            code = cc;
                            ops = code.ops.as_ptr();
                            pc = ops.add(code.entry(self.depth, self.max_depth()));
                            continue;
                        }
                    }
                    Op::CallOwn { call } => {
                        debug_assert!((call as usize) < code.plans.len());
                        let plan = code.plans.get_unchecked(call as usize);
                        if self.depth + plan.more as usize >= self.max_depth() || native {
                            match self.t_call(prog, fl, fr, call) {
                                Ok(()) => continue,
                                Err(h) => h,
                            }
                        } else {
                            // The flow runs itself (typed, as it is
                            // running here): its operations stay.
                            debug_assert!(fl.runs_typed());
                            let mark = self.tvm.mark();
                            let nf = self.tvm.push_linked(fl.words, &code.zero);
                            for &(from, to, size) in plan.args.iter() {
                                copy_bytes(
                                    nf.add(to as usize),
                                    fr.add(from as usize),
                                    size as usize,
                                );
                            }
                            (nf.sub(LINK) as *mut Saved).write(Saved {
                                fl: fl as *const Flow,
                                code: code as *const ops::Code,
                                pc,
                                fr,
                                out: fr.add(plan.out as usize),
                                mark,
                                levels: 1 + plan.more,
                            });
                            self.depth += 1 + plan.more as usize;
                            fr = nf;
                            pc = ops.add(code.entry(self.depth, self.max_depth()));
                            continue;
                        }
                    }
                    Op::Select { sel, t, f } => {
                        let s = code.selects.get_unchecked(sel as usize);
                        let c = s.test.holds(fr);
                        let (x, y) = (s.arms[0].eval(fr), s.arms[1].eval(fr));
                        // Kept without a branch: the way is often as
                        // likely one as the other.
                        let (v, ok) = std::hint::select_unpredictable(c, x, y);
                        if ok {
                            wr(fr, s.dst, v as u64);
                            // On after the first way's operation: the
                            // other way's are the same (and where the next
                            // operation is does not wait for the test).
                            pc = ops.add(t as usize + 1);
                            continue;
                        }
                        // After the way's operation, whose unwind is the
                        // failure's.
                        pc = ops.add(if c { t } else { f } as usize + 1);
                        too_large()
                    }
                    Op::Record2 { a, b } => {
                        for plan in [a, b] {
                            let p = code.records.get_unchecked(plan as usize);
                            match p.how {
                                ops::RecordHow::InPlace if !cfg!(target_arch = "wasm32") => {
                                    t_record_in(p, fr, fr.add(p.dst as usize))
                                }
                                _ => t_record_plan(l, p, fr),
                            }
                        }
                        continue;
                    }
                    Op::DropBlockBr {
                        src,
                        ty,
                        cond,
                        t,
                        f,
                    } => {
                        l.release_block(ty, rdp(fr, src));
                        pc = ops.add(way(byte(fr, cond) != 0, t, f));
                        continue;
                    }
                    Op::Record { plan } => {
                        let p = code.records.get_unchecked(plan as usize);
                        // A record kept in place made here, but in
                        // WebAssembly, where a larger loop runs the other
                        // operations slower (spec/typed.md §6.37).
                        match p.how {
                            ops::RecordHow::InPlace if !cfg!(target_arch = "wasm32") => {
                                t_record_in(p, fr, fr.add(p.dst as usize))
                            }
                            _ => t_record_plan(l, p, fr),
                        }
                        continue;
                    }
                    Op::Slow { i } => match self.t_inst(prog, fl, fr, &code.insts[i as usize]) {
                        Ok(()) => continue,
                        Err(h) => h,
                    },
                    // The operations of flows that run with every value
                    // `dyn` (spec/typed.md §6.74): out of this loop, whose
                    // size every typed flow pays for (measured).
                    Op::Dyn { .. }
                    | Op::ToDynInt { .. }
                    | Op::ToDynBool { .. }
                    | Op::FromDynInt { .. }
                    | Op::FromDynBool { .. } => match self.t_dyn_op(prog, fl, fr, code, *op) {
                        Ok(()) => continue,
                        Err(h) => h,
                    },
                    Op::Jmp { to } => {
                        pc = ops.add(to as usize);
                        continue;
                    }
                    Op::Br { cond, t, f } => {
                        pc = ops.add(way(byte(fr, cond) != 0, t, f));
                        continue;
                    }
                    Op::SwitchText { src, sw, base } => {
                        let s = code.texts.get_unchecked(sw as usize);
                        // A text kept in the value (at most `INLINE`
                        // bytes, so no longer case is it): found by its
                        // words here, without a call.
                        let b = if rd(fr, src + DATA) == 0 {
                            s.find([rd(fr, src), rd(fr, src + 8)]).unwrap_or(s.default)
                        } else {
                            t_switch_text(&fl.tir, s, &*(fr.add(src as usize) as *const Text))
                        };
                        pc = ops.add(*code.starts.get_unchecked((base + b) as usize) as usize);
                        continue;
                    }
                    Op::Narrow {
                        kind,
                        b,
                        dst,
                        src,
                        size,
                        i,
                        off,
                    } => {
                        let missing = match kind {
                            0 => rd(fr, src + off) == 0,
                            1 => rd(fr, src + off) == 1,
                            _ => byte(fr, src + off) == b,
                        };
                        if !missing {
                            copy_bytes(fr.add(dst as usize), fr.add(src as usize), size as usize);
                            continue;
                        }
                        match self.t_inst(prog, fl, fr, code.insts.get_unchecked(i as usize)) {
                            Ok(()) => continue,
                            Err(h) => h,
                        }
                    }
                    Op::OptField8 {
                        dst,
                        src,
                        off,
                        o,
                        i,
                    } => {
                        let b = rdp(fr, src);
                        if (b.add(8) as *const u64).read() == u64::from(o) {
                            wrw(fr, dst, (b.add(off as usize) as *const W).read());
                            continue;
                        }
                        match self.t_inst(prog, fl, fr, code.insts.get_unchecked(i as usize)) {
                            Ok(()) => continue,
                            Err(h) => h,
                        }
                    }
                    Op::OptFieldIn8 {
                        dst,
                        src,
                        off,
                        w,
                        i,
                    } => {
                        if rd(fr, src) == u64::from(w) {
                            wrw(fr, dst, (fr.add((src + off) as usize) as *const W).read());
                            continue;
                        }
                        match self.t_inst(prog, fl, fr, code.insts.get_unchecked(i as usize)) {
                            Ok(()) => continue,
                            Err(h) => h,
                        }
                    }
                    Op::TableGet {
                        dst,
                        table,
                        key,
                        tty,
                        dty,
                    } => {
                        table_get(
                            l,
                            tty,
                            dty,
                            rdp(fr, table),
                            TKey::Text(&*(fr.add(key as usize) as *const Text)),
                            fr.add(dst as usize),
                        );
                        continue;
                    }
                    Op::TableHas {
                        dst,
                        table,
                        key,
                        item,
                    } => {
                        let k = &*(fr.add(key as usize) as *const Text);
                        let v = l.table_item(item, rdp(fr, table), TKey::Text(k)).is_some();
                        wr(fr, dst, u64::from(v));
                        continue;
                    }
                    Op::SwitchOption { src, tab, variant } => {
                        let o = match variant {
                            true => (rdp(fr, src) as *const u64).add(1).read(),
                            // An option's word is odd (a text's is not).
                            false => match rd(fr, src) {
                                w if w & 1 == 1 => w >> 1,
                                _ => u64::MAX,
                            },
                        };
                        let tab = code.jumps.get_unchecked(tab as usize);
                        // The last place: the default.
                        let k = (o as usize).min(tab.len() - 1);
                        // The first few by branches the processor guesses
                        // (the place read from where the branch went, not
                        // from where the option says).
                        let t = tab.as_ptr();
                        pc = ops.add(match k {
                            0 => *t,
                            1 => *t.add(1),
                            2 => *t.add(2),
                            3 => *t.add(3),
                            _ => *t.add(k),
                        } as usize);
                        continue;
                    }
                    Op::With { plan } => {
                        t_with_plan(l, code.withs.get_unchecked(plan as usize), fr);
                        continue;
                    }
                    Op::Push {
                        list,
                        val,
                        size,
                        ty,
                        ..
                    } => {
                        let size = size as usize;
                        if let Some(room) = list_room(rdp(fr, list), size) {
                            copy_bytes(room, fr.add(val as usize), size);
                            continue;
                        }
                        push_item(
                            l,
                            ty,
                            fr.add(list as usize) as *mut *mut u8,
                            fr.add(val as usize),
                        );
                        continue;
                    }
                    Op::PushK { list, k, size, ty } => {
                        let from = code.pool.as_ptr().add(k as usize) as *const u8;
                        let size = size as usize;
                        if let Some(room) = list_room(rdp(fr, list), size) {
                            copy_bytes(room, from, size);
                            continue;
                        }
                        push_item(l, ty, fr.add(list as usize) as *mut *mut u8, from);
                        continue;
                    }
                    Op::PushKs { at, n } => {
                        for c in code.pushes.get_unchecked(at as usize..(at + n) as usize) {
                            let from = code.pool.as_ptr().add(c.k as usize) as *const u8;
                            let size = c.size as usize;
                            match list_room(rdp(fr, c.list), size) {
                                Some(room) => copy_bytes(room, from, size),
                                None => push_item(
                                    l,
                                    c.ty,
                                    fr.add(c.list as usize) as *mut *mut u8,
                                    from,
                                ),
                            }
                        }
                        continue;
                    }
                    Op::WithPush { plan, list, ty } => {
                        let p = code.withs.get_unchecked(plan as usize);
                        let size = p.size as usize;
                        if let Some(room) = list_room(rdp(fr, list), size) {
                            copy_bytes(room, fr.add(p.src as usize), size);
                            with_fields(l, p, fr, room);
                            continue;
                        }
                        t_with_plan(l, p, fr);
                        push_item(
                            l,
                            ty,
                            fr.add(list as usize) as *mut *mut u8,
                            fr.add(p.dst as usize),
                        );
                        continue;
                    }
                    Op::RecordPush { plan, list, ty } => {
                        let p = code.records.get_unchecked(plan as usize);
                        if let Some(room) = list_room(rdp(fr, list), p.size as usize) {
                            t_record_in(p, fr, room);
                            continue;
                        }
                        t_record_plan(l, p, fr);
                        push_item(
                            l,
                            ty,
                            fr.add(list as usize) as *mut *mut u8,
                            fr.add(p.dst as usize),
                        );
                        continue;
                    }
                    Op::Switch { src, table, base } => {
                        let b = self.t_switch(prog, fl, fr, src, table);
                        pc = ops.add(*code.starts.get_unchecked((base + b) as usize) as usize);
                        continue;
                    }
                    Op::Ret { src, at, size, .. } => {
                        if self.depth == base {
                            return Ok(src);
                        }
                        // Back to the flow that ran this one: what it gives
                        // copied first, so that nothing read from `back` is
                        // held across the copy (which may call `memmove`).
                        let back = fr.sub(LINK) as *const Saved;
                        copy_bytes((*back).out, fr.add(at as usize), size as usize);
                        let back = back.read();
                        self.depth -= back.levels as usize;
                        // SAFETY: a flow of the program, which outlives the run.
                        let caller: &'p Flow = &*back.fl;
                        self.tvm.pop(back.mark);
                        fl = caller;
                        fr = back.fr;
                        // SAFETY: the caller's operations, which the program
                        // keeps.
                        code = &*back.code;
                        ops = code.ops.as_ptr();
                        pc = back.pc;
                        continue;
                    }
                    Op::End { b } => {
                        let h = self.t_end(prog, fl, fr, b);
                        // Nothing to unwind here: the flow ended.
                        pc = ops;
                        h
                    }
                }
            };
            if pc != ops {
                // SAFETY: an operation of the flow, after its first.
                let u = code.unwind[unsafe { pc.offset_from(ops) } as usize - 1];
                for p in fl.tir.unwinds[u as usize].iter() {
                    self.t_drop_part(prog, fl, fr, *p);
                }
            }
            // The flows this loop was running others in fail too, each
            // dropping what it held at its `Call`.
            while self.depth > base {
                // SAFETY: written by the `Call` that made the frame.
                let back = unsafe { (fr.sub(LINK) as *const Saved).read() };
                fr = back.fr;
                self.depth -= back.levels as usize;
                self.tvm.pop(back.mark);
                // SAFETY: a flow of the program, which outlives the run.
                let caller: &'p Flow = unsafe { &*back.fl };
                let cc = caller.code(prog);
                // SAFETY: an operation of the caller, after its `Call`.
                let at = unsafe { back.pc.offset_from(cc.ops.as_ptr()) } as usize;
                let u = cc.unwind[at - 1];
                for p in caller.tir.unwinds[u as usize].iter() {
                    self.t_drop_part(prog, caller, back.fr, *p);
                }
            }
            return Err(failed);
        }
    }

    /// Without the native engine, the typed engine runs every flow.
    #[cfg(not(prom_native))]
    fn tn_run(
        &mut self,
        _: &'p Program,
        _: &'p Flow,
        _: *mut u8,
        _: *mut u8,
    ) -> Option<Result<(), Halt>> {
        None
    }

    /// How a flow ends that stops, fails or matches no `when` (the end of
    /// block `b`).
    #[inline(never)]
    fn t_end(&mut self, prog: &Program, fl: &Flow, fr: *mut u8, b: u32) -> Halt {
        let l = &prog.layouts;
        let tir = &fl.tir;
        match tir.blocks[b as usize].end {
            Term::Stop { src } => {
                let (ty, p) = (fl.ty(src), fl.at(fr, src));
                // SAFETY: given to `Stop`.
                let msg = unsafe {
                    let v = l.to_dyn(ty, p);
                    l.drop_value(ty, p);
                    v.to_string()
                };
                Halt::Stop(msg)
            }
            Term::Fail { msg } => Halt::Error(tir.texts[msg as usize].to_string()),
            Term::NoMatch { src } => {
                let (ty, p) = (fl.ty(src), fl.at(fr, src));
                // SAFETY: given to `NoMatch`.
                let v = unsafe {
                    let v = l.to_dyn(ty, p);
                    l.drop_value(ty, p);
                    v
                };
                Halt::Error(says::no_when(&v))
            }
            ref other => unreachable!("not an end: {other:?}"),
        }
    }

    /// Drops part `p` of a register (an unwind).
    fn t_drop_part(&mut self, prog: &Program, fl: &Flow, fr: *mut u8, p: Part) {
        let l = &prog.layouts;
        let (ty, at) = (fl.ty(p.reg), fl.at(fr, p.reg));
        // SAFETY: the flow holds the part (the verifier proved it).
        unsafe {
            match p.field {
                WHOLE => l.drop_value(ty, at),
                EXTRA => {
                    let (body, _) = record_of(l, ty);
                    l.drop_extra_at(at.add(body.extra.expect("an `extra` word")));
                }
                f => {
                    let (body, _) = record_of(l, ty);
                    let fl = &body.fields[f as usize];
                    l.drop_value(fl.ty, at.add(fl.offset));
                }
            }
        }
    }

    /// `dst = consts[k]`: a constant without pointers, or a view of one
    /// (the flow's constants keep it alive), or a new empty table.
    #[inline]
    fn t_const(&mut self, prog: &Program, fl: &Flow, fr: *mut u8, dst: Reg, k: u32) {
        let l = &prog.layouts;
        let p = fl.at(fr, dst);
        let ty = fl.ty(dst);
        // SAFETY: room for a value of `dst`'s type, holding nothing to drop.
        unsafe {
            match (&fl.tir.consts[k as usize], &l.get(ty).kind) {
                (Konst::Int(n), Kind::Integer) => (p as *mut i64).write(*n),
                (Konst::Int(n), Kind::Number) => {
                    *p = crate::typed::layout::NUMBER_WHOLE;
                    (p.add(8) as *mut i64).write(*n);
                }
                (Konst::Num(x), Kind::Number) => {
                    *p = crate::typed::layout::NUMBER_FRACTION;
                    (p.add(8) as *mut f64).write(*x);
                }
                (Konst::Bool(b), _) => *p = u8::from(*b),
                (Konst::Text(t), _) => {
                    std::ptr::copy_nonoverlapping(t as *const Text as *const u8, p, 24)
                }
                (Konst::Dyn(v), _) => {
                    std::ptr::copy_nonoverlapping(v as *const Value as *const u8, p, 32)
                }
                (Konst::Missing, Kind::Dyn) => std::ptr::write(p as *mut Value, Value::Missing),
                (Konst::Missing, Kind::Unit) | (Konst::Nothing, _) => {}
                (Konst::Missing, _) => l.missing_at(ty, p),
                (Konst::Option(o), _) => (p as *mut u64).write(((*o as u64) << 1) | 1),
                (Konst::EmptyList, _) => wr_ptr(p, Layouts::empty_list_block()),
                (Konst::EmptyTable, _) => wr_ptr(p, Layouts::table_new()),
                (k, kind) => unreachable!("constant {k:?} in a register of {kind:?}"),
            }
        }
    }

    /// Where a `Switch` on `src` goes: the block of the first case it is.
    fn t_switch(
        &mut self,
        prog: &Program,
        fl: &Flow,
        fr: *mut u8,
        src: Reg,
        table: u32,
    ) -> BlockId {
        let l = &prog.layouts;
        let s = &fl.switches()[table as usize];
        let p = fl.at(fr, src);
        // SAFETY: a value of `src`'s type.
        unsafe {
            match &l.get(fl.ty(src)).kind {
                Kind::Choice { options } => {
                    let w = (p as *const u64).read();
                    for (c, b) in s.cases.iter() {
                        let hit = match c {
                            Case::Option(o) => w == ((*o as u64) << 1) | 1,
                            Case::Text(t) => l
                                .choice_text_at(options, p)
                                .is_some_and(|x| x.as_str() == t.as_str()),
                        };
                        if hit {
                            return *b;
                        }
                    }
                }
                Kind::Variant(v) => {
                    let (base, o) = v.option_at(p);
                    for (c, b) in s.cases.iter() {
                        let hit = match c {
                            Case::Option(k) => o == Some(*k as usize),
                            Case::Text(t) => {
                                let name = match o {
                                    Some(o) => v.options[o].name.as_str(),
                                    // An answer outside the list: its text
                                    // in its block (in place), or after the
                                    // option word.
                                    None if v.in_place => Layouts::outside_text_at(base),
                                    None => (*(base.add(8) as *const Text)).as_str(),
                                };
                                name == t.as_str()
                            }
                        };
                        if hit {
                            return *b;
                        }
                    }
                }
                Kind::Text => {
                    let x = &*(p as *const Text);
                    for (c, b) in s.cases.iter() {
                        if let Case::Text(t) = c
                            && x.same(t)
                        {
                            return *b;
                        }
                    }
                }
                Kind::Dyn => {
                    let v = &*(p as *const Value);
                    let key = match v {
                        Value::Text(t) | Value::Choice(t) => Some(t),
                        Value::Record(r) => match r.kind() {
                            Some(Value::Text(t) | Value::Choice(t)) => Some(t),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some(k) = key {
                        for (c, b) in s.cases.iter() {
                            if let Case::Text(t) = c
                                && k.same(t)
                            {
                                return *b;
                            }
                        }
                    }
                }
                other => unreachable!("a switch on {other:?}"),
            }
        }
        s.default
    }

    /// The operations [`Op::Dyn`], [`Op::ToDynInt`], [`Op::ToDynBool`],
    /// [`Op::FromDynInt`] and [`Op::FromDynBool`] of `t_exec`: whole
    /// numbers and yes/no made `dyn` and read back at once, the rest
    /// through `t_dyn` and `t_inst`, with their checks and messages.
    #[inline(never)]
    fn t_dyn_op(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        code: &ops::Code,
        op: Op,
    ) -> Result<(), Halt> {
        // SAFETY: the registers the operations name are the flow's, in
        // its frame `fr`, of the types the operations were made for.
        unsafe {
            match op {
                Op::Dyn { i } => {
                    let Inst::Dyn { op, dst, args } = code.insts[i as usize] else {
                        unreachable!("a `Dyn`")
                    };
                    self.t_dyn(prog, fl, fr, op, dst, args)
                }
                Op::ToDynInt { dst, src } => {
                    let v = Value::Int((fr.add(src as usize) as *const i64).read());
                    std::ptr::write(fr.add(dst as usize) as *mut Value, v);
                    Ok(())
                }
                Op::ToDynBool { dst, src } => {
                    let v = Value::Bool(*fr.add(src as usize) != 0);
                    std::ptr::write(fr.add(dst as usize) as *mut Value, v);
                    Ok(())
                }
                Op::FromDynInt { dst, src, i } => match &*(fr.add(src as usize) as *const Value) {
                    Value::Int(n) => {
                        (fr.add(dst as usize) as *mut i64).write(*n);
                        Ok(())
                    }
                    _ => self.t_inst(prog, fl, fr, &code.insts[i as usize]),
                },
                Op::FromDynBool { dst, src, i } => match &*(fr.add(src as usize) as *const Value) {
                    Value::Bool(b) => {
                        *fr.add(dst as usize) = u8::from(*b);
                        Ok(())
                    }
                    _ => self.t_inst(prog, fl, fr, &code.insts[i as usize]),
                },
                _ => unreachable!("an operation on `dyn` values"),
            }
        }
    }

    /// The instructions [`Runtime::t_exec`] does not run in its loop.
    #[inline(never)]
    fn t_inst(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        i: &Inst,
    ) -> Result<(), Halt> {
        let l = &prog.layouts;
        let tir = &fl.tir;
        // SAFETY (all below): the TIR is verified, so every register holds
        // a value of its type where it is read, and the counts balance.
        unsafe {
            match *i {
                Inst::Convert { dst, src, how, .. } => match how {
                    Conv::IntToNum => {
                        let n = fl.int(fr, src);
                        let p = fl.at(fr, dst);
                        *p = crate::typed::layout::NUMBER_WHOLE;
                        (p.add(8) as *mut i64).write(n);
                    }
                    Conv::Some => {
                        let size = fl.slot(src).size as usize;
                        let (s, d) = (fl.at(fr, src), fl.at(fr, dst));
                        match l.get(fl.ty(dst)).kind {
                            Kind::Optional {
                                niche: Niche::Flag { flag, at },
                                ..
                            } => {
                                std::ptr::copy(s, d.add(at), size);
                                *d.add(flag) = 0;
                            }
                            _ => std::ptr::copy(s, d, size),
                        }
                    }
                    Conv::Widen => {
                        // A record of a wider type given where a declared
                        // one is expected: its fields moved into place, the
                        // others into `extra` (spec/typed.md §3.5), as
                        // `FromDyn` makes them.
                        let (sty, s) = (fl.ty(src), fl.at(fr, src));
                        let v = l.to_dyn(sty, s);
                        l.drop_value(sty, s);
                        self.t_adopt_made(prog, fl, fr, dst, &v)?;
                    }
                },
                Inst::Narrow { dst, src, why, .. } => {
                    let t = fl.ty(src);
                    let s = fl.at(fr, src);
                    if l.is_missing_at(t, s) {
                        return Err(Halt::Error(match why {
                            0 => says::THERE.into(),
                            k => fl.texts()[k as usize].to_string(),
                        }));
                    }
                    let at = match l.get(t).kind {
                        Kind::Optional {
                            niche: Niche::Flag { at, .. },
                            ..
                        } => at,
                        _ => 0,
                    };
                    copy_bytes(fl.at(fr, dst), s.add(at), fl.slot(dst).size as usize);
                }
                Inst::ToDyn { dst, src } => {
                    let v = l.to_dyn_in(fl.ty(src), fl.at(fr, src), Some(&mut self.tvm.cx));
                    std::ptr::write(fl.at(fr, dst) as *mut Value, v);
                }
                Inst::FromDyn { dst, src, why } => {
                    let v = fl.value(fr, src);
                    self.t_from_dyn(prog, fl, fr, dst, why, v)?;
                }
                Inst::Reserve {
                    list,
                    lo,
                    hi,
                    times,
                } => reserve_items(
                    l,
                    fl.ty(list),
                    fl.at(fr, list) as *mut *mut u8,
                    fl.int(fr, lo),
                    fl.int(fr, hi),
                    times,
                ),
                Inst::Int { op, dst, a, b } if op.is_bits() => {
                    let (x, y) = (fl.int(fr, a), fl.int(fr, b));
                    match op.bits(x, y) {
                        Some(v) => fl.set_int(fr, dst, v),
                        None => return Err(Halt::Error(says::shifted_by(op.bits_name(), y))),
                    }
                }
                Inst::Int { op, dst, a, b } => {
                    let (x, y) = (fl.int(fr, a), fl.int(fr, b));
                    let name = if op == IntOp::Div { "div" } else { "rem" };
                    match div_rem(name, x, y)? {
                        Value::Int(v) => fl.set_int(fr, dst, v),
                        _ => unreachable!("an integer"),
                    }
                }
                Inst::Num { op, dst, a, b } => {
                    let x = l.to_dyn(fl.ty(a), fl.at(fr, a));
                    let y = l.to_dyn(fl.ty(b), fl.at(fr, b));
                    let op = match op {
                        super::tir::NumOp::Add => BinOp::Add,
                        super::tir::NumOp::Sub => BinOp::Sub,
                        super::tir::NumOp::Mul => BinOp::Mul,
                        super::tir::NumOp::Div => BinOp::Div,
                    };
                    let v = arith(op, &x, &y)?;
                    self.t_adopt_made(prog, fl, fr, dst, &v)?;
                }
                Inst::Neg { dst, a } => match l.get(fl.ty(a)).kind {
                    Kind::Integer => {
                        // The least integer has no opposite: too large, as
                        // `-` of two integers says.
                        let n = fl.int(fr, a).checked_neg();
                        fl.set_int(fr, dst, n.ok_or_else(too_large)?);
                    }
                    _ => {
                        let v = match l.to_dyn(fl.ty(a), fl.at(fr, a)) {
                            Value::Int(n) => Value::Int(n.checked_neg().ok_or_else(too_large)?),
                            Value::Num(n) => Value::Num(-n),
                            other => unreachable!("a number: {other:?}"),
                        };
                        self.t_adopt_made(prog, fl, fr, dst, &v)?;
                    }
                },
                Inst::NCmp { op, dst, a, b } => {
                    let x = Layouts::number_at(fl.at(fr, a));
                    let y = Layouts::number_at(fl.at(fr, b));
                    fl.set_bool(fr, dst, cmp_f64(op, x, y));
                }
                Inst::Eq { dst, a, b, ne } => {
                    let v = l.compare(fl.ty(a), fl.at(fr, a), fl.at(fr, b), false);
                    fl.set_bool(fr, dst, v != ne);
                }
                Inst::IsOption { dst, src, option } => {
                    let p = fl.at(fr, src);
                    let v = match &l.get(fl.ty(src)).kind {
                        Kind::Variant(v) => v.option_at(p).1 == Some(option as usize),
                        _ => (p as *const u64).read() == ((option as u64) << 1) | 1,
                    };
                    fl.set_bool(fr, dst, v);
                }
                Inst::Kernel { f, dst, args } => return self.t_kernel(prog, fl, fr, f, dst, args),
                Inst::Record { dst, rec } => self.t_record(prog, fl, fr, dst, rec),
                Inst::OptionField {
                    dst,
                    src,
                    option,
                    field,
                    check,
                } => {
                    let Kind::Variant(v) = &l.get(fl.ty(src)).kind else {
                        unreachable!("a choice with fields")
                    };
                    let (base, at) = v.option_at(fl.at(fr, src));
                    let o = &v.options[option as usize];
                    let f = &o.body.fields[field as usize];
                    if check && at != Some(option as usize) {
                        return Err(Halt::Error(says::not_that_option(
                            f.name.as_str(),
                            o.name.as_str(),
                        )));
                    }
                    copy_bytes(
                        fl.at(fr, dst),
                        base.add(f.offset) as *mut u8,
                        fl.slot(dst).size as usize,
                    );
                }
                Inst::With {
                    dst,
                    src,
                    field,
                    val,
                    once,
                } => self.t_with(prog, fl, fr, dst, src, field, val, once),
                Inst::List { dst, items } => {
                    let items = &fl.lists()[items as usize];
                    let size = match l.get(fl.ty(dst)).kind {
                        Kind::List { item } => l.get(item).size,
                        _ => unreachable!("a list"),
                    };
                    let b = if items.is_empty() {
                        Layouts::empty_list_block()
                    } else {
                        let b = Layouts::new_block(24 + items.len() * size);
                        Layouts::set_list_len_cap(b, items.len(), items.len());
                        for (k, &r) in items.iter().enumerate() {
                            copy_bytes(b.add(24 + k * size), fl.at(fr, r), size);
                        }
                        b
                    };
                    wr_ptr(fl.at(fr, dst), b);
                }
                Inst::Index { dst, list, at } => {
                    let b = block_of(fl.at(fr, list));
                    let n = list_len(b);
                    let i = fl.int(fr, at);
                    if i < 1 || i as u64 > n as u64 {
                        return Err(index_failure(i, n));
                    }
                    let size = fl.slot(dst).size as usize;
                    copy_bytes(fl.at(fr, dst), b.add(24 + (i - 1) as usize * size), size);
                }
                Inst::Push { list, val, once } => self.t_push(prog, fl, fr, list, val, once),
                Inst::TableGet { dst, table, key } => {
                    let Kind::Table { keys, .. } = l.get(fl.ty(table)).kind else {
                        unreachable!("a table")
                    };
                    table_get(
                        l,
                        fl.ty(table),
                        fl.ty(dst),
                        block_of(fl.at(fr, table)),
                        fl.key(fr, key, keys),
                        fl.at(fr, dst),
                    )
                }
                Inst::TableHas { dst, table, key } => {
                    let Kind::Table { item, keys } = l.get(fl.ty(table)).kind else {
                        unreachable!("a table")
                    };
                    let b = block_of(fl.at(fr, table));
                    let v = l.table_item(item, b, fl.key(fr, key, keys)).is_some();
                    fl.set_bool(fr, dst, v);
                }
                Inst::TableSet {
                    table,
                    key,
                    val,
                    name,
                    once,
                } => return self.t_table_set(prog, fl, fr, table, key, val, name, once),
                Inst::TableRemove { table, key, once } => {
                    let Kind::Table { item, keys } = l.get(fl.ty(table)).kind else {
                        unreachable!("a table")
                    };
                    let tp = fl.at(fr, table) as *mut *mut u8;
                    let k = fl.key(fr, key, keys);
                    if l.table_item(item, tp.read(), k).is_some() {
                        let b = self.t_unique_table(prog, item, fl.ty(table), tp, once);
                        l.table_remove(item, b, k);
                    }
                }
                Inst::Call { call, .. } => return self.t_call(prog, fl, fr, call),
                Inst::Ask { dst, ask } => {
                    let a = &tir.asks[ask as usize];
                    let values: Vec<(String, Value)> = a
                        .about
                        .iter()
                        .map(|(n, r)| (n.clone(), fl.value(fr, *r).clone()))
                        .collect();
                    let v = self.ask_with(tir.module, &tir.name, a, values)?;
                    std::ptr::write(fl.at(fr, dst) as *mut Value, v);
                }
                Inst::Together { t } => return self.t_together(prog, fl, fr, t),
                Inst::Tick { counter, msg } => {
                    let n = fl.int(fr, counter) + 1;
                    fl.set_int(fr, counter, n);
                    if n as u64 > tir.max_repeat {
                        return Err(Halt::Error(fl.texts()[msg as usize].to_string()));
                    }
                }
                Inst::Dyn { op, dst, args } => return self.t_dyn(prog, fl, fr, op, dst, args),
                Inst::DropField { src, field } => {
                    self.t_drop_part(prog, fl, fr, Part { reg: src, field })
                }
                // The others run in the loop of `t_exec`.
                Inst::Copy { dst, src } | Inst::Move { dst, src } => fl.copy(fr, dst, src),
                Inst::Const { dst, k } => self.t_const(prog, fl, fr, dst, k),
                Inst::Field { dst, src, field } | Inst::Take { dst, src, field } => {
                    let (body, boxed) = record_of(l, fl.ty(src));
                    let f = &body.fields[field as usize];
                    let from = body_at(boxed, fl.at(fr, src)).add(f.offset);
                    copy_bytes(fl.at(fr, dst), from, fl.slot(dst).size as usize);
                }
                Inst::Deep { more } => {
                    if self.depth + more as usize >= self.max_depth() {
                        return Err(too_deep(self.max_depth()));
                    }
                }
                Inst::Lift { dst, src, field } => {
                    let (body, boxed) = record_of(l, fl.ty(src));
                    let f = &body.fields[field as usize];
                    let n = fl.slot(dst).size as usize;
                    if !boxed {
                        // Kept in place: the register alone holds it.
                        let from = fl.at(fr, src).add(f.offset);
                        copy_bytes(fl.at(fr, dst), from, n);
                        std::ptr::write_bytes(from, 0, n);
                        return Ok(());
                    }
                    let b = block_of(fl.at(fr, src));
                    let from = b.add(8 + f.offset);
                    copy_bytes(fl.at(fr, dst), from, n);
                    if Layouts::held_once(b) {
                        std::ptr::write_bytes(from, 0, n);
                    } else {
                        l.dup_at(f.ty, fl.at(fr, dst));
                    }
                }
                Inst::ICmp {
                    op,
                    exact,
                    dst,
                    a,
                    b,
                } => {
                    let (x, y) = (fl.int(fr, a), fl.int(fr, b));
                    let v = match exact {
                        true => cmp_i64(op, x, y),
                        false => cmp_f64(op, x as f64, y as f64),
                    };
                    fl.set_bool(fr, dst, v);
                }
                Inst::Dup { src } => l.dup_at(fl.ty(src), fl.at(fr, src)),
                Inst::Drop { src } => l.drop_value(fl.ty(src), fl.at(fr, src)),
                Inst::Not { dst, a } => {
                    let v = *fl.at(fr, a) == 0;
                    fl.set_bool(fr, dst, v);
                }
                Inst::ItemAt { dst, list, at } => {
                    let blk = block_of(fl.at(fr, list));
                    let size = fl.slot(dst).size as usize;
                    let k = fl.int(fr, at) as usize;
                    copy_bytes(fl.at(fr, dst), blk.add(24 + k * size), size);
                }
                Inst::IsMissing { dst, src } => {
                    let v = l.is_missing_at(fl.ty(src), fl.at(fr, src));
                    fl.set_bool(fr, dst, v);
                }
                Inst::Len { dst, src } => {
                    let p = fl.at(fr, src);
                    let n = match &l.get(fl.ty(src)).kind {
                        Kind::List { .. } => list_len(block_of(p)),
                        Kind::Table { .. } => Layouts::table_len(block_of(p)),
                        _ => (*(p as *const Text)).char_len(),
                    };
                    fl.set_int(fr, dst, n as i64);
                }
            }
        }
        Ok(())
    }

    /// Makes at register `dst` (whose value was given away or never made)
    /// the value of its type that `v` is, known to have the type.
    fn t_adopt(
        &mut self,
        prog: &Program,
        fl: &Flow,
        fr: *mut u8,
        dst: Reg,
        v: &Value,
    ) -> Result<(), Halt> {
        self.t_adopt_in(prog, fl, fr, dst, v, true)
    }

    /// [`Runtime::t_adopt`] of a value just made here (by a built-in, or
    /// from typed values): it never crossed before and is dropped right
    /// after, so the crossings neither look it up nor keep it.
    pub(super) fn t_adopt_made(
        &mut self,
        prog: &Program,
        fl: &Flow,
        fr: *mut u8,
        dst: Reg,
        v: &Value,
    ) -> Result<(), Halt> {
        self.t_adopt_in(prog, fl, fr, dst, v, false)
    }

    fn t_adopt_in(
        &mut self,
        prog: &Program,
        fl: &Flow,
        fr: *mut u8,
        dst: Reg,
        v: &Value,
        crossings: bool,
    ) -> Result<(), Halt> {
        let l = &prog.layouts;
        let (ty, p) = (fl.ty(dst), fl.at(fr, dst));
        let cx = crossings.then_some(&mut self.tvm.cx);
        // SAFETY: room for a value of `ty`, zeroed first.
        unsafe {
            std::ptr::write_bytes(p, 0, fl.slot(dst).size as usize);
            if let Err(e) = l.adopt_in(ty, v, p, cx) {
                l.drop_value(ty, p);
                return Err(Halt::Error(format!(
                    "a value of another type than the checker's: {e}"
                )));
            }
        }
        Ok(())
    }

    /// `FromDyn`: the `dyn` value `v` as a value of `dst`'s type, with
    /// today's check and message for `why`.
    fn t_from_dyn(
        &mut self,
        prog: &Program,
        fl: &Flow,
        fr: *mut u8,
        dst: Reg,
        why: Why,
        v: &Value,
    ) -> Result<(), Halt> {
        let l = &prog.layouts;
        let ty = fl.ty(dst);
        let name = |k: u32| fl.texts()[k as usize].as_str();
        match why {
            Why::Condition if !matches!(v, Value::Bool(_)) => {
                return Err(Halt::Error(says::not_yes_no(v.kind())));
            }
            Why::Need(k) => {
                let name = name(k);
                let wrong = match (&l.get(ty).kind, v) {
                    (Kind::Integer, Value::Int(_)) => None,
                    (Kind::Integer, _) if name == "item" => Some(says::NOT_AN_ITEM.to_string()),
                    (Kind::Integer, other) => Some(says::needs_whole_number(name, other.kind())),
                    (Kind::Text, Value::Text(_)) => None,
                    (Kind::Text, other) => Some(says::needs_text(name, other.kind())),
                    (Kind::List { .. }, Value::List(_)) => None,
                    // `for each n in b` on `dyn` bytes: each byte, an
                    // integer (spec/system.md §5.3).
                    (Kind::List { .. }, Value::Bytes(b)) if name == "for each" => {
                        let items = b.as_slice().iter().map(|&x| Value::Int(i64::from(x)));
                        let v = Value::list(items.collect());
                        return self.t_adopt(prog, fl, fr, dst, &v);
                    }
                    (Kind::List { .. }, other) => {
                        Some(says::works_on("for each", "a list", other.kind()))
                    }
                    _ => None,
                };
                if let Some(e) = wrong {
                    return Err(Halt::Error(e));
                }
            }
            Why::Answer => {
                // An answer outside the list that goes to `otherwise` may
                // come as a text (a pretended answer): the same answer.
                let mut kind = &l.get(ty).kind;
                if let Kind::Optional { inner, .. } = kind {
                    kind = &l.get(*inner).kind;
                }
                if let (Kind::Choice { .. }, Value::Text(t)) = (kind, v) {
                    return self.t_adopt(prog, fl, fr, dst, &Value::Choice(t.clone()));
                }
            }
            Why::Input(k) => {
                // Today's check of a value given to an input (`vm_start`),
                // then the value it gives made typed.
                if let Some(schema) = prog.schemas[ty.0 as usize].as_ref() {
                    let v = schema
                        .conform(v)
                        .map_err(|e| Halt::Error(format!("input `{}`: {e}", name(k))))?;
                    return self.t_adopt(prog, fl, fr, dst, &v);
                }
            }
            _ => {}
        }
        self.t_adopt(prog, fl, fr, dst, v)
    }

    /// The table in the word at `tp`, made held once: copied when it is not.
    unsafe fn t_unique_table(
        &mut self,
        prog: &Program,
        item: TypeId,
        t: TypeId,
        tp: *mut *mut u8,
        once: bool,
    ) -> *mut u8 {
        let l = &prog.layouts;
        // SAFETY: a table's word.
        unsafe {
            let b = tp.read();
            // `once` is not trusted: a block that crossed into a `Value`
            // is held by the crossings too (and so is copied first).
            let _ = once;
            if Layouts::held_once(b) {
                return b;
            }
            let copy = l.table_copy(item, b);
            l.release_block(t, b);
            wr_ptr(tp as *mut u8, copy);
            copy
        }
    }

    /// `set table[key] to val` (`val` of the item type, or of it as
    /// optional: then `missing` fails); the table and the value are given.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn t_table_set(
        &mut self,
        prog: &Program,
        fl: &Flow,
        fr: *mut u8,
        table: Reg,
        key: Reg,
        val: Reg,
        name: u32,
        once: bool,
    ) -> Result<(), Halt> {
        let l = &prog.layouts;
        let Kind::Table { item, keys } = l.get(fl.ty(table)).kind else {
            unreachable!("a table")
        };
        // SAFETY: the TIR is verified: a table, a key and a value of the
        // item's type (or of it as optional) in their registers.
        unsafe {
            let tp = fl.at(fr, table) as *mut *mut u8;
            let vp = fl.at(fr, val);
            let mut v = vp as *const u8;
            if fl.ty(val) != item {
                if l.is_missing_at(fl.ty(val), vp) {
                    // Given the table and the value: drops them.
                    l.release_block(fl.ty(table), tp.read());
                    return Err(Halt::Error(says::missing_in_table(
                        fl.texts()[name as usize].as_str(),
                        &fl.key(fr, key, keys).shown(),
                    )));
                }
                if let Kind::Optional {
                    niche: Niche::Flag { at, .. },
                    ..
                } = l.get(fl.ty(val)).kind
                {
                    v = vp.add(at);
                }
            }
            let b = self.t_unique_table(prog, item, fl.ty(table), tp, once);
            l.table_set(item, b, fl.key(fr, key, keys), v);
        }
        Ok(())
    }

    /// `Record`: the values given are moved into the new record.
    unsafe fn t_record(&mut self, prog: &Program, fl: &Flow, fr: *mut u8, dst: Reg, rec: u32) {
        let l = &prog.layouts;
        let info = &fl.tir.records[rec as usize];
        let ty = fl.ty(dst);
        // SAFETY: the values given are moved into the record.
        unsafe {
            let (body, base) = match (&l.get(ty).kind, info.option) {
                (Kind::Record { body, boxed: false }, _) => {
                    let p = fl.at(fr, dst);
                    std::ptr::write_bytes(p, 0, body.size);
                    (body, p)
                }
                (Kind::Record { body, boxed: true }, _) => {
                    let b = Layouts::new_block(8 + body.size);
                    wr_ptr(fl.at(fr, dst), b);
                    (body, b.add(8))
                }
                (Kind::Variant(v), Some(o)) if v.in_place => {
                    // The option word, then its body, every byte of the
                    // value written.
                    let ob = &v.options[o as usize].body;
                    let p = fl.at(fr, dst);
                    std::ptr::write_bytes(p, 0, ob.size);
                    (p as *mut u64).write(v.option_word(o));
                    (ob, p)
                }
                (Kind::Variant(v), Some(o)) => {
                    let ob = &v.options[o as usize].body;
                    if ob.fields.is_empty()
                        && let Some(b) = l.option_block(ty, o as usize)
                    {
                        wr_ptr(fl.at(fr, dst), b);
                        return;
                    }
                    let b = Layouts::new_block(8 + ob.size);
                    (b.add(8) as *mut u64).write(o as u64);
                    wr_ptr(fl.at(fr, dst), b);
                    (ob, b.add(8))
                }
                _ => unreachable!("a record"),
            };
            for (f, v) in body.fields.iter().zip(info.values.iter()) {
                match v {
                    Some(r) => {
                        copy_bytes(base.add(f.offset), fl.at(fr, *r), fl.slot(*r).size as usize)
                    }
                    None => {
                        l.missing_at(f.ty, base.add(f.offset));
                        Layouts::put_bit(base.add(body.absent), f.bit.expect("optional"), true);
                    }
                }
            }
        }
    }

    /// `dst = src with field: val`: `src` and `val` are given to it.
    #[allow(clippy::too_many_arguments)]
    unsafe fn t_with(
        &mut self,
        prog: &Program,
        fl: &Flow,
        fr: *mut u8,
        dst: Reg,
        src: Reg,
        field: u32,
        val: Reg,
        once: bool,
    ) {
        let l = &prog.layouts;
        let ty = fl.ty(src);
        let (body, boxed) = record_of(l, ty);
        let f = &body.fields[field as usize];
        let size = l.get(f.ty).size;
        // SAFETY: `src` and `val` are given: moved into `dst`.
        unsafe {
            let base = if boxed {
                let b = block_of(fl.at(fr, src));
                let _ = once;
                let b = if Layouts::held_once(b) {
                    b
                } else {
                    let copy = Layouts::new_block(8 + body.size);
                    l.copy_body(body, b.add(8), copy.add(8));
                    l.release_block(ty, b);
                    copy
                };
                wr_ptr(fl.at(fr, dst), b);
                b.add(8)
            } else {
                if dst != src {
                    std::ptr::copy(fl.at(fr, src), fl.at(fr, dst), body.size);
                }
                fl.at(fr, dst)
            };
            // The value first (it may be a view inside the old one).
            let mut tmp = [0u64; 32];
            let mut big = vec![];
            let keep: *mut u8 = if size <= 256 {
                tmp.as_mut_ptr() as *mut u8
            } else {
                big = vec![0u64; size.div_ceil(8)];
                big.as_mut_ptr() as *mut u8
            };
            std::ptr::copy_nonoverlapping(fl.at(fr, val), keep, size);
            l.drop_value(f.ty, base.add(f.offset));
            std::ptr::copy_nonoverlapping(keep, base.add(f.offset), size);
            drop(big);
            if let Some(bit) = f.bit {
                Layouts::put_bit(base.add(body.absent), bit, false);
            }
        }
    }

    /// `add val to list`: the list and the value are given; the list's
    /// word is written back.
    unsafe fn t_push(
        &mut self,
        prog: &Program,
        fl: &Flow,
        fr: *mut u8,
        list: Reg,
        val: Reg,
        once: bool,
    ) {
        let _ = once;
        // SAFETY: the list and the value are given.
        unsafe {
            push_item(
                &prog.layouts,
                fl.ty(list),
                fl.at(fr, list) as *mut *mut u8,
                fl.at(fr, val),
            )
        }
    }

    /// `Call`: runs the flow on this engine (§5.1) or, through its bridge,
    /// on the dynamic one.
    fn t_call(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        call: u32,
    ) -> Result<(), Halt> {
        let plan = &fl.code(prog).plans[call as usize];
        // SAFETY: a flow of `prog`, which outlives the run.
        let callee: &'p Flow = unsafe { &*plan.flow.0 };
        // SAFETY: the offset of the call's register in `fr`.
        let out = unsafe { fr.add(plan.out as usize) };
        // A call made below the flow's own level: as from there.
        let more = plan.more as usize;
        if !callee.runs_typed() {
            self.depth += more;
            let res = self.t_call_dyn(prog, fl, fr, call, out);
            self.depth -= more;
            return res;
        }
        if self.depth + more >= self.max_depth() {
            let l = &prog.layouts;
            let c = &fl.tir.calls[call as usize];
            // Given the inputs the callee takes: drops them.
            for (k, &r) in c.args.iter().enumerate() {
                if c.owned.get(k) == Some(&true) {
                    // SAFETY: given to the call.
                    unsafe { l.drop_value(fl.ty(r), fl.at(fr, r)) };
                }
            }
            return Err(too_deep(self.max_depth()));
        }
        let mark = self.tvm.mark();
        let nf = self.tvm.push(callee.words, callee.zero());
        for &(from, to, size) in plan.args.iter() {
            // SAFETY: an input's register, of the type of the value given.
            unsafe { copy_bytes(nf.add(to as usize), fr.add(from as usize), size as usize) };
        }
        // Its machine code, when it has some (`native`).
        self.depth += more;
        if let Some(res) = self.tn_run(prog, callee, nf, out) {
            self.depth -= more;
            self.tvm.pop(mark);
            return res;
        }
        self.depth += 1;
        let res = self.t_exec(prog, callee, nf, 0);
        self.depth -= 1 + more;
        let res = res.map(|src| {
            // SAFETY: `Ret` gave its value away: it is the caller's now.
            unsafe { copy_bytes(out, callee.at(nf, src), callee.slot(src).size as usize) }
        });
        self.tvm.pop(mark);
        res
    }

    /// `Call` of a flow that runs with every value `dyn`: the values given
    /// as `Value`s, what it gives adopted.
    #[inline(never)]
    fn t_call_dyn(
        &mut self,
        prog: &Program,
        fl: &Flow,
        fr: *mut u8,
        call: u32,
        out: *mut u8,
    ) -> Result<(), Halt> {
        let l = &prog.layouts;
        let c = &fl.tir.calls[call as usize];
        let mut values = Vec::with_capacity(c.args.len());
        for (k, &r) in c.args.iter().enumerate() {
            let (ty, p) = (fl.ty(r), fl.at(fr, r));
            // SAFETY: a value of the input's type, given or lent.
            unsafe {
                values.push(Some(l.to_dyn_in(ty, p, Some(&mut self.tvm.cx))));
                if c.owned.get(k) == Some(&true) {
                    l.drop_value(ty, p);
                }
            }
        }
        let v = self.dyn_run(c.module, c.decl, values)?;
        let size = l.get(c.gives).size;
        // SAFETY: room for the value the call gives, zeroed first.
        unsafe {
            std::ptr::write_bytes(out, 0, size);
            if let Err(e) = l.adopt_in(c.gives, &v, out, Some(&mut self.tvm.cx)) {
                l.drop_value(c.gives, out);
                return Err(Halt::Error(format!(
                    "flow `{}` gave a value of another type: {e}",
                    c.flow
                )));
            }
        }
        Ok(())
    }

    /// `Together`: its branches at the same time, each on a thread of its
    /// own with a copy of the frame, unless [`Runtime::in_order`] (then one
    /// after another, in written order). The rules are those of the dynamic
    /// engine (`vm_together`).
    ///
    /// The values the branches read are marked shared between threads first
    /// (spec/typed.md §4.5): their counts are changed atomically from then
    /// on, by the branches and by the flow. A branch borrows them (its copy
    /// of the frame holds views), makes and drops its own values on its
    /// thread, and gives its value to the flow.
    fn t_together(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        t: u32,
    ) -> Result<(), Halt> {
        #[cfg(not(target_arch = "wasm32"))]
        if !self.in_order {
            return self.t_together_threads(prog, fl, fr, t);
        }
        self.t_together_in_order(prog, fl, fr, t)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn t_together_threads(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        t: u32,
    ) -> Result<(), Halt> {
        /// A frame lent to the branches, which only read it (each copies it).
        #[derive(Clone, Copy)]
        struct Lent(*const u8);
        // SAFETY: what the frame holds is marked shared before it is lent,
        // and the branches only read it, while the flow waits for them.
        unsafe impl Send for Lent {}
        /// A branch's value: its bytes.
        struct Given(Vec<u64>);
        // SAFETY: the value's blocks of one thread were made on the
        // branch's thread, which has ended (and let go of every other count
        // of them) when the flow takes them; the rest is shared.
        unsafe impl Send for Given {}
        type Done = (Result<Given, Halt>, Vec<TraceEntry>, Vec<StepKey>);

        let l = &prog.layouts;
        let branches = &fl.tir.togethers[t as usize];
        for &r in fl.tir.together_reads[t as usize].iter() {
            // SAFETY: live where `together` is (its branches read it).
            unsafe { l.share_value(fl.ty(r), fl.at(fr, r)) };
        }
        let fi = prog.flows.index_of(fl);
        let (p, ai, depth, record, engine) =
            (self.p, self.ai, self.depth, self.record, self.engine);
        let lent = Lent(fr);
        let tracked = track::snapshot();
        let tracked = &tracked;
        // Each branch on a thread of the pool tasks run on (spec/system.md
        // §16.1), with a watch of its own: branches share no channel
        // (E0301).
        let jobs: Vec<crate::runtime::tasks::pool::Ran<'_, (Done, Option<track::Live>)>> = branches
            .iter()
            .map(|&(res, entry)| {
                let job = move || {
                    let lent = lent;
                    let _tasks = crate::value::task::Scope::fresh();
                    if let Some(live) = tracked {
                        track::start_with(live.clone());
                    }
                    let fl = &prog.flows[fi];
                    let mut rt = Runtime {
                        p,
                        ai,
                        path: vec![],
                        trace: vec![],
                        depth,
                        in_order: false,
                        record,
                        engine,
                        trusted: false,
                        keep_given: false,
                        tvm: Stack::default(),
                    };
                    rt.tvm.layouts = Some(std::ptr::NonNull::from(&*prog.layouts));
                    let mine = rt.tvm.push(fl.words, &[]);
                    // SAFETY: frames of `fl.words` words; the copy holds
                    // views of the flow's values.
                    unsafe { std::ptr::copy_nonoverlapping(lent.0, mine, fl.words * 8) };
                    let done = rt.t_exec(prog, fl, mine, entry).map(|src| {
                        let size = fl.slot(res).size as usize;
                        let mut v = vec![0u64; size.div_ceil(8)];
                        // SAFETY: the branch gave its value at `src`.
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                fl.at(mine, src),
                                v.as_mut_ptr() as *mut u8,
                                size,
                            )
                        };
                        Given(v)
                    });
                    let trace = std::mem::take(&mut rt.trace);
                    let path = std::mem::take(&mut rt.path);
                    // The branch's crossings let go of their counts
                    // here, on its thread.
                    drop(rt);
                    let live = tracked.as_ref().map(|_| track::take());
                    ((done, trace, path), live)
                };
                Box::new(job) as Box<dyn FnOnce() -> (Done, Option<track::Live>) + Send + '_>
            })
            .collect();
        let results: Vec<(Done, Option<track::Live>)> = crate::runtime::tasks::pool::run_all(jobs)
            .into_iter()
            .map(|r| {
                let failed = |why: String| ((Err(Halt::Error(why)), vec![], vec![]), None);
                match r {
                    Ok(r) => r,
                    Err(None) => failed("a branch of `together` crashed".into()),
                    Err(Some(e)) => failed(format!("cannot start a branch: {e}")),
                }
            })
            .collect();
        if let Some(before) = tracked {
            for (_, live) in &results {
                if let Some(after) = live {
                    track::merge(before, after);
                }
            }
        }
        let results: Vec<Done> = results.into_iter().map(|(d, _)| d).collect();
        if let Some(halt) = results.iter().find_map(|(r, ..)| r.as_ref().err().cloned()) {
            for ((r, trace, _), &(res, _)) in results.into_iter().zip(branches.iter()) {
                if let Ok(Given(mut v)) = r {
                    // SAFETY: the value of a branch that ended: it goes with
                    // the failure.
                    unsafe { l.drop_value(fl.ty(res), v.as_mut_ptr() as *mut u8) };
                }
                if self.record {
                    self.trace.extend(trace.into_iter().map(|mut t| {
                        t.failed_block = true;
                        t
                    }));
                }
            }
            return Err(halt);
        }
        for ((r, trace, path), &(res, _)) in results.into_iter().zip(branches.iter()) {
            if let Ok(Given(v)) = r {
                let size = fl.slot(res).size as usize;
                // SAFETY: the branch's value, given to the flow's register.
                unsafe {
                    std::ptr::copy_nonoverlapping(v.as_ptr() as *const u8, fl.at(fr, res), size)
                };
            }
            self.trace.extend(trace);
            self.path.extend(path);
        }
        Ok(())
    }

    /// `Together`, its branches one after another, in written order.
    fn t_together_in_order(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        t: u32,
    ) -> Result<(), Halt> {
        let l = &prog.layouts;
        let branches = &fl.tir.togethers[t as usize];
        let mark = self.trace.len();
        for (k, &(res, entry)) in branches.iter().enumerate() {
            match self.t_exec(prog, fl, fr, entry) {
                Ok(src) => fl.copy(fr, res, src),
                Err(h) => {
                    // What the branches that ended gave goes with the
                    // failure.
                    for &(r, _) in &branches[..k] {
                        // SAFETY: given by a branch that ended.
                        unsafe { l.drop_value(fl.ty(r), fl.at(fr, r)) };
                    }
                    for t in &mut self.trace[mark..] {
                        t.failed_block = self.record;
                    }
                    return Err(h);
                }
            }
        }
        Ok(())
    }
}

/// Whether the texts at `x` and `y` are equal. Two texts kept in place are
/// equal when their first two words are (spec/typed.md §3.10).
///
/// # Safety
///
/// `x` and `y` hold texts (8-aligned).
#[inline(always)]
unsafe fn text_eq(x: *const u8, y: *const u8) -> bool {
    const DATA: usize = crate::value::TEXT_DATA_AT;
    // SAFETY: as the caller promises.
    unsafe {
        let w = |p: *const u8, at: usize| (p.add(at) as *const u64).read();
        if w(x, DATA) == 0 && w(y, DATA) == 0 {
            w(x, 0) == w(y, 0) && w(x, 8) == w(y, 8)
        } else {
            // The kernel's comparison (spec/system.md §14.4), as native
            // code's.
            (crate::runtime::kfns::kernel().text_eq)(x as *const Text, y as *const Text) != 0
        }
    }
}

impl ops::Test {
    /// Whether the test holds of the frame `fr`.
    ///
    /// # Safety
    ///
    /// Its registers are in the frame, of their types.
    #[inline(always)]
    unsafe fn holds(&self, fr: *mut u8) -> bool {
        // SAFETY: as the caller promises.
        unsafe {
            match *self {
                ops::Test::AndK { a, m, k, eq } => (fr_int(fr, a) & m == k) == eq,
                ops::Test::CmpK { op, a, k } => cmp_i64(op, fr_int(fr, a), k),
                ops::Test::Byte { cond } => *fr.add(cond as usize) != 0,
            }
        }
    }
}

impl ops::Arith {
    /// The value the operation gives in the frame `fr`, and whether it
    /// gives one (`false`: past the integers).
    ///
    /// # Safety
    ///
    /// Its registers are in the frame, integers (or a word, copied).
    #[inline(always)]
    unsafe fn eval(&self, fr: *mut u8) -> (i64, bool) {
        use ops::Arith as A;
        // SAFETY: as the caller promises.
        unsafe {
            match *self {
                A::Copy { src } => (fr_int(fr, src), true),
                A::Word { w } => (w, true),
                A::AddK { a, k } => {
                    let (v, o) = fr_int(fr, a).overflowing_add(k);
                    (v, !o)
                }
                A::MulK { a, k } => {
                    let (v, o) = fr_int(fr, a).overflowing_mul(k);
                    (v, !o)
                }
                A::MulAddK { a, m, c } => {
                    let (v, o) = fr_int(fr, a).overflowing_mul(m);
                    let (v, p) = v.overflowing_add(c);
                    (v, !(o | p))
                }
                A::DivK { a, k } => {
                    std::hint::assert_unchecked(k > 0);
                    let x = fr_int(fr, a);
                    let q = x / k;
                    (if x % k < 0 { q - 1 } else { q }, true)
                }
                A::RemK { a, k } => {
                    std::hint::assert_unchecked(k > 0);
                    let r = fr_int(fr, a) % k;
                    (if r < 0 { r + k } else { r }, true)
                }
                A::ShrK { a, s } => (fr_int(fr, a) >> (s & 63), true),
                A::AndK { a, m } => (fr_int(fr, a) & m, true),
            }
        }
    }
}

/// Where a branch goes: `t` when `c` holds, else `f`, as a branch the
/// processor guesses (not a choice of values made after the test is
/// known, which the next operation, read from the place chosen, would
/// wait for).
#[inline(always)]
fn way(c: bool, t: u32, f: u32) -> usize {
    if c {
        t as usize
    } else {
        std::hint::cold_path();
        f as usize
    }
}

/// The integer at `at` in the frame `fr`.
///
/// # Safety
///
/// An integer (or a word) of the frame.
#[inline(always)]
unsafe fn fr_int(fr: *mut u8, at: u32) -> i64 {
    // SAFETY: as the caller promises.
    unsafe { (fr.add(at as usize) as *const i64).read() }
}

/// The failure of `list[i]` of a list of `n` items.
#[cold]
#[inline(never)]
fn index_failure(i: i64, n: usize) -> Halt {
    Halt::Error(says::no_item(i, n))
}

/// How `div` or `rem` by `y` fails: by zero, or the least integer by -1.
#[cold]
#[inline(never)]
fn div_rem_failure(name: &str, y: i64) -> Halt {
    match y {
        0 => Halt::Error(says::divide_by_zero(name)),
        _ => too_large(),
    }
}

/// For each comparison, whether it holds when the first is less (bit 0),
/// the same (bit 1), greater (bit 2): a comparison without a branch.
const CMP_HOLDS: [u8; 6] = [0b010, 0b101, 0b001, 0b011, 0b100, 0b110];

#[inline(always)]
fn cmp_i64(op: CmpOp, x: i64, y: i64) -> bool {
    let ord = u32::from(x > y) + u32::from(x >= y);
    (CMP_HOLDS[op as usize] >> ord) & 1 != 0
}

/// Two integers compared as numbers (`f64`), as the language compares
/// them: as integers when both have 53 bits or fewer (each is then a
/// number exactly, so the order is the same), without converting them.
#[inline(always)]
fn cmp_num(op: CmpOp, x: i64, y: i64) -> bool {
    const EXACT: u64 = 1 << 53;
    if x.unsigned_abs() <= EXACT && y.unsigned_abs() <= EXACT {
        cmp_i64(op, x, y)
    } else {
        std::hint::cold_path();
        cmp_f64(op, x as f64, y as f64)
    }
}

fn cmp_f64(op: CmpOp, x: f64, y: f64) -> bool {
    match op {
        CmpOp::Eq => x == y,
        CmpOp::Ne => x != y,
        CmpOp::Lt => x < y,
        CmpOp::Le => x <= y,
        CmpOp::Gt => x > y,
        CmpOp::Ge => x >= y,
    }
}

/// `add` of the value at `vp` (given) to the list of type `ty` whose word
/// is at `lp` (given; written back): in place when its block is held once
/// and has room, grown in place when held once (`realloc`), else copied
/// with twice the room (`once` is not trusted: a block that crossed into a
/// `Value` is held by the crossings too).
///
/// # Safety
/// `lp` holds a list of type `ty`, `vp` a value of its item type.
pub(super) unsafe fn push_item(l: &Layouts, ty: TypeId, lp: *mut *mut u8, vp: *const u8) {
    let Kind::List { item } = l.get(ty).kind else {
        unreachable!("a list")
    };
    let size = l.get(item).size;
    // SAFETY: as the caller promises.
    unsafe {
        let b = lp.read();
        let empty = b == Layouts::empty_list_block();
        let held_once = !empty && Layouts::held_once(b);
        let (len, cap) = Layouts::list_len_cap(b);
        let b = if held_once && len < cap {
            b
        } else if held_once {
            let (nb, new_cap) = Layouts::grow_list(b, len, cap, size, len + 1, (cap * 2).max(4));
            Layouts::set_list_len_cap(nb, len, new_cap);
            nb
        } else {
            // Twice the items: the room of a list copied (held more than
            // once) is not that of the list it was copied from.
            let new_cap = (len * 2).max(4);
            let nb = Layouts::new_block(24 + new_cap * size);
            for k in 0..len {
                l.copy(item, b.add(24 + k * size), nb.add(24 + k * size));
            }
            if !empty {
                l.release_block(ty, b);
            }
            Layouts::set_list_len_cap(nb, len, new_cap);
            nb
        };
        copy_bytes(b.add(24 + len * size), vp, size);
        (b.add(8) as *mut u64).write((len + 1) as u64);
        wr_ptr(lp as *mut u8, b);
    }
}

/// `set item i of xs to v` (spec/core.md §5.2) on the list of type `ty`
/// whose word is at `lp` (given; written back): item `i`, counted from 1,
/// replaced by a copy of the value at `vp` (lent). The list is changed in
/// place when held once, else copied first. A number outside the list
/// fails as `item i of xs` does, the list dropped.
///
/// # Safety
/// `lp` holds a list of type `ty`, `vp` a value of its items' type.
pub(super) unsafe fn set_item(
    l: &Layouts,
    ty: TypeId,
    lp: *mut *mut u8,
    i: i64,
    vp: *const u8,
) -> Result<(), Halt> {
    let Kind::List { item } = l.get(ty).kind else {
        unreachable!("a list")
    };
    let size = l.get(item).size;
    // SAFETY: as the caller promises.
    unsafe {
        let b = lp.read();
        let n = list_len(b);
        if i < 1 || i as u64 > n as u64 {
            l.drop_value(ty, lp as *mut u8);
            return Err(index_failure(i, n));
        }
        let b = if Layouts::held_once(b) {
            b
        } else {
            let nb = Layouts::new_block(24 + n * size);
            Layouts::set_list_len_cap(nb, n, n);
            for k in 0..n {
                l.copy(item, b.add(24 + k * size), nb.add(24 + k * size));
            }
            l.release_block(ty, b);
            nb
        };
        let p = b.add(24 + (i - 1) as usize * size);
        if l.get(item).pointers.is_empty() {
            copy_bytes(p, vp, size);
        } else {
            // The value first: it may be held by the item it replaces.
            let mut old = vec![0u64; size.div_ceil(8)];
            copy_bytes(old.as_mut_ptr() as *mut u8, p, size);
            l.copy(item, vp, p);
            l.drop_value(item, old.as_mut_ptr() as *mut u8);
        }
        wr_ptr(lp as *mut u8, b);
    }
    Ok(())
}

/// Room in the list of type `ty` whose word is at `lp` (given; written
/// back) for `n` more items, the list then held once (spec/typed.md §6.34):
/// as [`push_item`] leaves it before an item is written, for `n` of them at
/// once. A list held once without that room grows (to twice its room, or
/// what is asked); the empty list, or one held more than once, becomes a
/// block of its own with its items copied.
///
/// # Safety
/// `lp` holds a list of type `ty`.
#[cfg(prom_native)]
pub(super) unsafe fn room_items(l: &Layouts, ty: TypeId, lp: *mut *mut u8, n: usize) {
    let Kind::List { item } = l.get(ty).kind else {
        unreachable!("a list")
    };
    let size = l.get(item).size;
    // SAFETY: as the caller promises.
    unsafe {
        let b = lp.read();
        let empty = b == Layouts::empty_list_block();
        let held_once = !empty && Layouts::held_once(b);
        let (len, cap) = Layouts::list_len_cap(b);
        let want = len + n;
        let b = if held_once && want <= cap {
            b
        } else if held_once {
            let (nb, new_cap) = Layouts::grow_list(b, len, cap, size, want, (cap * 2).max(want));
            Layouts::set_list_len_cap(nb, len, new_cap);
            nb
        } else {
            let new_cap = (len * 2).max(want).max(4);
            let nb = Layouts::new_block(24 + new_cap * size);
            for k in 0..len {
                l.copy(item, b.add(24 + k * size), nb.add(24 + k * size));
            }
            if !empty {
                l.release_block(ty, b);
            }
            Layouts::set_list_len_cap(nb, len, new_cap);
            nb
        };
        wr_ptr(lp as *mut u8, b);
    }
}

/// `Reserve` (spec/typed.md §6.26): room in the list of type `ty` whose
/// word is at `lp` (given; written back) for the items of a loop from `lo`
/// to `hi`, `times` items a round ([`super::tir::reserve_count`]). The
/// empty list becomes a block of that room (the thread's spare block when
/// it fits); a list held once grows to it; a list held more than once is
/// left as it is.
///
/// # Safety
/// `lp` holds a list of type `ty`.
pub(super) unsafe fn reserve_items(
    l: &Layouts,
    ty: TypeId,
    lp: *mut *mut u8,
    lo: i64,
    hi: i64,
    times: u32,
) {
    let Kind::List { item } = l.get(ty).kind else {
        unreachable!("a list")
    };
    let size = l.get(item).size;
    let n = super::tir::reserve_count(lo, hi, times, size);
    if n == 0 {
        return;
    }
    // SAFETY: as the caller promises.
    unsafe {
        let b = lp.read();
        if b == Layouts::empty_list_block() {
            wr_ptr(lp as *mut u8, Layouts::new_list(size, n).0);
        } else if Layouts::held_once(b) {
            let (len, cap) = Layouts::list_len_cap(b);
            if cap - len < n {
                let (nb, new_cap) = Layouts::grow_list(b, len, cap, size, len + n, len + n);
                Layouts::set_list_len_cap(nb, len, new_cap);
                wr_ptr(lp as *mut u8, nb);
            }
        }
    }
}

/// `table[key]` into `d`, a value of type `ty` (`T, optional`), from the
/// block `b` (lent) of a table of type `table`: a view of the item, or
/// `missing`.
///
/// # Safety
/// `b` is the block of a table of type `table`; `d` is room for a value
/// of `ty`.
pub(super) unsafe fn table_get(
    l: &Layouts,
    table: TypeId,
    ty: TypeId,
    b: *mut u8,
    key: TKey,
    d: *mut u8,
) {
    let Kind::Table { item, .. } = l.get(table).kind else {
        unreachable!("a table")
    };
    // SAFETY: as the caller promises.
    unsafe {
        match l.table_item(item, b, key) {
            Some(p) => {
                let size = l.get(item).size;
                match l.get(ty).kind {
                    Kind::Optional {
                        niche: Niche::Flag { flag, at },
                        ..
                    } => {
                        copy_bytes(d.add(at), p, size);
                        *d.add(flag) = 0;
                    }
                    _ => copy_bytes(d, p, size),
                }
            }
            None => l.missing_at(ty, d),
        }
    }
}
