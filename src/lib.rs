//! The prom compiler and (later) runtime.

/// What the integration tests share (`tests/common/`): folders of a test's
/// own, removed when it is done, and goldens.
#[cfg(test)]
#[path = "../tests/common/mod.rs"]
pub(crate) mod test_common;

/// Folders of a test's own, removed when it is done.
#[cfg(test)]
pub(crate) mod test_temp {
    pub use super::test_common::TempDir;
}

pub mod ast;
pub mod ast_read;
pub mod cache;
pub mod check_json;
#[cfg(not(target_arch = "wasm32"))]
pub mod cli;
pub mod decls;
pub mod diag;
#[cfg(not(target_arch = "wasm32"))]
pub mod estimate;
pub mod fmt;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod handoff;
#[cfg(not(target_arch = "wasm32"))]
pub mod lsp;
pub mod ops;
pub mod output;
pub mod permissions;
pub mod project;
pub(crate) mod prom_types;
pub mod provider;
pub mod runtime;
pub mod selfhost;
pub mod span;
pub mod testing;
pub mod token;
pub mod trace;
pub mod typed;
pub mod types;
pub mod value;
