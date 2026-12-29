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
//! kernel. A native `prom`'s program is in parts ([`Linking::Tools`]): the
//! flows a check runs, read with the program, then those only the tools
//! written in prom run, each part read the first time one of its flows is
//! needed ([`Tail`], spec/typed.md §6.70), so that a command pays at its
//! start only for the flows it may run.
//!
//! Every part read later is read whole, once ([`OnceLock`]); a part that
//! is not whole then stops the process, as a damaged binary would.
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
/// have, its size that type's; `None` when the bytes are not such. Read
/// whenever a run enters a flow or the kernel reads its frame for the
/// first time: in a loop of its own, the usual number one byte.
#[cfg(not(target_arch = "wasm32"))]
fn read_compact_slots(bytes: &[u8], layouts: &Layouts) -> Option<Slots> {
    /// The number (LEB128) at `*at` in `b`, which it moves past it.
    #[inline(always)]
    fn uint(b: &[u8], at: &mut usize) -> Option<u32> {
        let first = *b.get(*at)?;
        *at += 1;
        if first < 0x80 {
            return Some(first.into());
        }
        let mut n = u64::from(first & 0x7f);
        for shift in (7..35).step_by(7) {
            let x = *b.get(*at)?;
            *at += 1;
            n |= u64::from(x & 0x7f) << shift;
            if x < 0x80 {
                return u32::try_from(n).ok();
            }
        }
        None
    }
    let mut at = 0;
    let n = uint(bytes, &mut at)? as usize;
    // At least two bytes a register.
    if n > bytes.len() / 2 {
        return None;
    }
    let sizes = layouts.len();
    let mut made = Vec::with_capacity(n);
    for _ in 0..n {
        let off = uint(bytes, &mut at)?;
        let ty = uint(bytes, &mut at)?;
        if ty as usize >= sizes {
            return None;
        }
        let size = u32::try_from(layouts.get(TypeId(ty)).size).ok()?;
        made.push(Slot {
            at: off,
            size,
            ty: TypeId(ty),
        });
    }
    (at == bytes.len()).then(|| Slots::Made(made.into()))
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
///
/// `parts` says how many flows each part has, in order (their sum is how
/// many flows `prog` has): the first is read with the program, each other
/// the first time one of its flows is needed ([`Tail`], spec/typed.md
/// §6.70). A flow calls only flows of its own part, of the first, or of a
/// part read when it is needed.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn write(
    rt: &Runtime,
    prog: &Program,
    kernel: &[Vec<u32>],
    pack: bool,
    parts: &[usize],
) -> Option<Vec<u8>> {
    let n = prog.flows.len();
    if parts.iter().sum::<usize>() != n || parts.is_empty() {
        return None;
    }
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
    w.len(n);
    // Each flow by its module and declaration, sorted, in words of a
    // fixed size, when some flows are read later: looked up where they are
    // ([`flow_at`]), so that one not read yet is found, and nothing is made
    // of them when the program is read. A program of one part (the
    // playground's) has none: made of the flows when they are read.
    let mut at: Vec<(u32, u32, u32)> = Vec::with_capacity(n);
    for (k, fl) in prog.flows.iter().enumerate().filter(|_| parts.len() > 1) {
        let t = &*fl.tir;
        at.push((
            u32::try_from(t.module).ok()?,
            u32::try_from(t.decl).ok()?,
            k as u32,
        ));
    }
    at.sort_unstable();
    w.len(at.len() * BY_DECL_BYTES);
    for (m, d, k) in at {
        for word in [m, d, k] {
            w.buf.extend_from_slice(&word.to_le_bytes());
        }
    }
    // Each part: how many flows, where what they keep apart and their TIR
    // start (in `hot` and `cold` below), and each flow's entry; then each
    // flow's TIR, registers and what is kept apart from its TIR, after
    // every entry: reading the entries touches only their pages of the
    // binary (spec/typed.md §6.52). With `pack`, what is kept apart and
    // the registers first, then the TIR of every flow, packed (§6.67).
    let mut hot = Writer::default();
    let mut blobs = Writer::default();
    w.len(parts.len());
    let mut schemas: Vec<u32> = vec![];
    let mut k = 0;
    // Where the part's TIR starts: among the TIR of every flow, packed, or
    // among the bytes of `blobs`.
    let mut tir_at = 0;
    for &count in parts {
        let mut e = Writer::default();
        let (hot_at, cold_at) = (hot.buf.len(), if pack { tir_at } else { blobs.buf.len() });
        for fl in &prog.flows.head[k..k + count] {
            let t = &*fl.tir;
            e.len(t.module);
            e.len(t.decl);
            e.len(fl.words);
            match fl.mode {
                Mode::Typed => e.u8(0),
                Mode::Together => e.u8(1),
                Mode::Dynamic(why) => {
                    e.u8(2);
                    e.u8(REASONS.iter().position(|r| *r == why)? as u8);
                }
            }
            e.len(fl.callees.len());
            for &c in fl.callees.iter() {
                e.uint(c.into());
            }
            let bytes = keep::encode_tir(t)?;
            e.len(bytes.len());
            tir_at += bytes.len();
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
            e.len(regs.len());
            if !pack {
                blobs.buf.extend_from_slice(&regs);
            }
            let mut apart = Writer::default();
            let mut slow = kernel.get(k).cloned().unwrap_or_default();
            slow.sort_unstable();
            slow.dedup();
            keep::encode_apart(&mut apart, t, &ops::zeroed(t, &fl.slots), &slow);
            e.len(apart.buf.len());
            match pack {
                true => {
                    hot.buf.extend_from_slice(&apart.buf);
                    hot.buf.extend_from_slice(&regs);
                }
                false => blobs.buf.extend_from_slice(&apart.buf),
            }
            k += 1;
        }
        w.len(count);
        w.len(hot_at);
        w.len(cold_at);
        w.len(e.buf.len());
        w.buf.extend_from_slice(&e.buf);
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

/// The size of a flow's place in the table [`write`] writes of the flows
/// by module and declaration: its module, its declaration and its number,
/// each a `u32`, little-endian.
const BY_DECL_BYTES: usize = 12;

/// The number of the flow that is declaration `decl` of module `m` in
/// `table`, the flows by module and declaration [`write`] wrote (sorted).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn flow_at(table: &[u8], m: usize, decl: usize) -> Option<u32> {
    let word = |at: usize, i: usize| {
        let b = &table[at * BY_DECL_BYTES + 4 * i..][..4];
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize
    };
    let n = table.len() / BY_DECL_BYTES;
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = (lo + hi) / 2;
        match (word(mid, 0), word(mid, 1)).cmp(&(m, decl)) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => return Some(word(mid, 2) as u32),
        }
    }
    None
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
        flows: Flows::made(vec![]),
        by_decl: ByDecl::Made(DeclMap::default()),
        schemas: vec![],
        made_us: 0,
        kept: false,
        kept_sum: None,
        linked: None,
        crossings: Default::default(),
        dynamic: false,
        dyn_parts: OnceLock::new(),
        carried: false,
        signed: None,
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

