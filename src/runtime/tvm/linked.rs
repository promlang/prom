//! The selfhost programs' typed program, made when prom is built and
//! linked into it (spec/typed.md §6.50).
//!
//! `build.rs` runs this crate's own front end, lowering and ownership on
//! the selfhost programs (through `prom-stage0`, the same sources built for
//! the machine that builds prom) and writes the program with [`write`]:
//! its type table, and for each flow what the engines need before they run
//! it (its frame's size, how it runs, the flows it calls) and its TIR. The
//! binary reads it with [`read`]: the table and the layouts at once, each
//! flow's TIR and registers the first time an engine needs them
//! ([`LazyTir`], [`LazySlots`]); a flow whose machine code is linked in
//! too never needs them unless it fails or runs an instruction through the
//! kernel.
//!
//! Nothing read here is verified: it is part of the binary, made by these
//! very sources when the binary was built, as trusted as the Rust code
//! around it (§6.50 says why). The reader still never panics on bytes that
//! are not one: [`read`] gives `None`, and the program is made as for any
//! project.

use super::*;
use crate::cache::bytes::Reader;
#[cfg(not(target_arch = "wasm32"))]
use crate::cache::bytes::Writer;
use crate::runtime::tir::Apart;
use crate::runtime::tir::keep;
use std::ops::{Deref, DerefMut};
use std::sync::OnceLock;

/// Where a flow's TIR is read from, the first time it is needed: its
/// bytes in the binary, the declaration it is, and the program's types
/// and layouts (owned by the [`Program`] the flow is part of, which
/// outlives it). In the WebAssembly playground too (spec/typed.md §6.63).
struct Source {
    bytes: Part,
    /// Each register as the engines reach it, apart from the TIR
    /// (spec/typed.md §6.51).
    regs: Regs,
    module: usize,
    decl: usize,
    /// How many types the program has.
    types: usize,
    layouts: *const Layouts,
}

/// Where a flow's TIR is in the binary.
#[derive(Clone)]
enum Part {
    /// Its bytes, as they are.
    Here(&'static [u8]),
    /// Among the bytes of the TIR of every flow, packed ([`Packed`]).
    #[cfg(not(target_arch = "wasm32"))]
    Packed(&'static Packed, std::ops::Range<usize>),
}

impl Part {
    fn get(&self) -> &'static [u8] {
        match self {
            Part::Here(bytes) => bytes,
            #[cfg(not(target_arch = "wasm32"))]
            Part::Packed(packed, at) => packed
                .get()
                .get(at.clone())
                .expect("the TIR linked into prom is whole"),
        }
    }
}

/// Where a flow's registers are in the binary.
#[derive(Clone)]
enum Regs {
    /// Beside its TIR, used where they are ([`read_slots`], spec/typed.md
    /// §6.53).
    Here(&'static [u8]),
    /// Apart from its TIR, which is packed: short ([`compact_slot_bytes`],
    /// §6.67). Never in the playground, whose program is not packed.
    #[cfg(not(target_arch = "wasm32"))]
    Short(&'static [u8]),
}

/// The TIR of every flow of a program linked into prom, packed
/// (`cache::pack`): in a native build, whose flows have machine code
/// linked too and need it only when one fails or runs an instruction
/// through the kernel (never, on the usual paths). Unpacked the first time
/// a flow needs it (spec/typed.md §6.67).
#[cfg(not(target_arch = "wasm32"))]
struct Packed {
    bytes: &'static [u8],
    unpacked: OnceLock<&'static [u8]>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Packed {
    /// The bytes, unpacked now if they were not.
    fn get(&self) -> &'static [u8] {
        self.unpacked.get_or_init(|| {
            crate::cache::pack::unpacked(self.bytes).expect("the TIR linked into prom is whole")
        })
    }
}

/// A flow's TIR: made with the flow, or read from the binary the first
/// time it is needed ([`Source`]). Boxed: a flow is small until then.
pub(crate) struct LazyTir {
    tir: OnceLock<Box<Tir>>,
    from: Option<Source>,
}

impl LazyTir {
    pub(crate) fn ready(tir: Tir) -> LazyTir {
        LazyTir {
            tir: OnceLock::from(Box::new(tir)),
            from: None,
        }
    }

