//! The prom runtime as a static library, `libprom_rt.a`: what an
//! executable made by `prom build` is linked against (spec/ir.md §9).
//!
//! It is the prom library: the virtual machine, the kernel functions native
//! code calls (`prom_rt_step`, `prom_rt_clear` and the helpers), the
//! symbol naming the build (`prom_rt_abi_<build>`), and the entry point
//! the object's `main` calls, `prom_rt_main`. `prom build` looks for it
//! next to the `prom` executable (or at `PROM_RT_LIB`); build it with
//! `cargo build -p prom-rt` (`--release` for a release build of prom).

pub use prom::cli::built::prom_rt_main;
pub use prom::runtime::PROM_RT_ABI;