/// The program [`write`] wrote: its types and layouts made, the flows of
/// its first part made, their TIR left to be read when needed, and the
/// other parts left to be read when one of their flows is ([`Tail`]).
/// `None` when `bytes` are not one.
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
    let m = r.len()?;
    let by_decl = r.bytes(m)?;
    if !by_decl.is_empty() && by_decl.len() != n.checked_mul(BY_DECL_BYTES)? {
        return None;
    }
    // Each part: how many flows, where they start in `hot` and `cold`,
    // and their entries. The browser playground's program has one part
    // (`build`).
    let count = r.len()?;
    let mut head = TailPart::read(&mut r, 0)?;
    #[cfg(target_arch = "wasm32")]
    if count != 1 {
        return None;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let mut parts: Vec<TailPart> = Vec::with_capacity(count.saturating_sub(1));
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut first = head.count;
        for _ in 1..count {
            let p = TailPart::read(&mut r, first)?;
            first = first.checked_add(p.count)?;
            parts.push(p);
        }
        if first != n {
            return None;
        }
    }
    #[cfg(target_arch = "wasm32")]
    if head.count != n {
        return None;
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
    let hot = r.bytes(m)?;
    let packed = r.bool()?;
    let pad = r.len()?;
    r.bytes(pad)?;
    let m = r.len()?;
    let cold = r.bytes(m)?;
    if !r.at_end() {
        return None;
    }
    // Where each flow's TIR is among the bytes of every flow's: when they
    // are packed, unpacked only when one is needed, the lengths adding up
    // to theirs (checked then). Kept for the rest of the process, as the
    // bytes are: a program is read once (the selfhost programs', on first
    // use).
    #[cfg(not(target_arch = "wasm32"))]
    let packed: Option<&'static Packed> = packed.then(|| {
        &*Box::leak(Box::new(Packed {
            bytes: cold,
            unpacked: OnceLock::new(),
        }))
    });
    // A playground's program is never packed (`build`).
    #[cfg(target_arch = "wasm32")]
    if packed {
        return None;
    }
    #[cfg(target_arch = "wasm32")]
    let packed: Option<()> = None;
    // Each part ends where the next starts; the last, at the end (of the
    // TIR unpacked: its length is known only once it is).
    let last = (
        hot.len(),
        if packed.is_some() {
            usize::MAX
        } else {
            cold.len()
        },
    );
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut end = last;
        for p in parts.iter_mut().rev() {
            p.ends(end);
            end = (p.hot.start, p.cold.start);
        }
        head.ends(end);
    }
    #[cfg(target_arch = "wasm32")]
    head.ends(last);
    let bytes = Bytes {
        len: n,
        hot,
        cold,
        #[cfg(not(target_arch = "wasm32"))]
        packed,
        n_types,
        layouts: Arc::as_ptr(&layouts),
    };
    // Each flow by its declaration: in a table of the binary when some
    // are read later; else made of those read now.
    let room = if by_decl.is_empty() { head.count } else { 0 };
    let mut made = DeclMap::with_capacity_and_hasher(room, Default::default());
    let flows = bytes.read_part(&head, by_decl.is_empty().then_some(&mut made))?;
    let by_decl = match by_decl.is_empty() {
        true => ByDecl::Made(made),
        #[cfg(not(target_arch = "wasm32"))]
        false => ByDecl::Linked(by_decl),
        #[cfg(target_arch = "wasm32")]
        false => return None,
    };
    #[cfg(target_arch = "wasm32")]
    let flows = Flows::made(flows);
    #[cfg(not(target_arch = "wasm32"))]
    let flows = {
        let tail = (!parts.is_empty()).then(|| {
            Box::new(Tail {
                bytes,
                parts: parts.into(),
            })
        });
        Flows::linked(flows, tail)
    };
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
            dynamic: false,
            dyn_parts: OnceLock::new(),
            carried: false,
            signed: None,
        },
        schemas: shaped,
        #[cfg(prom_native)]
        native: None,
    })
}