    #[cold]
    #[inline(never)]
    fn read(&self) -> &Tir {
        self.tir.get_or_init(|| {
            let f = self.from.as_ref().expect("a TIR made or linked");
            Box::new(
                keep::decode_tir(f.types, f.module, f.decl, f.bytes.get())
                    .expect("the TIR linked into prom is whole"),
            )
        })
    }
}

impl Deref for LazyTir {
    type Target = Tir;

    #[inline]
    fn deref(&self) -> &Tir {
        match self.tir.get() {
            Some(t) => t,
            None => self.read(),
        }
    }
}

impl DerefMut for LazyTir {
    fn deref_mut(&mut self) -> &mut Tir {
        let _ = &**self;
        self.tir.get_mut().expect("read just now")
    }
}

impl std::fmt::Debug for LazyTir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}

/// A flow's registers as the engines reach them: made with the flow, or
/// read from the binary the first time they are needed (only the
/// registers of its TIR are read), where they are in it when they can be
/// (spec/typed.md §6.53).
pub(crate) struct LazySlots {
    slots: OnceLock<Slots>,
    from: Option<Source>,
}

/// A flow's registers: made, or in the binary.
pub(super) enum Slots {
    Made(Box<[Slot]>),
    InBinary(&'static [Slot]),
}

impl Deref for Slots {
    type Target = [Slot];

    #[inline]
    fn deref(&self) -> &[Slot] {
        match self {
            Slots::Made(s) => s,
            Slots::InBinary(s) => s,
        }
    }
}

impl LazySlots {
    pub(crate) fn ready(slots: Box<[Slot]>) -> LazySlots {
        LazySlots {
            slots: OnceLock::from(Slots::Made(slots)),
            from: None,
        }
    }

    #[cold]
    #[inline(never)]
    fn read(&self) -> &[Slot] {
        self.slots.get_or_init(|| {
            let f = self.from.as_ref().expect("slots made or linked");
            // SAFETY: the program's own layouts, which outlive its flows.
            let layouts = unsafe { &*f.layouts };
            match &f.regs {
                Regs::Here(bytes) => read_slots(bytes, layouts),
                #[cfg(not(target_arch = "wasm32"))]
                Regs::Short(bytes) => read_compact_slots(bytes, layouts),
            }
            .expect("the registers linked into prom are whole")
        })
    }
}

impl Deref for LazySlots {
    type Target = [Slot];

    #[inline]
    fn deref(&self) -> &[Slot] {
        match self.slots.get() {
            Some(s) => s,
            None => self.read(),
        }
    }
}

impl DerefMut for LazySlots {
    fn deref_mut(&mut self) -> &mut [Slot] {
        let _ = &**self;
        let slots = self.slots.get_mut().expect("read just now");
        if let Slots::InBinary(s) = slots {
            *slots = Slots::Made((*s).into());
        }
        match slots {
            Slots::Made(s) => s,
            Slots::InBinary(_) => unreachable!("made just now"),
        }
    }
}

/// What a run on machine code needs of a flow's TIR ([`Apart`]), read from
/// the binary the first time it is needed (spec/typed.md §6.52); nothing
/// for a flow not linked into prom, whose TIR is at hand.
pub(crate) struct LazyApart {
    apart: OnceLock<Box<Apart>>,
    /// Its bytes and how many types the program has.
    from: Option<(&'static [u8], usize)>,
}

impl LazyApart {
    pub(crate) fn none() -> LazyApart {
        LazyApart {
            apart: OnceLock::new(),
            from: None,
        }
    }

    /// What is kept apart, read now if it was not; `None` for a flow not
    /// linked into prom.
    #[inline]
    pub(crate) fn get(&self) -> Option<&Apart> {
        match self.apart.get() {
            Some(a) => Some(a),
            None => self.read(),
        }
    }

    /// [`LazyApart::get`] the first time.
    #[cold]
    #[inline(never)]
    fn read(&self) -> Option<&Apart> {
        let (bytes, types) = self.from?;
        Some(self.apart.get_or_init(|| {
            Box::new(keep::decode_apart(types, bytes).expect("what is linked into prom is whole"))
        }))
    }
}

/// The type table of a program linked into prom ([`read`]): read the
/// first time something needs it (spec/typed.md §6.51). What a run needs
/// of it, the type of each declared record, is read with the program.
pub(crate) struct LinkedTypes {
    /// The bytes of the table (`keep::encode_types`).
    table: &'static [u8],
    types: OnceLock<crate::types::Types>,
    /// Each record declared, in the order of their declarations.
    records: Box<[Record]>,
}

/// A record type of a program linked into prom ([`LinkedTypes`]).
struct Record {
    /// Its module and declaration.
    at: (usize, usize),
    ty: TypeId,
    /// The fingerprint of its layout (`crate::typed::image::fingerprint`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fingerprint: u64,
}

impl LinkedTypes {
    /// The table, read now if it was not.
    pub(crate) fn get(&self) -> &crate::types::Types {
        self.types.get_or_init(|| {
            keep::read_types(&mut Reader::new(self.table))
                .map(|(t, _)| t)
                .expect("the types linked into prom are whole")
        })
    }

