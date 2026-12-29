//! What the native engine shares with the rest of prom: whether it is built
//! in, what it has done (`PROM_NATIVE_STATS`), where it keeps machine code
//! between runs (`.prom-cache/native/`, [`set_native_cache`]), and `prom
//! build`, which compiles a program's flows ahead of time into an object
//! file (`aot.rs`). The code generator is the typed native engine's
//! (`super::tvm::tnative`, spec/typed.md §6.2.1).
//!
//! The engine is built only with the `native` feature (on by default) and
//! never for WebAssembly; elsewhere [`AVAILABLE`] is `false` and the typed
//! virtual machine runs every flow.

#[cfg(prom_native)]
mod aot;

#[cfg(prom_native)]
pub(in crate::runtime) const AVAILABLE: bool = true;
#[cfg(not(prom_native))]
pub(in crate::runtime) const AVAILABLE: bool = false;

/// Defined only by a runtime of this very build of prom (`build.rs`,
/// `PROM_NATIVE_BUILD`): the object `prom build` writes refers to it, so it
/// links only against such a runtime.
#[cfg(prom_native)]
#[unsafe(export_name = concat!("prom_rt_abi_", env!("PROM_NATIVE_BUILD")))]
pub static PROM_RT_ABI: u8 = 0;

/// An object file of a program's flows compiled ahead of time, made by
/// [`native_object`] for `prom build`.
pub struct NativeObject {
    pub bytes: Vec<u8>,
    /// How many flows were compiled to machine code.
    pub native_flows: usize,
    /// The flows left to the typed virtual machine, and why.
    pub vm_flows: Vec<(String, usize)>,
}

/// Keeps the machine code of compiled flows in `.prom-cache/native/` under
/// `root` (the project root), or nowhere with `None` (the default). An
/// entry is found by a fingerprint of the flow and a key naming the build
/// of prom, the target and the code generator's settings; it is used only
/// when both match and its checksum is right, else the flow is compiled
/// again and the entry written again.
pub fn set_native_cache(root: Option<&std::path::Path>) {
    *CACHE_ROOT.lock().unwrap_or_else(|e| e.into_inner()) = root.map(std::path::Path::to_path_buf);
}

/// The project root whose `.prom-cache/native/` keeps compiled code, if
/// the cache is on ([`set_native_cache`]).
static CACHE_ROOT: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

#[cfg_attr(not(prom_native), allow(dead_code))]
pub(in crate::runtime) fn cache_root() -> Option<std::path::PathBuf> {
    CACHE_ROOT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Every flow of `project`, lowered to its typed IR and compiled to an
/// object file (spec/typed.md §6.2.1); `program` is put in it as
/// `prom_program` (see `src/runtime/native/aot.rs`). The executable runs
/// the flows on the typed native engine.
pub fn native_object(
    project: &crate::project::Project,
    program: &[u8],
) -> Result<NativeObject, String> {
    #[cfg(prom_native)]
    {
        struct NoAi;
        impl super::Ai for NoAi {
            fn ask(&self, _: &super::AskRequest) -> Result<super::Answer, super::Halt> {
                Err(super::Halt::NeedsAi("no AI while building".into()))
            }
        }
        let rt = super::Runtime::new(project, &NoAi);
        aot::typed_object(&rt, program)
    }
    #[cfg(not(prom_native))]
    {
        let _ = (project, program);
        Err("this build of prom has no native engine (the `native` feature)".into())
    }
}

/// The machine code of the flows of a program `prom build` made from their
/// typed IR: its fingerprint and address. From then on, the typed native
/// engine runs a flow on that code when its fingerprint is in `table`, and
/// on the typed virtual machine otherwise; no flow is compiled in the
/// process.
///
/// # Safety
///
/// Each address is code compiled by this build of prom for the flow with
/// that fingerprint, alive as long as the process.
pub unsafe fn use_typed_native_code(table: &[(u128, *const u8)]) {
    #[cfg(prom_native)]
    super::tvm::set_ahead_of_time(
        table
            .iter()
            // SAFETY: as the caller promises.
            .map(|&(fp, at)| {
                (fp, unsafe {
                    std::mem::transmute::<*const u8, super::tvm::TFn>(at)
                })
            })
            .collect(),
    );
    #[cfg(not(prom_native))]
    let _ = table;
}

// ----- statistics -----

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

static NATIVE_FLOWS: AtomicUsize = AtomicUsize::new(0);
static INLINE_INS: AtomicUsize = AtomicUsize::new(0);
static KERNEL_INS: AtomicUsize = AtomicUsize::new(0);
static CACHED_FLOWS: AtomicUsize = AtomicUsize::new(0);
static COMPILE_NS: AtomicU64 = AtomicU64::new(0);
static VM_FLOWS: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());