/// Where the flows of a program linked into prom are, for reading them
/// a part at a time ([`Bytes::read_part`]).
struct Bytes {
    /// How many flows the program has.
    len: usize,
    /// What every flow keeps apart from its TIR and (packed) its registers.
    hot: &'static [u8],
    /// The TIR of every flow, packed ([`Bytes::packed`]), or each flow's
    /// TIR, registers and what is kept apart, one flow after another.
    cold: &'static [u8],
    #[cfg(not(target_arch = "wasm32"))]
    packed: Option<&'static Packed>,
    n_types: usize,
    /// The program's own layouts, which outlive its flows (as
    /// [`Source::layouts`]).
    layouts: *const Layouts,
}

/// A part of a program linked into prom ([`Tail`]).
struct TailPart {
    /// The number of its first flow, and how many it has.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    first: usize,
    count: usize,
    /// Each flow's entry, in turn.
    entries: &'static [u8],
    /// Where its flows' bytes are in [`Bytes::hot`] and [`Bytes::cold`]
    /// (in the TIR unpacked, when packed: up to `usize::MAX` for the
    /// last).
    hot: std::ops::Range<usize>,
    cold: std::ops::Range<usize>,
    /// Its flows, once read (the first part's are the program's own).
    #[cfg(not(target_arch = "wasm32"))]
    flows: OnceLock<Box<[Flow]>>,
}

impl TailPart {
    /// The part whose first flow is `first`, as [`write`] wrote it at `r`;
    /// where its flows' bytes end is set later ([`TailPart::ends`]).
    fn read(r: &mut Reader<'static>, first: usize) -> Option<TailPart> {
        let count = r.len()?;
        let hot = usize::try_from(r.uint()?).ok()?;
        let cold = usize::try_from(r.uint()?).ok()?;
        let m = r.len()?;
        Some(TailPart {
            first,
            count,
            entries: r.bytes(m)?,
            hot: hot..0,
            cold: cold..0,
            #[cfg(not(target_arch = "wasm32"))]
            flows: OnceLock::new(),
        })
    }