    /// The type of the record declared as declaration `decl` of module
    /// `m`, as [`crate::types::Types::find`] finds it in the table.
    pub(crate) fn record(&self, m: usize, decl: usize) -> Option<TypeId> {
        let k = self
            .records
            .binary_search_by_key(&(m, decl), |r| r.at)
            .ok()?;
        Some(self.records[k].ty)
    }

    /// The fingerprint of the layout of record type `t`, made when the
    /// program was (the same as `crate::typed::image::fingerprint` gives).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn fingerprint(&self, t: TypeId) -> Option<u64> {
        self.records
            .iter()
            .find(|r| r.ty == t)
            .map(|r| r.fingerprint)
    }
}

/// The size in bytes of a register as [`write`] writes it: its offset in
/// the frame, the size of its type's layout and its type, as [`Slot`] has
/// them (`u32`, little-endian).
const SLOT_BYTES: usize = 12;

const _: () =
    assert!(std::mem::size_of::<Slot>() == SLOT_BYTES && std::mem::align_of::<Slot>() == 4);

/// A flow's registers as [`write`] writes them apart from its TIR: how
/// many bytes of padding, those bytes, then each register as [`Slot`] has
/// it ([`SLOT_BYTES`]), so that they start at a multiple of 4 in the
/// binary and are used where they are (spec/typed.md §6.53). Each is
/// checked against the layouts; when they are not at such a place (bytes
/// not linked into prom), they are copied.
pub(super) fn read_slots(bytes: &'static [u8], layouts: &Layouts) -> Option<Slots> {
    let (&pad, rest) = bytes.split_first()?;
    let regs = rest.get(usize::from(pad)..)?;
    if regs.len() % SLOT_BYTES != 0 {
        return None;
    }
    let word = |i: usize, k: usize| {
        let at = i * SLOT_BYTES + 4 * k;
        u32::from_le_bytes([regs[at], regs[at + 1], regs[at + 2], regs[at + 3]])
    };
    let n = regs.len() / SLOT_BYTES;
    for i in 0..n {
        let ty = word(i, 2) as usize;
        if ty >= layouts.len() || layouts.get(TypeId(ty as u32)).size != word(i, 1) as usize {
            return None;
        }
    }
    if cfg!(target_endian = "little") && regs.as_ptr().addr() % std::mem::align_of::<Slot>() == 0 {
        // SAFETY: `Slot` is three `u32`s (`repr(C)`, no padding, checked
        // above), the bytes are as many registers, little-endian on a
        // little-endian machine, aligned as `Slot`, part of the binary and
        // never changed; each is a register the layouts have.
        let slots = unsafe { std::slice::from_raw_parts(regs.as_ptr().cast::<Slot>(), n) };
        return Some(Slots::InBinary(slots));
    }
    let made: Box<[Slot]> = (0..n)
        .map(|i| Slot {
            at: word(i, 0),
            size: word(i, 1),
            ty: TypeId(word(i, 2)),
        })
        .collect();
    Some(Slots::Made(made))
}

/// `slots` written short: how many, then each one's offset in the frame
/// and its type (LEB128), its size being its type's ([`read_slots`]
/// checks they agree). What a program whose TIR is packed has of its
/// flows' registers, read by [`read_compact_slots`] (spec/typed.md
/// §6.67).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn compact_slot_bytes(slots: &[Slot]) -> Vec<u8> {
    let mut w = Writer::default();
    w.len(slots.len());
    for s in slots {
        w.uint(s.at.into());
        w.uint(s.ty.0.into());
    }
    w.buf
}

/// The registers [`compact_slot_bytes`] wrote, each of a type the layouts
/// have, its size that type's; `None` when the bytes are not such.
#[cfg(not(target_arch = "wasm32"))]
fn read_compact_slots(bytes: &[u8], layouts: &Layouts) -> Option<Slots> {
    let mut r = Reader::new(bytes);
    let n = r.len()?;
    let mut made = Vec::with_capacity(n.min(bytes.len()));
    for _ in 0..n {
        let at = r.u32()?;
        let ty = r.u32()?;
        if ty as usize >= layouts.len() {
            return None;
        }
        let size = u32::try_from(layouts.get(TypeId(ty)).size).ok()?;
        made.push(Slot {
            at,
            size,
            ty: TypeId(ty),
        });
    }
    r.at_end().then(|| Slots::Made(made.into()))
}

/// The bytes [`read_slots`] reads of `slots`, written `at` bytes from a
/// multiple of 4: so padded that the registers start at a multiple of 4.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn slot_bytes(slots: &[Slot], at: usize) -> Vec<u8> {
    let pad = (4 - (at + 1) % 4) % 4;
    let mut out = Vec::with_capacity(1 + pad + slots.len() * SLOT_BYTES);
    out.push(pad as u8);
    out.resize(1 + pad, 0);
    for s in slots {
        for word in [s.at, s.size, s.ty.0] {
            out.extend_from_slice(&word.to_le_bytes());
        }
    }
    out
}

