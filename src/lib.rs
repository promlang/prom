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
pub(crate) mod prom_types;
pub mod provider;
pub mod runtime;
pub mod selfhost;
pub mod span;
pub mod testing;
pub mod token;
pub mod tokens;
pub mod trace;
pub mod typed;
pub mod types;
pub mod value;
pub mod words;

/// Stops `prom-stage0`, the copy of these sources `build.rs` runs, when the
/// Rust lexer, parser or checker is reached: prom is built by the front end
/// written in prom, from the seed, and never needs them (spec/typed.md
/// §6.57). A build that passes is the proof.
#[cfg(prom_stage0)]
#[track_caller]
pub(crate) fn not_while_building(what: &str) {
    panic!("{what} ran while prom was being built; it must not (spec/typed.md §6.57)");
}

/// Stops the process when the Rust lexer or parser is reached and the
/// environment says `PROM_NO_RUST_FRONTEND`: tests set it to prove that a
/// command (`prom fmt`, spec/typed.md §6.61) reads with the front end
/// written in prom only, as `PROM_NO_RUST_CHECKER` proves it of the Rust
/// checker.
#[track_caller]
pub(crate) fn not_without_rust_front_end(what: &str) {
    if std::env::var_os("PROM_NO_RUST_FRONTEND").is_some() {
        panic!("{what} was reached (PROM_NO_RUST_FRONTEND)");
    }
}

/// Stops the browser playground (WebAssembly) when the Rust lexer, parser
/// or checker is reached: it reads, checks and colors programs with the
/// front end written in prom only (spec/typed.md §6.59). Its tests are the
/// proof: they never stop here.
#[cfg(target_arch = "wasm32")]
#[track_caller]
pub(crate) fn not_in_the_browser(what: &str) {
    panic!("{what} ran in the browser playground; it must not (spec/typed.md §6.59)");
}