    /// Its flows' bytes end at `(hot, cold)`, where the next part's start
    /// (a part that would end before it starts is refused when it is read:
    /// [`Bytes::read_part`]).
    fn ends(&mut self, (hot, cold): (usize, usize)) {
        (self.hot.end, self.cold.end) = (hot, cold);
    }
}

/// The flows of a program linked into prom past its first part, each part
/// read the first time one of its flows is needed ([`Tail::flow`],
/// spec/typed.md §6.70): those of a tool written in prom (`prom fmt`, `prom
/// lsp`'s answers, `--estimate`), which a check never runs. Read on any
/// thread that first needs them, once ([`OnceLock`]). Never in the browser
/// playground, whose program has one part.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Tail {
    bytes: Bytes,
    /// In the order of their flows, each after the one before.
    parts: Box<[TailPart]>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Tail {
    /// How many flows the program has, read or not.
    pub(crate) fn len(&self) -> usize {
        self.bytes.len
    }

    /// Flow `k`, its part read now if it was not: `None` when it is one of
    /// the first part's (or past the last). The parts are few: looked for
    /// from the last.
    #[inline]
    pub(crate) fn flow(&self, k: usize) -> Option<&Flow> {
        let p = self.parts.iter().rev().find(|p| p.first <= k)?;
        let flows = match p.flows.get() {
            Some(flows) => flows,
            None => self.read(p),
        };
        flows.get(k - p.first)
    }

    /// The flows of part `p`, read now if no other thread did.
    #[cold]
    #[inline(never)]
    fn read<'t>(&'t self, p: &'t TailPart) -> &'t [Flow] {
        p.flows.get_or_init(|| {
            let started = std::time::Instant::now();
            let flows = self
                .bytes
                .read_part(p, None)
                .expect("the program linked into prom is whole");
            if std::env::var_os("PROM_TYPED_STATS").is_some() {
                eprintln!(
                    "typed: {} more flows linked into prom, read in {} us",
                    flows.len(),
                    started.elapsed().as_micros()
                );
            }
            flows.into()
        })
    }

    /// The number of the flow at address `at`, of a part read.
    pub(crate) fn index_of(&self, at: usize) -> Option<usize> {
        self.parts.iter().find_map(|p| {
            let r = p.flows.get()?.as_ptr_range();
            (r.start.addr()..r.end.addr())
                .contains(&at)
                .then(|| p.first + (at - r.start.addr()) / std::mem::size_of::<Flow>())
        })
    }
}

impl Bytes {
    /// The flows of part `p`, each put in `by_decl` when given; `None`
    /// when its bytes are not theirs.
    fn read_part(&self, p: &TailPart, mut by_decl: Option<&mut DeclMap>) -> Option<Vec<Flow>> {
        let mut r = Reader::new(p.entries);
        // Each flow's entry first, the lengths of its parts kept until
        // they are found after every entry; every flow's callees in one
        // block.
        let mut entries = Vec::with_capacity(p.count);
        let mut all: Vec<u32> = vec![];
        for _ in 0..p.count {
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
                let c = r.u32()?;
                if c as usize >= self.len {
                    return None;
                }
                all.push(c);
            }
            // Lengths in other bytes than these.
            let mut len = || usize::try_from(r.uint()?).ok();
            let parts = [len()?, len()?, len()?];
            entries.push((module, decl, words, mode, (at, nc), parts));
        }
        if !r.at_end() {
            return None;
        }
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut hot = Reader::new(self.hot.get(p.hot.clone())?);
        #[cfg(not(target_arch = "wasm32"))]
        let packed = self.packed;
        #[cfg(target_arch = "wasm32")]
        let packed: Option<()> = None;
        let mut cold = Reader::new(match packed {
            Some(_) => &[],
            None => self.cold.get(p.cold.clone())?,
        });
        #[cfg(not(target_arch = "wasm32"))]
        let mut off = p.cold.start;
        let all: Arc<[u32]> = all.into();
        let mut flows = Vec::with_capacity(p.count);
        for (module, decl, words, mode, (at, nc), [nt, nr, na]) in entries {
            let callees = Piece::part(&all, at, nc);
            #[cfg_attr(target_arch = "wasm32", allow(unused_labels))]
            let (tir, regs, apart) = 'parts: {
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(packed) = packed {
                    let tir = off..off.checked_add(nt)?;
                    off = tir.end;
                    let apart = hot.bytes(na)?;
                    break 'parts (
                        Part::Packed(packed, tir),
                        Regs::Short(hot.bytes(nr)?),
                        apart,
                    );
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
                types: self.n_types,
                layouts: self.layouts,
            };
            if let Some(m) = by_decl.as_deref_mut() {
                m.insert((module, decl), (p.first + flows.len()) as u32);
            }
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
                    from: Some((apart, self.n_types)),
                },
                callees,
                code: OnceLock::new(),
                zero: OnceLock::new(),
                words,
                mode,
            });
        }
        // Every byte is some flow's (when packed, only what is not; the
        // TIR's lengths up to the next part's).
        #[cfg(not(target_arch = "wasm32"))]
        if packed.is_some() && p.cold.end != usize::MAX && off != p.cold.end {
            return None;
        }
        if !hot.at_end() || (packed.is_none() && !cold.at_end()) {
            return None;
        }
        Some(flows)
    }
}