/// Pads `w` with a part of zeros (how many, then those), so that a part
/// of `n` bytes written next (its length, then its bytes) starts at a
/// multiple of `align` from the start of `w`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn pad_for(w: &mut Writer, n: usize, align: usize) {
    let mut len = Writer::default();
    len.len(n);
    // The padding is less than 128 bytes: its length takes one.
    let at = w.buf.len() + 1 + len.buf.len();
    let pad = (align - at % align) % align;
    w.len(pad);
    w.buf.resize(w.buf.len() + pad, 0);
}

/// [`Mode::Dynamic`]'s reasons, by their number in the bytes.
const REASONS: [&str; 4] = [UNSOUND, NEVER_FITS, RUNS_UNSOUND, SAME_NAMES];

/// The bytes of program `prog` of the project of `rt` (made in this
/// process, every flow's TIR at hand): see the module. `None` for a
/// program that is not kept so (one that asks).
///
/// `kernel` says, for each flow, the places of the instructions its
/// machine code runs through the kernel (none without machine code), kept
/// apart from its TIR with the rest of what a run on machine code needs
/// ([`Apart`], spec/typed.md §6.52).
///
/// With `pack`, the TIR and registers of the flows are packed
/// (`cache::pack`, spec/typed.md §6.67): for a program whose every flow
/// has machine code linked too, which needs them only off its usual
/// paths.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn write(
    rt: &Runtime,
    prog: &Program,
    kernel: &[Vec<u32>],
    pack: bool,
) -> Option<Vec<u8>> {
    let mut w = Writer::default();
    // The type table apart, read only when it is needed (spec/typed.md
    // §6.51), and the record types by their declarations, which is what
    // a run looks types up by.
    let types = prog.types(rt);
    let mut table = Writer::default();
    keep::encode_types(&mut table, types, prog.layouts.closed());
    w.len(table.buf.len());
    w.buf.extend_from_slice(&table.buf);
    let mut records: Vec<(usize, usize, u32)> = (0..types.len() as u32)
        .filter_map(|t| match *types.get(TypeId(t)) {
            crate::types::Type::Record { module, decl } => Some((module, decl, t)),
            _ => None,
        })
        .collect();
    records.sort_unstable();
    w.len(records.len());
    for (m, d, t) in records {
        w.len(m);
        w.len(d);
        w.uint(t.into());
        w.uint(crate::typed::image::fingerprint(&prog.layouts, TypeId(t)));
    }
    // The layouts as made, so that they are read rather than made again
    // from the types.
    prog.layouts.write(&mut w);
    // Each flow's entry, then each flow's TIR, registers and what is kept
    // apart from its TIR, after every entry: reading the entries touches
    // only their pages of the binary (spec/typed.md §6.52). With `pack`,
    // what is kept apart and the registers first, then the TIR of every
    // flow, packed (§6.67).
    let mut hot = Writer::default();
    let mut blobs = Writer::default();
    w.len(prog.flows.len());
    let mut schemas: Vec<u32> = vec![];
    for (k, fl) in prog.flows.iter().enumerate() {
        let t = &*fl.tir;
        w.len(t.module);
        w.len(t.decl);
        w.len(fl.words);
        match fl.mode {
            Mode::Typed => w.u8(0),
            Mode::Together => w.u8(1),
            Mode::Dynamic(why) => {
                w.u8(2);
                w.u8(REASONS.iter().position(|r| *r == why)? as u8);
            }
        }
        w.len(fl.callees.len());
        for &c in fl.callees.iter() {
            w.uint(c.into());
        }
        let bytes = keep::encode_tir(t)?;
        w.len(bytes.len());
        blobs.buf.extend_from_slice(&bytes);
        // The registers at a multiple of 4 from the start of the blobs,
        // which starts at a multiple of 8 in the binary ([`read_slots`]);
        // with `pack`, apart from the TIR, which is packed, and short
        // ([`compact_slot_bytes`]): a run on machine code reads those of
        // the flows it enters and of those that call the kernel.
        let regs = match pack {
            true => compact_slot_bytes(&fl.slots),
            false => slot_bytes(&fl.slots, blobs.buf.len()),
        };
        w.len(regs.len());
        if !pack {
            blobs.buf.extend_from_slice(&regs);
        }
        let mut apart = Writer::default();
        let mut slow = kernel.get(k).cloned().unwrap_or_default();
        slow.sort_unstable();
        slow.dedup();
        keep::encode_apart(&mut apart, t, &ops::zeroed(t, &fl.slots), &slow);
        w.len(apart.buf.len());
        match pack {
            true => {
                hot.buf.extend_from_slice(&apart.buf);
                hot.buf.extend_from_slice(&regs);
            }
            false => blobs.buf.extend_from_slice(&apart.buf),
        }
    }
    for (t, s) in prog.schemas.iter().enumerate() {
        if s.is_some() {
            schemas.push(t as u32);
        }
    }
    w.len(schemas.len());
    for t in schemas {
        w.uint(t.into());
    }
    w.len(hot.buf.len());
    w.buf.extend_from_slice(&hot.buf);
    // The TIR and registers packed, or at a multiple of 8 from the start
    // of the program, which is at one in the binary (`crate::selfhost`).
    w.bool(pack);
    let cold = match pack {
        true => crate::cache::pack::pack(&blobs.buf),
        false => blobs.buf,
    };
    pad_for(&mut w, cold.len(), 8);
    w.len(cold.len());
    w.buf.extend_from_slice(&cold);
    Some(w.buf)
}

