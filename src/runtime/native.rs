//! The native engine (experimental): the IR of a flow compiled to machine
//! code with Cranelift, inside the `prom` process, the first time the flow
//! runs (`PROM_ENGINE=native`, `prom run --native`). See `spec/ir.md` §9.
//!
//! A flow is either compiled whole or runs on the virtual machine whole;
//! flows of both kinds run each other through the runtime entry points
//! (`vm_call`, `vm_start`), so either can call the other.
//!
//! The engine is built only with the `native` feature (on by default) and
//! never for WebAssembly; elsewhere [`AVAILABLE`] is `false` and the virtual
//! machine runs every flow.

#[cfg(prom_native)]
mod jit;
#[cfg(prom_native)]
pub(super) use jit::{AVAILABLE, Jit, NativeFn, code, run, stats};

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

    pub(in crate::runtime) fn code(_: &IrCache, _: &Ir) -> Option<NativeFn> {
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
    /// Flows compiled to native code.
    pub native_flows: usize,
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
}

/// What the native engine has done in this process so far.
pub fn native_stats() -> NativeStats {
    stats()
}