thread_local! {
    /// Whether what the native engine does on this thread is left out of
    /// [`native_stats`]: the store's runs (`crate::cache::store`), which
    /// may read the selfhost programs' code while the program runs.
    static UNCOUNTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with what the native engine does on this thread left out of
/// [`native_stats`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn uncounted<T>(f: impl FnOnce() -> T) -> T {
    let before = UNCOUNTED.replace(true);
    let out = f();
    UNCOUNTED.set(before);
    out
}

/// Counts what the typed native engine did (spec/typed.md §6.2.1): flows
/// compiled (or found), from the cache, left to the typed virtual machine
/// (and why), instructions inline and through the kernel, and the time it
/// took.
#[cfg_attr(not(prom_native), allow(dead_code))]
pub(in crate::runtime) fn note_typed(
    native: usize,
    cached: usize,
    interpreted: usize,
    why: &[String],
    inline: usize,
    kernel: usize,
    took: Duration,
) {
    if UNCOUNTED.get() {
        return;
    }
    NATIVE_FLOWS.fetch_add(native, Ordering::Relaxed);
    CACHED_FLOWS.fetch_add(cached, Ordering::Relaxed);
    INLINE_INS.fetch_add(inline, Ordering::Relaxed);
    KERNEL_INS.fetch_add(kernel, Ordering::Relaxed);
    COMPILE_NS.fetch_add(took.as_nanos() as u64, Ordering::Relaxed);
    let mut m = VM_FLOWS.lock().unwrap_or_else(|e| e.into_inner());
    if interpreted > 0 {
        *m.entry("not typed".to_string()).or_default() += interpreted;
    }
    for w in why {
        *m.entry(w.clone()).or_default() += 1;
    }
}

/// What the native engine has done in this process so far.
#[derive(Clone, Debug, Default)]
pub struct NativeStats {
    /// Flows compiled to native code (or found compiled: in the cache, or
    /// in the program `prom build` made).
    pub native_flows: usize,
    /// Of those, the flows whose code was found in the cache
    /// (`.prom-cache/native/`) instead of compiled.
    pub cached_flows: usize,
    /// Flows that run on the typed virtual machine instead, and why: the
    /// instruction or the problem that kept each from being compiled.
    pub vm_flows: Vec<(String, usize)>,
    /// TIR instructions compiled to machine code that does the work itself.
    pub inline_instructions: usize,
    /// TIR instructions compiled to a call of the runtime kernel.
    pub kernel_instructions: usize,
    /// Time spent compiling.
    pub compile_time: std::time::Duration,
}

impl NativeStats {
    /// How many flows run on the typed virtual machine instead.
    pub fn vm_flow_count(&self) -> usize {
        self.vm_flows.iter().map(|(_, n)| n).sum()
    }

    /// What was done since `before`, stats of the same process taken
    /// earlier: what `PROM_NATIVE_STATS` says of a program, leaving out
    /// the selfhost programs that read and checked it (spec/typed.md
    /// §6.55).
    pub fn since(&self, before: &NativeStats) -> NativeStats {
        let vm_flows = self
            .vm_flows
            .iter()
            .filter_map(|(why, n)| {
                let was = before
                    .vm_flows
                    .iter()
                    .find(|(w, _)| w == why)
                    .map_or(0, |(_, n)| *n);
                (*n > was).then(|| (why.clone(), n - was))
            })
            .collect();
        NativeStats {
            native_flows: self.native_flows.saturating_sub(before.native_flows),
            cached_flows: self.cached_flows.saturating_sub(before.cached_flows),
            vm_flows,
            inline_instructions: self
                .inline_instructions
                .saturating_sub(before.inline_instructions),
            kernel_instructions: self
                .kernel_instructions
                .saturating_sub(before.kernel_instructions),
            compile_time: self.compile_time.saturating_sub(before.compile_time),
        }
    }
}

/// What the native engine has done in this process so far.
pub fn native_stats() -> NativeStats {
    let vm = VM_FLOWS.lock().unwrap_or_else(|e| e.into_inner());
    NativeStats {
        native_flows: NATIVE_FLOWS.load(Ordering::Relaxed),
        cached_flows: CACHED_FLOWS.load(Ordering::Relaxed),
        vm_flows: vm.iter().map(|(k, v)| (k.clone(), *v)).collect(),
        inline_instructions: INLINE_INS.load(Ordering::Relaxed),
        kernel_instructions: KERNEL_INS.load(Ordering::Relaxed),
        compile_time: Duration::from_nanos(COMPILE_NS.load(Ordering::Relaxed)),
    }
}