/// What [`read`] reads of a program linked into prom, on a thread of its
/// own while the project it runs in is made ([`Ahead`]): the program, but
/// the shapes of the record types its inputs are given (`schemas`, which
/// the project's declarations give, [`Read::program`]), and for `native`
/// its machine code put in place.
pub(crate) struct Read {
    program: Program,
    schemas: Vec<u32>,
    #[cfg(prom_native)]
    pub(super) native: Option<Box<super::Native>>,
}

impl Read {
    /// The program, for the project of `rt`, whose declarations it names.
    pub(super) fn program(&mut self, rt: &Runtime) -> Option<Program> {
        let types = self.program.linked.clone()?;
        for &t in &self.schemas {
            *self.program.schemas.get_mut(t as usize)? =
                crate::typed::schema_of(rt, rt.p, types.get(), TypeId(t));
        }
        let prog = std::mem::replace(&mut self.program, empty_program());
        Some(prog)
    }
}

fn empty_program() -> Program {
    Program {
        layouts: Arc::new(Layouts::with_closed(&crate::types::Types::default(), &[])),
        flows: vec![],
        by_decl: DeclMap::default(),
        schemas: vec![],
        made_us: 0,
        kept: false,
        kept_sum: None,
        linked: None,
        crossings: Default::default(),
    }
}

/// The program linked into prom read on a thread of its own, started with
/// the process's first use of it ([`Ahead::start`]) and waited for when
/// the program is first needed ([`Ahead::take`]): handed over, not joined
/// (`crate::handoff`, spec/typed.md §6.51).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Ahead(std::sync::Mutex<Option<Threads>>);

/// What a thread of [`Ahead`] hands over.
#[cfg(not(target_arch = "wasm32"))]
type Given<T> = std::sync::Arc<crate::handoff::Handoff<std::thread::Result<Option<T>>>>;