/// What [`build`] makes of a project for `build.rs`: its typed program
/// ([`write`]), whether every flow runs typed (with `together` or
/// without), and, when asked for and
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
    /// How many flows each part of it has ([`write`]).
    pub parts: Vec<usize>,
}

/// Which flows of a project's program [`build`] links, and how.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) enum Linking<'a> {
    /// Every flow, in one part, read with the program.
    #[cfg_attr(not(test), allow(dead_code))]
    Whole,
    /// Only the flows at these places (module and declaration) and the
    /// flows they run, at any depth ([`reachable`], spec/typed.md §6.66).
    Roots(&'a [(usize, usize)]),
    /// Every flow, the flows of these modules (the tools written in prom,
    /// by their numbers) and those only they run in parts of their own,
    /// read when one of their flows is first needed ([`parts`],
    /// spec/typed.md §6.70).
    Tools(&'a [usize]),
}

/// For `build.rs`: the typed program of project `p`, made as for any
/// project (the checker's types, lowering, ownership, verification), and
/// its machine code compiled for target `triple` with `features` when
/// `native` (see `tnative::linked::isa_for`), its flows as `linking`
/// says. `None` when the program is not one to keep (it asks), or a root
/// is not one of its flows.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn build(
    p: &Project,
    native: Option<(&str, &[&str])>,
    linking: Linking,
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
    let made;
    let (prog, sizes) = match linking {
        Linking::Whole => (whole, vec![whole.flows.len()]),
        Linking::Roots(roots) => {
            let keep = reachable(whole, roots)?;
            let order: Vec<usize> = (0..keep.len()).filter(|&k| keep[k]).collect();
            made = ordered_program(&rt, whole, &order);
            (&made, vec![order.len()])
        }
        Linking::Tools(tools) => {
            let (order, sizes) = parts(whole, tools);
            made = ordered_program(&rt, whole, &order);
            (&made, sizes)
        }
    };
    // A flow with `together` runs typed too (its branches on threads).
    let all_typed = prog
        .flows
        .iter()
        .all(|f| matches!(f.mode, Mode::Typed | Mode::Together));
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
                super::tnative::linked::compile(prog, &*base, &*speed, &sizes)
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
    let program = write(&rt, prog, &kernel, native.is_some(), &sizes)?;
    Some(Built {
        program,
        all_typed,
        native,
        no_code,
        flows: (prog.flows.len(), whole.flows.len()),
        parts: sizes,
    })
}

