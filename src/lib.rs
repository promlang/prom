//! The prom compiler and (later) runtime.

/// Folders of a test's own, removed when it is done (shared with `tests/`).
#[cfg(test)]
#[allow(dead_code)]
#[path = "../tests/common/temp.rs"]
pub(crate) mod test_temp;

pub mod ast;
pub mod ast_dump;
pub mod ast_read;
pub mod cache;
pub mod check;
pub mod check_json;
#[cfg(not(target_arch = "wasm32"))]
pub mod cli;
pub mod diag;
pub mod estimate;
pub mod fmt;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod handoff;
pub mod lexer;
#[cfg(not(target_arch = "wasm32"))]
pub mod lsp;
pub mod parser;
pub mod project;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod prom_types;
pub mod provider;
pub mod runtime;
#[cfg(not(target_arch = "wasm32"))]
pub mod selfhost;
pub mod span;
pub mod testing;
pub mod tokens;
pub mod trace;
pub mod typed;
pub mod types;
pub mod value;
