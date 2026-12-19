//! The dynamic native engine (kept for one release): the dynamic IR of a
//! flow compiled to machine code with Cranelift, inside the `prom` process,
//! the first time the flow runs (`PROM_ENGINE=native-dyn`). See `spec/ir.md` §9.
//!
//! A flow is either compiled whole or runs on the virtual machine whole;
//! flows of both kinds run each other through the runtime entry points
//! (`vm_call`, `vm_start`), so either can call the other.
//!
//! The machine code of a flow holds no address of the process that made
//! it, so it is also kept between runs (`.prom-cache/native/`, see
//! [`set_native_cache`]) and compiled ahead of time into an executable
//! (`prom build`, `aot.rs`).
//!
//! The engine is built only with the `native` feature (on by default) and
//! never for WebAssembly; elsewhere [`AVAILABLE`] is `false` and the virtual
//! machine runs every flow.

#[cfg(prom_native)]
mod aot;
#[cfg(prom_native)]
mod jit;
#[cfg(prom_native)]
pub(super) use jit::{
    AVAILABLE, Jit, NativeFn, cache_root, code, note_typed, run, set_ahead_of_time, set_cache,
    stats,
};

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
    /// The flows left to the virtual machine, and why.
    pub vm_flows: Vec<(String, usize)>,
}

/// Keeps the machine code of compiled flows in `.prom-cache/native/` under
/// `root` (the project root), or nowhere with `None` (the default). An
/// entry is found by a fingerprint of the flow's IR and a key naming the
/// build of prom, the target and the code generator's settings; it is
/// used only when both match and its checksum is right, else the flow is
/// compiled again and the entry written again.
pub fn set_native_cache(root: Option<&std::path::Path>) {
    #[cfg(prom_native)]
    set_cache(root.map(std::path::Path::to_path_buf));
    #[cfg(not(prom_native))]
    let _ = root;
}

/// Every flow of `project`, lowered and compiled to an object file;
/// `program` is put in it as `prom_program` (see `src/runtime/native/aot.rs`).
/// With `typed`, the flows' typed IR is compiled instead (spec/typed.md
/// §6.2.1; the default of `prom build`), and the executable runs them on
/// the typed native engine.
pub fn native_object(
    project: &crate::project::Project,
    program: &[u8],
    typed: bool,
) -> Result<NativeObject, String> {
    #[cfg(prom_native)]
    {
        struct NoAi;
        impl super::Ai for NoAi {
            fn ask(&self, _: &super::AskRequest) -> Result<super::Answer, super::Halt> {
                Err(super::Halt::NeedsAi("no AI while building".into()))
            }
        }
        let mut rt = super::Runtime::new(project, &NoAi);
        if typed {
            return aot::typed_object(&rt, program);
        }
        let irs = rt.all_irs();
        aot::object(&irs, program)
    }
    #[cfg(not(prom_native))]
    {
        let _ = (project, program, typed);
        Err("this build of prom has no native engine (the `native` feature)".into())
    }
}

/// The machine code of the flows of a program `prom build` made: its
/// fingerprint and address. From then on, a flow runs that code when its
/// fingerprint is in `table`, and on the virtual machine otherwise; no flow
/// is compiled in the process.
///
/// # Safety
///
/// Each address is code compiled by this build of prom for the flow with
/// that fingerprint (the program's `prom_flows`), alive as long as the
/// process.
pub unsafe fn use_native_code(table: &[(u128, *const u8)]) {
    #[cfg(prom_native)]
    set_ahead_of_time(
        table
            .iter()
            // SAFETY: as the caller promises.
            .map(|&(fp, at)| {
                (fp, unsafe {
                    std::mem::transmute::<*const u8, NativeFn>(at)
                })
            })
            .collect(),
    );
    #[cfg(not(prom_native))]
    let _ = table;
}

/// The machine code of the flows of a program `prom build` made from their
/// typed IR (the default): its fingerprint and address. From then
/// on, the typed native engine runs a flow on that code when its
/// fingerprint is in `table`, and on the typed virtual machine otherwise;
/// no flow is compiled in the process.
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

#[cfg(not(prom_native))]
mod off {
    use super::super::ir::Ir;
    use super::super::vm::IrCache;
    use super::super::{Halt, Runtime};
    use super::NativeStats;
    use crate::value::Value;

    pub(in crate::runtime) const AVAILABLE: bool = false;

    /// Nothing to keep without the native engine.
    #[derive(Default)]
    pub(crate) struct Jit;

    /// Never made: no flow is compiled.
    #[derive(Clone, Copy)]
    pub(crate) enum NativeFn {}

    pub(in crate::runtime) fn code(
        _: &IrCache,
        _: &Ir,
        _: Option<&std::path::Path>,
    ) -> Option<NativeFn> {
        None
    }

    pub(in crate::runtime) fn run(
        _: &mut Runtime,
        _: &Ir,
        _: usize,
        f: NativeFn,
    ) -> Result<Value, Halt> {
        match f {}
    }

    pub(in crate::runtime) fn stats() -> NativeStats {
        NativeStats::default()
    }
}
#[cfg(not(prom_native))]
pub(super) use off::*;

/// What the native engine has done in this process so far.
#[derive(Clone, Debug, Default)]
pub struct NativeStats {
    /// Flows compiled to native code (or found compiled: in the cache, or
    /// in the program `prom build` made).
    pub native_flows: usize,
    /// Of those, the flows whose code was found in the cache
    /// (`.prom-cache/native/`) instead of compiled.
    pub cached_flows: usize,
    /// Flows that run on the virtual machine instead, and why: the
    /// instruction or the problem that kept each from being compiled.
    pub vm_flows: Vec<(String, usize)>,
    /// IR instructions compiled to machine code that does the common case
    /// itself (whole numbers, yes/no, jumps) and calls the runtime kernel
    /// only for the rest.
    pub inline_instructions: usize,
    /// IR instructions compiled to a call of the runtime kernel.
    pub kernel_instructions: usize,
    /// Time spent compiling.
    pub compile_time: std::time::Duration,
}

impl NativeStats {
    /// How many flows run on the virtual machine instead.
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
    stats()
}
