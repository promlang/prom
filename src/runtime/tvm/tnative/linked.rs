//! The machine code of the selfhost programs, compiled when prom is built
//! and linked into it (spec/typed.md §6.50).
//!
//! `build.rs` compiles every flow of the program `tvm::linked` writes with
//! [`compile`], for the target prom is built for, and links the code into
//! `prom`'s text, each flow at the offset [`compile`] gave it (a
//! `global_asm!` that includes the bytes, `src/selfhost.rs`). The code
//! holds no address (spec/typed.md §6.2.1), so it runs where it is: the
//! kernel, the constants that hold pointers and the flows it runs are all
//! reached through the context and each flow's `Env`. What the `Env`s need
//! is written beside it ([`compile`]'s first bytes) and read by [`read`]:
//! how each flow is called, its constants that hold pointers (its pool)
//! and where its code is. Nothing is compiled, read from a cache or
//! verified when prom runs.

use super::*;
use crate::cache::bytes::{Reader, Writer};
use crate::runtime::tir::keep;

/// The level the flows without a loop are compiled at, as in a process
/// (`PROM_NATIVE_OPT`, read by the build script when it is set there).
pub(crate) fn base_level() -> &'static str {
    match super::opt_level() {
        "loops" => "none",
        level => level,
    }
}

/// The target the code linked into prom is compiled for: `triple`, with
/// the target features the Rust compiler builds prom with (`features`,
/// as `CARGO_CFG_TARGET_FEATURE` names them) and no other, whatever the
/// machine that builds it has; at Cranelift's level `level`.
pub(crate) fn isa_for(
    triple: &str,
    features: &[&str],
    level: &str,
) -> Result<OwnedTargetIsa, String> {
    let mut flags = settings::builder();
    for (k, v) in [
        ("opt_level", level),
        ("enable_verifier", "false"),
        ("is_pic", "false"),
        ("enable_probestack", "true"),
        ("probestack_strategy", "inline"),
    ] {
        flags.set(k, v).map_err(|e| e.to_string())?;
    }
    let mut isa = cranelift_codegen::isa::lookup_by_name(triple).map_err(|e| e.to_string())?;
    for f in features {
        // `sse4.1` is Cranelift's `has_sse41`; a feature Cranelift does
        // not know of is left out.
        let _ = isa.enable(&format!("has_{}", f.replace('.', "")));
    }
    isa.finish(settings::Flags::new(flags))
        .map_err(|e| e.to_string())
}

/// What [`compile`] makes: the tables [`read`] reads, the code, the
/// alignment it needs, and for each flow the places of the instructions
/// its code runs through the kernel (spec/typed.md §6.52).
pub(crate) type Compiled = (Vec<u8>, Vec<u8>, u64, Vec<Vec<u32>>, Vec<(String, u64)>);

/// For tests: the places of the instructions the machine code of each
/// flow of `prog` runs through the kernel, compiled for this machine as
/// `build.rs` compiles it ([`compile`]); none when it cannot be.
#[cfg(test)]
pub(crate) fn kernel_of(prog: &Program) -> Vec<Vec<u32>> {
    let Ok(host) = cranelift_native::builder().map(|b| b.triple().to_string()) else {
        return vec![];
    };
    let (Ok(base), Ok(speed)) = (
        isa_for(&host, &[], base_level()),
        isa_for(&host, &[], "speed"),
    ) else {
        return vec![];
    };
    compile(prog, &*base, &*speed, &[prog.flows.len()], &[])
        .map(|(_, _, _, kernel, _)| kernel)
        .unwrap_or_default()
}