/// The flows of `prog` in the order [`Linking::Tools`] links them, and
/// how many each part has: first every flow the modules that are not
/// `tools` have and run, at any depth (all a check runs); then the others,
/// in a part for each set of tools that run them (a flow only `prom fmt`
/// runs in one part, one that both `prom fmt` and `prom lsp` run but no
/// check in another), the parts in the order of those sets (as numbers,
/// the first tool the lowest bit), each part's flows in their order in
/// `prog`. A flow runs only flows of its own part, of the first, or of a
/// part of more tools: whatever runs it runs them too.
#[cfg(not(target_arch = "wasm32"))]
fn parts(prog: &Program, tools: &[usize]) -> (Vec<usize>, Vec<usize>) {
    let module = |k: usize| prog.flows[k].tir.module;
    let n = prog.flows.len();
    let from = |starts: &dyn Fn(usize) -> bool| {
        let roots: Vec<usize> = (0..n).filter(|&k| starts(k)).collect();
        closure(prog, roots)
    };
    let core = from(&|k| !tools.contains(&module(k)));
    let by_tool: Vec<Vec<bool>> = tools.iter().map(|&t| from(&|k| module(k) == t)).collect();
    // For each flow that is not the first part's, the tools that run it.
    let mut sets: std::collections::BTreeMap<u64, Vec<usize>> = Default::default();
    let mut order: Vec<usize> = (0..n).filter(|&k| core[k]).collect();
    let mut sizes = vec![order.len()];
    for k in (0..n).filter(|&k| !core[k]) {
        let set = by_tool
            .iter()
            .enumerate()
            .filter(|(_, r)| r[k])
            .fold(0u64, |s, (i, _)| s | 1 << i);
        sets.entry(set).or_default().push(k);
    }
    for flows in sets.into_values() {
        sizes.push(flows.len());
        order.extend(flows);
    }
    (order, sizes)
}

/// Which flows of `prog` the flows numbered `todo` run, at any depth,
/// themselves included: by the flow each call runs ([`Flow::callees`]),
/// the only way one flow runs another.
#[cfg(not(target_arch = "wasm32"))]
fn closure(prog: &Program, mut todo: Vec<usize>) -> Vec<bool> {
    let mut keep = vec![false; prog.flows.len()];
    while let Some(k) = todo.pop() {
        if !std::mem::replace(&mut keep[k], true) {
            todo.extend(prog.flows[k].callees.iter().map(|&c| c as usize));
        }
    }
    keep
}

/// Which flows of `prog` the flows at `roots` (by module and declaration)
/// run, at any depth, themselves included ([`closure`]). `None` when a
/// root is not a flow of `prog`.
#[cfg(not(target_arch = "wasm32"))]
fn reachable(prog: &Program, roots: &[(usize, usize)]) -> Option<Vec<bool>> {
    let todo = roots
        .iter()
        .map(|&(m, d)| prog.by_decl.get(m, d).map(|k| k as usize))
        .collect::<Option<Vec<usize>>>()?;
    Some(closure(prog, todo))
}