#[cfg(not(target_arch = "wasm32"))]
impl Ahead {
    /// Starts reading `program` and, for `native`, putting the code that
    /// starts at `code` in place as `native` says.
    #[cfg_attr(not(prom_native), allow(unused_variables))]
    pub(crate) fn start(
        program: &'static [u8],
        native: &'static [u8],
        code: Option<&'static u8>,
    ) -> Ahead {
        // The program first: what the run waits for longest. Without a
        // thread, it is read when it is first needed.
        let program = crate::handoff::spawn("prom-linked", None, move || read(program));
        // The machine code is put in place on a thread of its own: it
        // needs nothing the program's.
        #[cfg(prom_native)]
        let native = code.and_then(|code| {
            crate::handoff::spawn("prom-linked-code", None, move || {
                super::tnative::linked::read(native, code).map(Box::new)
            })
        });
        Ahead(std::sync::Mutex::new(Some(Threads {
            program,
            #[cfg(prom_native)]
            native,
        })))
    }

    /// What the threads read; `None` when they read nothing or were waited
    /// for already.
    pub(crate) fn take(&self) -> Option<Read> {
        let threads = self.0.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        #[cfg_attr(not(prom_native), allow(unused_mut))]
        let mut read = threads.program?.take().ok().flatten()?;
        #[cfg(prom_native)]
        {
            read.native = threads.native.and_then(|t| t.take().ok().flatten());
        }
        Some(read)
    }
}

/// The threads of [`Ahead`], by what they hand over.
#[cfg(not(target_arch = "wasm32"))]
struct Threads {
    program: Option<Given<Read>>,
    #[cfg(prom_native)]
    native: Option<Given<Box<super::Native>>>,
}

/// The program [`write`] wrote: its types and layouts made, its flows' TIR
/// left to be read when needed. `None` when `bytes` are not one.
pub(crate) fn read(bytes: &'static [u8]) -> Option<Read> {
    let mut r = Reader::new(bytes);
    let n = r.len()?;
    let table = r.bytes(n)?;
    let nr = r.len()?;
    let mut records = Vec::with_capacity(nr);
    for _ in 0..nr {
        let (m, d) = (r.uint()? as usize, r.uint()? as usize);
        records.push(Record {
            at: (m, d),
            ty: TypeId(r.u32()?),
            fingerprint: r.uint()?,
        });
    }
    let layouts = Arc::new(Layouts::read(&mut r)?);
    let n_types = layouts.len();
    if records.iter().any(|r| r.ty.0 as usize >= n_types) || !records.is_sorted_by_key(|r| r.at) {
        return None;
    }
    let types = Arc::new(LinkedTypes {
        table,
        types: OnceLock::new(),
        records: records.into(),
    });
    let n = r.len()?;
    // Each flow's entry first, the lengths of its parts kept until they
    // are found after every entry; every flow's callees in one block.
    let mut entries = Vec::with_capacity(n);
    let mut all: Vec<u32> = vec![];
    for _ in 0..n {
        let (module, decl) = (r.uint()? as usize, r.uint()? as usize);
        let words = r.uint()? as usize;
        let mode = match r.u8()? {
            0 => Mode::Typed,
            1 => Mode::Together,
            2 => Mode::Dynamic(REASONS.get(usize::from(r.u8()?))?),
            _ => return None,
        };
        let nc = r.len()?;
        let at = all.len();
        for _ in 0..nc {
            all.push(r.u32()?);
        }
        let parts = [r.len()?, r.len()?, r.len()?];
        entries.push((module, decl, words, mode, (at, nc), parts));
    }
    let mut shaped = vec![];
    for _ in 0..r.len()? {
        let t = r.u32()?;
        if t as usize >= n_types {
            return None;
        }
        shaped.push(t);
    }
    let m = r.len()?;
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    let mut hot = Reader::new(r.bytes(m)?);
    let packed = r.bool()?;
    let pad = r.len()?;
    r.bytes(pad)?;
    let m = r.len()?;
    let bytes = r.bytes(m)?;
    if !r.at_end() {
        return None;
    }
    // Where each flow's TIR is among the bytes of every flow's: when they
    // are packed, unpacked only when one is needed, the lengths adding up
    // to theirs (checked then). Kept for the rest of the process, as the
    // bytes are: a program is read once (the selfhost programs', on first
    // use).
    #[cfg(not(target_arch = "wasm32"))]
    let packed_tir: Option<&'static Packed> = packed.then(|| {
        &*Box::leak(Box::new(Packed {
            bytes,
            unpacked: OnceLock::new(),
        }))
    });
    // A playground's program is never packed (`build`).
    #[cfg(target_arch = "wasm32")]
    if packed {
        return None;
    }
    let mut cold = Reader::new(bytes);
    #[cfg(not(target_arch = "wasm32"))]
    let mut off = 0usize;
    let all: Arc<[u32]> = all.into();
    let mut flows = Vec::with_capacity(n);
    let mut by_decl = DeclMap::with_capacity_and_hasher(n, Default::default());
    for (k, (module, decl, words, mode, (at, nc), [nt, nr, na])) in entries.into_iter().enumerate()
    {
        let callees = Piece::part(&all, at, nc);
        #[cfg_attr(target_arch = "wasm32", allow(unused_labels))]
        let (tir, regs, apart) = 'parts: {
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(p) = packed_tir {
                let tir = off..off.checked_add(nt)?;
                off = tir.end;
                let apart = hot.bytes(na)?;
                break 'parts (Part::Packed(p, tir), Regs::Short(hot.bytes(nr)?), apart);
            }
            let tir = Part::Here(cold.bytes(nt)?);
            let regs = Regs::Here(cold.bytes(nr)?);
            (tir, regs, cold.bytes(na)?)
        };
        let from = || Source {
            bytes: tir.clone(),
            regs: regs.clone(),
            module,
            decl,
            types: n_types,
            layouts: Arc::as_ptr(&layouts),
        };
        by_decl.insert((module, decl), k as u32);
        flows.push(Flow {
            tir: LazyTir {
                tir: OnceLock::new(),
                from: Some(from()),
            },
            slots: LazySlots {
                slots: OnceLock::new(),
                from: Some(from()),
            },
            apart: LazyApart {
                apart: OnceLock::new(),
                from: Some((apart, n_types)),
            },
            callees,
            code: OnceLock::new(),
            zero: OnceLock::new(),
            words,
            mode,
        });
    }
    if flows
        .iter()
        .any(|f| f.callees.iter().any(|&c| c as usize >= n))
    {
        return None;
    }
    // Every byte is some flow's (when packed, only what is not).
    if !hot.at_end() || (!packed && !cold.at_end()) {
        return None;
    }
    let schemas: Vec<Option<Schema>> = vec![None; n_types];
    Some(Read {
        program: Program {
            layouts,
            flows,
            by_decl,
            schemas,
            made_us: 0,
            kept: false,
            kept_sum: None,
            linked: Some(types),
            crossings: Default::default(),
        },
        schemas: shaped,
        #[cfg(prom_native)]
        native: None,
    })
}