/// For `build.rs`: the machine code of every flow of `prog` that runs
/// typed, compiled at the level each flow is compiled at in a process
/// ([`at_speed`]) for `base` (`none`) and `speed`, laid out one after the
/// other, each aligned as it asks: what [`read`] reads (how each flow is
/// called, its constants and where its code starts), in the parts the
/// program is written in (`parts`, how many flows each has: see
/// `tvm::linked::write`), and the code. An error when a flow that runs
/// typed cannot be compiled: the program is then not linked with its
/// code, and prom compiles it when it runs.
pub(crate) fn compile(
    prog: &Program,
    base: &dyn TargetIsa,
    speed: &dyn TargetIsa,
    parts: &[usize],
    exports: &[(String, usize)],
) -> Result<Compiled, String> {
    let l = &prog.layouts;
    // Each flow compiled on its own, on as many threads as the machine
    // has; laid out in order after.
    let n = prog.flows.len();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let made: Vec<OnceLock<Result<Machine, String>>> = (0..n).map(|_| OnceLock::new()).collect();
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                let mut cx = Context::new();
                let mut fctx = FunctionBuilderContext::new();
                loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    if k >= n {
                        break;
                    }
                    if compiles(&prog.flows[k]) {
                        let m = generate_at(base, Some(speed), prog, k, &mut cx, &mut fctx);
                        let _ = made[k].set(m);
                    }
                }
            });
        }
    });
    if parts.iter().sum::<usize>() != n || parts.is_empty() {
        return Err("parts that are not the program's flows".into());
    }
    let mut code: Vec<u8> = vec![];
    let mut align = CODE_ALIGN;
    let mut kernel = vec![vec![]; n];
    // Each part's flows' entries in a block of their own, read when the
    // part is ([`read`]).
    let mut blocks = vec![];
    let mut w = Writer::default();
    let mut entry = |w: &mut Writer, k: usize| -> Result<(), String> {
        let fl = &prog.flows[k];
        let (passes, arity) = codegen::passes(l, fl);
        w.uint(fl.words as u64);
        w.len(fl.callees.len());
        for &c in fl.callees.iter() {
            w.uint(c.into());
        }
        w.uint(arity as u64);
        w.bool(codegen::gives_word(l, fl));
        w.len(passes.len());
        for p in &passes {
            match *p {
                Pass::Word => w.u8(0),
                Pass::Words(n) => {
                    w.u8(1);
                    w.u8(n);
                }
                Pass::At => w.u8(2),
                Pass::Over(j) => {
                    w.u8(3);
                    w.uint(j.into());
                }
            }
        }
        // Only the constants in the pool: the code holds the others.
        let pooled: Vec<_> = fl
            .tir
            .consts
            .iter()
            .filter(|c| codegen::pooled(c))
            .cloned()
            .collect();
        keep::encode_konsts(w, &pooled).ok_or("a constant that is not kept")?;
        let Some(m) = made[k].get() else {
            w.u8(0);
            return Ok(());
        };
        let m = m
            .as_ref()
            .map_err(|e| format!("flow `{}`: {e}", fl.tir.name))?;
        let at = code.len().next_multiple_of(m.align as usize);
        code.resize(at, 0);
        code.extend_from_slice(&m.bytes);
        align = align.max(m.align);
        kernel[k] = m.slow.clone();
        w.u8(1);
        w.uint((at + m.entry) as u64);
        w.uint(m.inline as u64);
        w.uint(m.kernel as u64);
        Ok(())
    };
    let mut k = 0;
    for &count in parts {
        for _ in 0..count {
            entry(&mut w, k)?;
            k += 1;
        }
        blocks.push(std::mem::take(&mut w.buf));
    }
    // The exported flows (spec/system.md §14.3), after: functions C calls
    // by name, each at its offset in the code ([`super::bare`]). One that
    // kernel code cannot be is left out, and the Rust function it would
    // replace is used.
    let mut exported = vec![];
    for (symbol, k) in exports {
        let Ok((bytes, a)) = super::bare::compile(speed, prog, *k) else {
            continue;
        };
        let at = code.len().next_multiple_of(a as usize);
        code.resize(at, 0);
        code.extend_from_slice(&bytes);
        align = align.max(a);
        exported.push((symbol.clone(), at as u64));
    }
    let mut w = Writer::default();
    w.len(n);
    w.len(parts.len());
    for (&count, block) in parts.iter().zip(&blocks) {
        w.len(count);
        w.len(block.len());
        w.buf.extend_from_slice(block);
    }
    Ok((w.buf, code, align, kernel, exported))
}

/// The compiled program [`compile`] says in `bytes`, its code the code
/// linked into prom from `code` on: the code of every flow of the
/// program's first part in place before the first runs, the other parts'
/// when one of their flows is first needed ([`NativeTail`]). `None` when
/// `bytes` are not that (the program is then compiled as any other).
pub(in crate::runtime) fn read(bytes: &'static [u8], code: &'static u8) -> Option<Native> {
    let started = Instant::now();
    let mut r = Reader::new(bytes);
    let n = r.len()?;
    let mut parts = vec![];
    let mut first = 0usize;
    for _ in 0..r.len()? {
        let count = r.len()?;
        let m = r.len()?;
        parts.push((first, count, r.bytes(m)?));
        first = first.checked_add(count)?;
    }
    if first != n || parts.is_empty() || !r.at_end() {
        return None;
    }
    let base = code as *const u8;
    let (_, count, entries) = parts[0];
    // The first part's flows run only one another.
    let (head, counts) = read_part(entries, 0, count, n, base, &|_| None)?;
    let tail = (parts.len() > 1).then(|| {
        Box::new(NativeTail {
            len: n,
            base,
            parts: parts[1..]
                .iter()
                .map(|&(first, count, entries)| TailPart {
                    first,
                    count,
                    entries,
                    made: OnceLock::new(),
                })
                .collect(),
        })
    });
    let native = Native::new(head, tail);
    native.ready.store(true, Ordering::Release);
    note(counts, n, started);
    Some(native)
}

