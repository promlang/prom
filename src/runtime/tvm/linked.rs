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
#[cfg(not(target_arch = "wasm32"))]
use crate::cache::bytes::{Reader, Writer};
#[cfg(not(target_arch = "wasm32"))]
use crate::runtime::tir::keep;
use std::ops::{Deref, DerefMut};
use std::sync::OnceLock;

/// Where a flow's TIR is read from, the first time it is needed: its
/// bytes in the binary, the declaration it is, and the program's types
/// and layouts (owned by the [`Program`] the flow is part of, which
/// outlives it). Nothing is linked into the WebAssembly playground.
#[cfg(not(target_arch = "wasm32"))]
struct Source {
    bytes: &'static [u8],
    module: usize,
    decl: usize,
    types: *const crate::types::Types,
    layouts: *const Layouts,
}

/// A flow's TIR: made with the flow, or read from the binary the first
/// time it is needed ([`Source`]).
pub(crate) struct LazyTir {
    tir: OnceLock<Tir>,
    #[cfg(not(target_arch = "wasm32"))]
    from: Option<Source>,
}

impl LazyTir {
    pub(crate) fn ready(tir: Tir) -> LazyTir {
        LazyTir {
            tir: OnceLock::from(tir),
            #[cfg(not(target_arch = "wasm32"))]
            from: None,
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn read(&self) -> &Tir {
        unreachable!("every TIR is made in WebAssembly")
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cold]
    #[inline(never)]
    fn read(&self) -> &Tir {
        self.tir.get_or_init(|| {
            let f = self.from.as_ref().expect("a TIR made or linked");
            // SAFETY: the program's own types, which outlive its flows.
            let types = unsafe { &*f.types };
            keep::decode_tir(types, f.module, f.decl, f.bytes)
                .expect("the TIR linked into prom is whole")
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
/// registers of its TIR are read).
pub(crate) struct LazySlots {
    slots: OnceLock<Box<[Slot]>>,
    #[cfg(not(target_arch = "wasm32"))]
    from: Option<Source>,
}

impl LazySlots {
    pub(crate) fn ready(slots: Box<[Slot]>) -> LazySlots {
        LazySlots {
            slots: OnceLock::from(slots),
            #[cfg(not(target_arch = "wasm32"))]
            from: None,
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn read(&self) -> &[Slot] {
        unreachable!("every flow's registers are made in WebAssembly")
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cold]
    #[inline(never)]
    fn read(&self) -> &[Slot] {
        self.slots.get_or_init(|| {
            let f = self.from.as_ref().expect("slots made or linked");
            // SAFETY: the program's own layouts, which outlive its flows.
            let layouts = unsafe { &*f.layouts };
            keep::decode_regs(f.bytes)
                .expect("the TIR linked into prom is whole")
                .into_iter()
                .map(|(ty, at)| Slot {
                    at,
                    size: layouts.get(ty).size as u32,
                    ty,
                })
                .collect()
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
        self.slots.get_mut().expect("read just now")
    }
}

/// [`Mode::Dynamic`]'s reasons, by their number in the bytes.
#[cfg(not(target_arch = "wasm32"))]
const REASONS: [&str; 4] = [UNSOUND, NEVER_FITS, RUNS_UNSOUND, SAME_NAMES];

/// The bytes of program `prog` of the project of `rt` (made in this
/// process, every flow's TIR at hand): see the module. `None` for a
/// program that is not kept so (one that asks).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn write(rt: &Runtime, prog: &Program) -> Option<Vec<u8>> {
    let mut w = Writer::default();
    keep::encode_types(&mut w, prog.types(rt), prog.layouts.closed());
    w.len(prog.flows.len());
    let mut schemas: Vec<u32> = vec![];
    for fl in &prog.flows {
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
        w.buf.extend_from_slice(&bytes);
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
    Some(w.buf)
}

/// What [`read`] reads of a program linked into prom, on a thread of its
/// own while the project it runs in is made ([`Ahead`]): the program, but
/// the shapes of the record types its inputs are given (`schemas`, which
/// the project's declarations give, [`Read::program`]), and for `native`
/// its machine code put in place.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Read {
    program: Program,
    schemas: Vec<u32>,
    #[cfg(prom_native)]
    pub(super) native: Option<Box<super::Native>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Read {
    /// The program, for the project of `rt`, whose declarations it names.
    pub(super) fn program(&mut self, rt: &Runtime) -> Option<Program> {
        let types = self.program.linked.clone()?;
        for &t in &self.schemas {
            *self.program.schemas.get_mut(t as usize)? =
                crate::typed::schema_of(rt, rt.p, &types, TypeId(t));
        }
        let prog = std::mem::replace(&mut self.program, empty_program());
        Some(prog)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn empty_program() -> Program {
    Program {
        layouts: Arc::new(Layouts::with_closed(&crate::types::Types::default(), &[])),
        flows: vec![],
        by_decl: HashMap::new(),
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
/// the program is first needed ([`Ahead::take`]).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Ahead(std::sync::Mutex<Option<Threads>>);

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
        // The machine code is put in place on a thread of its own: it
        // needs nothing the program's.
        #[cfg(prom_native)]
        let native = code
            .filter(|_| crate::runtime::Engine::default_engine() == crate::runtime::Engine::Native)
            .and_then(|code| {
                std::thread::Builder::new()
                    .name("prom-linked-code".into())
                    .spawn(move || super::tnative::linked::read(native, code).map(Box::new))
                    .ok()
            });
        // Without a thread, it is read when it is first needed.
        let program = std::thread::Builder::new()
            .name("prom-linked".into())
            .spawn(move || read(program))
            .ok();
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
        let mut read = threads.program?.join().ok().flatten()?;
        #[cfg(prom_native)]
        {
            read.native = threads.native.and_then(|t| t.join().ok().flatten());
        }
        Some(read)
    }
}

/// The threads of [`Ahead`].
#[cfg(not(target_arch = "wasm32"))]
struct Threads {
    program: Option<std::thread::JoinHandle<Option<Read>>>,
    #[cfg(prom_native)]
    native: Option<std::thread::JoinHandle<Option<Box<super::Native>>>>,
}

/// The program [`write`] wrote: its types and layouts made, its flows' TIR
/// left to be read when needed. `None` when `bytes` are not one.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read(bytes: &'static [u8]) -> Option<Read> {
    let mut r = Reader::new(bytes);
    let (types, closed) = keep::read_types(&mut r)?;
    let layouts = Arc::new(Layouts::with_closed(&types, &closed));
    let types = Arc::new(types);
    let n = r.len()?;
    let mut flows = Vec::with_capacity(n);
    let mut by_decl = HashMap::with_capacity(n);
    for k in 0..n {
        let (module, decl) = (r.uint()? as usize, r.uint()? as usize);
        let words = r.uint()? as usize;
        let mode = match r.u8()? {
            0 => Mode::Typed,
            1 => Mode::Together,
            2 => Mode::Dynamic(REASONS.get(usize::from(r.u8()?))?),
            _ => return None,
        };
        let nc = r.len()?;
        let mut callees = Vec::with_capacity(nc.min(1 << 12));
        for _ in 0..nc {
            callees.push(r.u32()?);
        }
        let m = r.len()?;
        let tir = r.bytes(m)?;
        let from = || Source {
            bytes: tir,
            module,
            decl,
            types: Arc::as_ptr(&types),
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
            callees: callees.into(),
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
    let schemas: Vec<Option<Schema>> = vec![None; types.len()];
    let mut shaped = vec![];
    for _ in 0..r.len()? {
        let t = r.u32()?;
        if t as usize >= types.len() {
            return None;
        }
        shaped.push(t);
    }
    if !r.at_end() {
        return None;
    }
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
}

/// For `build.rs`: the typed program of project `p`, made as for any
/// project (the checker's types, lowering, ownership, verification), and
/// its machine code compiled for target `triple` with `features` when
/// `native` (see `tnative::linked::isa_for`). `None` when the program is
/// not one to keep (it asks).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn build(p: &Project, native: Option<(&str, &[&str])>) -> Option<Built> {
    struct NoAi;
    impl Ai for NoAi {
        fn ask(&self, _: &AskRequest) -> Result<Answer, Halt> {
            Err(Halt::Error("a program linked into prom never asks".into()))
        }
    }
    let mut rt = Runtime::new(p, &NoAi);
    rt.engine = Engine::Vm;
    let prog = rt.typed_program();
    let program = write(&rt, prog)?;
    let all_typed = prog.flows.iter().all(|f| f.mode == Mode::Typed);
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
    Some(Built {
        program,
        all_typed,
        native,
        no_code,
    })
}