/// What [`build`] makes of a project for `build.rs`: its typed program
/// ([`write`]), whether every flow runs typed, and, when asked for and
/// possible, what its machine code needs, the code and its alignment
/// (`tnative::linked::compile`); and why there is no code when there is
/// none.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Built {
    pub program: Vec<u8>,
    pub all_typed: bool,
    pub native: Option<(Vec<u8>, Vec<u8>, u64)>,
    pub no_code: Option<String>,
    /// How many flows it has, and how many the whole program has.
    pub flows: (usize, usize),
}

/// For `build.rs`: the typed program of project `p`, made as for any
/// project (the checker's types, lowering, ownership, verification), and
/// its machine code compiled for target `triple` with `features` when
/// `native` (see `tnative::linked::isa_for`). With `roots` (flows by
/// module and declaration), only those flows and the flows they run, at
/// any depth, are kept ([`reachable`], spec/typed.md §6.66). `None` when
/// the program is not one to keep (it asks), or a root is not one of its
/// flows.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn build(
    p: &Project,
    native: Option<(&str, &[&str])>,
    roots: Option<&[(usize, usize)]>,
) -> Option<Built> {
    struct NoAi;
    impl Ai for NoAi {
        fn ask(&self, _: &AskRequest) -> Result<Answer, Halt> {
            Err(Halt::Error("a program linked into prom never asks".into()))
        }
    }
    let mut rt = Runtime::new(p, &NoAi);
    rt.engine = Engine::Vm;
    let whole = rt.typed_program();
    let pruned;
    let prog = match roots {
        None => whole,
        Some(roots) => {
            pruned = pruned_program(&rt, whole, &reachable(whole, roots)?);
            &pruned
        }
    };
    let all_typed = prog.flows.iter().all(|f| f.mode == Mode::Typed);
    // The machine code first: which instructions it runs through the
    // kernel is written with the program.
    let (native, no_code) = match native {
        None => (None, Some("not asked for".to_string())),
        #[cfg(prom_native)]
        Some((triple, features)) => {
            let made = super::tnative::linked::isa_for(
                triple,
                features,
                super::tnative::linked::base_level(),
            )
            .and_then(|base| {
                let speed = super::tnative::linked::isa_for(triple, features, "speed")?;
                super::tnative::linked::compile(prog, &*base, &*speed)
            });
            match made {
                Ok(n) => (Some(n), None),
                Err(e) => (None, Some(e)),
            }
        }
        #[cfg(not(prom_native))]
        Some(_) => (None, Some("no code generator in this build".to_string())),
    };
    let (native, kernel) = match native {
        Some((tables, code, align, kernel)) => (Some((tables, code, align)), kernel),
        None => (None, vec![]),
    };
    // Packed when every flow has machine code (spec/typed.md §6.67): the
    // TIR is then needed only off the usual paths. The typed VM needs it
    // for every flow it runs.
    let program = write(&rt, prog, &kernel, native.is_some())?;
    Some(Built {
        program,
        all_typed,
        native,
        no_code,
        flows: (prog.flows.len(), whole.flows.len()),
    })
}