/// How many flows of a part [`read_part`] read have code, how many do
/// not, and how many instructions their code makes inline and through
/// the kernel.
type Counts = (usize, usize, usize, usize);

/// [`Counts`] of a part read, for `PROM_NATIVE_STATS` and
/// `PROM_TYPED_STATS`, the program having `n` flows.
fn note((compiled, interpreted, inline, kernel): Counts, n: usize, started: Instant) {
    super::super::super::native::note_typed(
        compiled,
        compiled,
        interpreted,
        &[],
        inline,
        kernel,
        started.elapsed(),
    );
    if std::env::var_os("PROM_TYPED_STATS").is_some() {
        eprintln!(
            "typed-native: {compiled} of {} flows compiled ({compiled} linked into prom) in {} us",
            compiled + interpreted,
            started.elapsed().as_micros()
        );
        let _ = n;
    }
}

/// The `Env`s of the `count` flows from flow `first` on of a program of
/// `n` flows, their entries `bytes` ([`compile`]), their code from `base`
/// on; a flow they run that is not one of them has its `Env` where
/// `outside` says. `None` when the bytes are not that, or such a flow's
/// `Env` is nowhere.
fn read_part(
    bytes: &'static [u8],
    first: usize,
    count: usize,
    n: usize,
    base: *const u8,
    outside: &dyn Fn(u32) -> Option<*const Env>,
) -> Option<(NativePart, Counts)> {
    let mut r = Reader::new(bytes);
    // Each flow's frame and where its callees are in `all`; how its
    // inputs are passed, in `passes`.
    let mut all: Vec<u32> = vec![];
    let mut passes: Vec<Pass> = vec![];
    let (mut flows, mut calls, mut fns, mut consts) = (
        Vec::with_capacity(count),
        Vec::with_capacity(count),
        Vec::with_capacity(count),
        Vec::with_capacity(count),
    );
    // The texts among the constants, made together once every flow is
    // read: (flow, place among its constants, string).
    let mut texts: Vec<(usize, usize, &'static str)> = vec![];
    let mut flow_texts: Vec<(usize, &'static str)> = vec![];
    let (mut inline, mut kernel, mut interpreted) = (0, 0, 0);
    let uint = |r: &mut Reader| usize::try_from(r.uint()?).ok();
    for k in 0..count {
        let words = uint(&mut r)?;
        let nc = r.len()?;
        let at = all.len();
        for _ in 0..nc {
            let c = u32::try_from(r.uint()?).ok()?;
            if c as usize >= n {
                return None;
            }
            all.push(c);
        }
        flows.push((words, at..all.len()));
        let arity = uint(&mut r)?;
        let word = r.bool()?;
        let np = r.len()?;
        let at = passes.len();
        for _ in 0..np {
            passes.push(match r.u8()? {
                0 => Pass::Word,
                1 => Pass::Words(r.u8()?),
                2 => Pass::At,
                3 => Pass::Over(u16::try_from(r.uint()?).ok()?),
                _ => return None,
            });
        }
        if arity > MAX_ARGS {
            return None;
        }
        calls.push((at, np, arity, word));
        consts.push(keep::decode_konsts_in_binary(&mut r, &mut flow_texts)?);
        texts.extend(flow_texts.drain(..).map(|(i, s)| (k, i, s)));
        fns.push(match r.u8()? {
            0 => {
                interpreted += 1;
                None
            }
            1 => {
                let at = uint(&mut r)?;
                inline += uint(&mut r)?;
                kernel += uint(&mut r)?;
                // SAFETY: the code of the flow, at the offset `compile`
                // gave it in the bytes linked into prom from `code` on: a
                // function of the flow's signature (`TFn`).
                Some(unsafe { std::mem::transmute::<*const u8, TFn>(base.wrapping_add(at)) })
            }
            _ => return None,
        });
    }
    if !r.at_end() {
        return None;
    }
    // The texts made in one block, their strings those of the binary; the
    // pools of all flows in one block too (spec/typed.md §6.53).
    let strs: Vec<&'static str> = texts.iter().map(|&(_, _, s)| s).collect();
    for ((k, i, _), t) in texts.into_iter().zip(Text::in_binary(&strs)) {
        consts[k][i] = crate::runtime::tir::Konst::Text(t);
    }
    let mut words = vec![];
    let starts: Vec<usize> = consts
        .iter()
        .map(|k| {
            let at = words.len();
            codegen::pool_into(k, &mut words);
            at
        })
        .collect();
    let pools = vec![Pool { words, at: vec![] }];
    let passes: std::sync::Arc<[Pass]> = passes.into();
    let calls = calls
        .into_iter()
        .map(|(at, np, arity, word)| (Piece::part(&passes, at, np), arity, word))
        .collect();
    let compiled = fns.iter().flatten().count();
    let shape: Vec<(usize, &[u32])> = flows.iter().map(|(w, c)| (*w, &all[c.clone()])).collect();
    let part = native_part(
        first,
        &shape,
        outside,
        pools,
        |p, k| p[0].words.as_ptr().wrapping_add(starts[k]),
        calls,
        fns,
        consts,
    )?;
    Some((part, (compiled, interpreted, inline, kernel)))
}

/// The `Env`s of the flows of a program linked into prom past its first
/// part, each part's made the first time one of its flows is needed
/// ([`NativeTail::part`], spec/typed.md §6.70), once, on whichever thread
/// needs it first.
pub(in crate::runtime) struct NativeTail {
    /// How many flows the program has.
    len: usize,
    /// Where the code linked into prom starts.
    base: *const u8,
    /// In the order of their flows.
    parts: Box<[TailPart]>,
}

/// A part of [`NativeTail`]: the number of its first flow, how many it
/// has, their entries ([`compile`]), and their `Env`s once made.
struct TailPart {
    first: usize,
    count: usize,
    entries: &'static [u8],
    made: OnceLock<NativePart>,
}

impl NativeTail {
    /// How many flows the program has.
    pub(in crate::runtime) fn len(&self) -> usize {
        self.len
    }

    /// The part of `native` (whose tail this is) that flow `k` of `prog`
    /// is in, made now if it was not: `None` when `k` is one of the first
    /// part's, or past the last. The flows it runs outside it are in the
    /// first part or in later ones (those of more tools: whatever runs a
    /// flow runs the flows it runs; `tvm::linked::parts`), made first.
    #[inline]
    pub(in crate::runtime) fn part(
        &self,
        native: &Native,
        prog: &Program,
        k: usize,
    ) -> Option<&NativePart> {
        // The parts are few: looked for from the last.
        let p = self.parts.iter().rev().find(|p| p.first <= k)?;
        Some(match p.made.get() {
            Some(made) => made,
            None => self.make(native, prog, p),
        })
    }

    /// The `Env`s of part `p`, made now if no other thread did.
    #[cold]
    #[inline(never)]
    fn make<'t>(&'t self, native: &Native, prog: &Program, p: &'t TailPart) -> &'t NativePart {
        p.made.get_or_init(|| {
            let started = Instant::now();
            let end = p.first + p.count;
            // Only forward: no part waits for one that waits for it.
            let outside = |g: u32| {
                let g = g as usize;
                (g < self.parts[0].first || g >= end).then(|| native.env(prog, g) as *const Env)
            };
            let (part, counts) =
                read_part(p.entries, p.first, p.count, self.len, self.base, &outside)
                    .expect("the code linked into prom is whole");
            note(counts, self.len, started);
            super::perf_map(
                prog,
                part.envs
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.compiled.load(Ordering::Relaxed))
                    .map(|(k, e)| (p.first + k, e.code.load(Ordering::Relaxed) as *const u8)),
            );
            part
        })
    }
}

/// For `PROM_PERF_MAP`: where the code of each flow of `prog` linked into
/// prom (`native`) is.
pub(in crate::runtime) fn perf_map(prog: &Program, native: &Native) {
    let code = native
        .head
        .envs
        .iter()
        .enumerate()
        .filter(|(_, e)| e.compiled.load(Ordering::Relaxed))
        .map(|(k, e)| (k, e.code.load(Ordering::Relaxed) as *const u8));
    super::perf_map(prog, code);
}