/// The flows of `prog` numbered `order`, in that order, made ready again
/// as for any program: every flow a flow of `order` runs is in it
/// ([`reachable`], [`parts`]), so each call still finds its flow. The
/// types and the layouts are the whole program's.
#[cfg(not(target_arch = "wasm32"))]
fn ordered_program(rt: &Runtime, prog: &Program, order: &[usize]) -> Program {
    let tirs = order
        .iter()
        .map(|&k| (*prog.flows[k].tir).clone())
        .collect();
    let modes = order.iter().map(|&k| prog.flows[k].mode).collect();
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
        let built = build(p, None, Linking::Roots(&roots)).expect("a program");
        let (kept, of) = built.flows;
        assert!(0 < kept && kept < of, "{kept} of {of}");
        assert!(built.all_typed);
        let mut read = read(Box::leak(built.program.into_boxed_slice())).expect("read back");
        let prog = std::mem::replace(&mut read.program, empty_program());
        assert_eq!(prog.flows.len(), kept);
        for r in &roots {
            assert!(prog.by_decl.get(r.0, r.1).is_some(), "{r:?}");
        }
        for fl in &prog.flows {
            for (c, &g) in fl.tir.calls.iter().zip(fl.callees.iter()) {
                let callee = &prog.flows[g as usize].tir;
                assert_eq!((callee.module, callee.decl), (c.module, c.decl));
            }
        }
        // Without roots, every flow; a root that is not a flow is refused.
        assert_eq!(
            build(p, None, Linking::Whole).expect("a program").flows,
            (of, of)
        );
        assert!(roots_in(p, &[("/lexer", "no_such_flow")]).is_err());
        assert!(roots_in(p, &[("/no_such_module", "tokens_of")]).is_err());
    }

    /// The typed program linked into a native prom (spec/typed.md §6.70):
    /// first the flows a check runs (every flow of the modules that are
    /// not tools, and the flows they run), then the parts of the tools,
    /// each the flows of one set of tools; read back, only the first part
    /// is made, a part is made when one of its flows is asked for, each
    /// call finds its flow, and every flow is found by its declaration.
    #[test]
    fn a_program_linked_in_parts_reads_a_part_when_it_is_needed() {
        let p = crate::selfhost::whole();
        let tools: Vec<usize> = ["/fmt", "/lsp", "/estimate"]
            .iter()
            .map(|t| p.modules.iter().position(|m| m.rel == *t).expect("a tool"))
            .collect();
        let built = build(p, None, Linking::Tools(&tools)).expect("a program");
        let (kept, of) = built.flows;
        assert_eq!(kept, of);
        assert!(built.parts.len() > 1, "{:?}", built.parts);
        assert_eq!(built.parts.iter().sum::<usize>(), of);
        let mut read = read(Box::leak(built.program.into_boxed_slice())).expect("read back");
        let prog = std::mem::replace(&mut read.program, empty_program());
        assert_eq!(prog.flows.len(), of);
        let head = built.parts[0];
        assert_eq!(prog.flows.head.len(), head);
        let tail = prog.flows.tail.as_ref().expect("parts read later");
        assert!(tail.parts.iter().all(|p| p.flows.get().is_none()));
        // No flow of the first part is a tool's, or runs one of a later part.
        for k in 0..head {
            let fl = &prog.flows[k];
            assert!(!tools.contains(&fl.tir.module), "{}", fl.tir.name);
            assert!(fl.callees.iter().all(|&g| (g as usize) < head));
        }
        assert!(tail.parts.iter().all(|p| p.flows.get().is_none()));
        // A flow of the last part: its part is read, not the others.
        let last = prog.flows.len() - 1;
        let fl = &prog.flows[last];
        assert_eq!(prog.flows.index_of(fl), last);
        let (made, rest) = tail.parts.split_last().expect("a part");
        assert!(made.flows.get().is_some());
        assert!(rest.iter().all(|p| p.flows.get().is_none()));
        for (k, fl) in prog.flows.iter().enumerate() {
            assert_eq!(prog.flows.index_of(fl), k);
            let (m, d) = (fl.tir.module, fl.tir.decl);
            assert_eq!(prog.by_decl.get(m, d), Some(k as u32));
            for (c, &g) in fl.tir.calls.iter().zip(fl.callees.iter()) {
                let callee = &prog.flows[g as usize].tir;
                assert_eq!((callee.module, callee.decl), (c.module, c.decl));
                // Into the first part, its own, or a later one.
                let part = |k: usize| {
                    built
                        .parts
                        .iter()
                        .scan(0, |at, n| {
                            *at += n;
                            Some(*at)
                        })
                        .position(|end| k < end)
                };
                let (from, to) = (part(k), part(g as usize));
                assert!(to == Some(0) || to >= from, "{k} {g}");
            }
        }
        assert!(prog.by_decl.get(usize::MAX >> 33, 0).is_none());
    }

    /// The parts of a program linked into prom read from several threads
    /// at once, each asking for the flows in another order: each part is
    /// read once, and every thread finds the same flows (spec/typed.md
    /// §6.70).
    #[test]
    fn the_parts_of_a_program_are_read_once_from_many_threads() {
        let p = crate::selfhost::whole();
        let tools: Vec<usize> = ["/fmt", "/lsp", "/estimate"]
            .iter()
            .map(|t| p.modules.iter().position(|m| m.rel == *t).expect("a tool"))
            .collect();
        let built = build(p, None, Linking::Tools(&tools)).expect("a program");
        for round in 0..4 {
            let bytes: &'static [u8] = Box::leak(built.program.clone().into_boxed_slice());
            let mut read = read(bytes).expect("read back");
            let prog = std::mem::replace(&mut read.program, empty_program());
            let n = prog.flows.len();
            let seen: Vec<Vec<usize>> = std::thread::scope(|s| {
                let threads: Vec<_> = (0..8)
                    .map(|t| {
                        let prog = &prog;
                        s.spawn(move || {
                            let mut at = vec![0; n];
                            for i in 0..n {
                                // Each thread in an order of its own.
                                let k = match (t + round) % 3 {
                                    0 => i,
                                    1 => n - 1 - i,
                                    _ => (i * 7919 + t) % n,
                                };
                                let fl = &prog.flows[k];
                                assert_eq!(prog.flows.index_of(fl), k);
                                at[k] = (fl as *const Flow).addr();
                            }
                            at
                        })
                    })
                    .collect();
                threads.into_iter().map(|t| t.join().unwrap()).collect()
            });
            assert!(seen.windows(2).all(|w| w[0] == w[1]));
        }
    }
}