/// Which flows of `prog` the flows at `roots` (by module and declaration)
/// run, at any depth, themselves included: by the flow each call runs
/// ([`Flow::callees`]), the only way one flow runs another. `None` when a
/// root is not a flow of `prog`.
#[cfg(not(target_arch = "wasm32"))]
fn reachable(prog: &Program, roots: &[(usize, usize)]) -> Option<Vec<bool>> {
    let mut keep = vec![false; prog.flows.len()];
    let mut todo = roots
        .iter()
        .map(|r| prog.by_decl.get(r).copied())
        .collect::<Option<Vec<u32>>>()?;
    while let Some(k) = todo.pop() {
        if !std::mem::replace(&mut keep[k as usize], true) {
            todo.extend(prog.flows[k as usize].callees.iter().copied());
        }
    }
    Some(keep)
}

/// `prog` with only the flows `keep` says, in their order, each made
/// ready again as for any program: every flow a kept flow runs is kept
/// ([`reachable`]), so each call still finds its flow. The types and the
/// layouts are the whole program's.
#[cfg(not(target_arch = "wasm32"))]
fn pruned_program(rt: &Runtime, prog: &Program, keep: &[bool]) -> Program {
    let kept = || prog.flows.iter().zip(keep).filter(|(_, k)| **k);
    let tirs = kept().map(|(f, _)| (*f.tir).clone()).collect();
    let modes = kept().map(|(f, _)| f.mode).collect();
    rt.program_of(prog.types(rt), prog.layouts.clone(), tirs, &[], Some(modes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selfhost::linking::{PLAYGROUND_ROOTS, roots_in};

    /// The typed program linked with the playground's roots (spec/typed.md
    /// §6.66) has those flows and every flow they run, and fewer than the
    /// whole program: read back as the playground reads it, each call of
    /// each flow it has finds its flow in it, and every flow runs typed.
    #[test]
    fn a_program_linked_with_roots_has_what_they_run() {
        let p = crate::selfhost::whole();
        let roots = roots_in(p, PLAYGROUND_ROOTS).expect("the playground's roots");
        let built = build(p, None, Some(&roots)).expect("a program");
        let (kept, of) = built.flows;
        assert!(0 < kept && kept < of, "{kept} of {of}");
        assert!(built.all_typed);
        let mut read = read(Box::leak(built.program.into_boxed_slice())).expect("read back");
        let prog = std::mem::replace(&mut read.program, empty_program());
        assert_eq!(prog.flows.len(), kept);
        for r in &roots {
            assert!(prog.by_decl.contains_key(r), "{r:?}");
        }
        for fl in &prog.flows {
            for (c, &g) in fl.tir.calls.iter().zip(fl.callees.iter()) {
                let callee = &prog.flows[g as usize].tir;
                assert_eq!((callee.module, callee.decl), (c.module, c.decl));
            }
        }
        // Without roots, every flow; a root that is not a flow is refused.
        assert_eq!(build(p, None, None).expect("a program").flows, (of, of));
        assert!(roots_in(p, &[("/lexer", "no_such_flow")]).is_err());
        assert!(roots_in(p, &[("/no_such_module", "tokens_of")]).is_err());
    }
}
