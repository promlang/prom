//! What the sources of `src/` need to build, for the copy of them that
//! the root package's `build.rs` runs (`prom-stage0`): none of it is the
//! real thing, and nothing of this copy is kept in `prom`. The selfhost
//! programs' trees and linked program are left empty (the copy reads the
//! selfhost sources with its Rust parser, which is what it is for), and
//! the hashes are zero.

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("set by cargo"));
    // No trees, no linked program, no linked code.
    std::fs::write(out.join("selfhost.ast"), [0u8]).expect("cannot write selfhost.ast");
    std::fs::write(out.join("selfhost.image"), []).expect("cannot write selfhost.image");
    std::fs::write(
        out.join("selfhost_code.rs"),
        "fn linked_code() -> Option<&'static u8> {\n    None\n}\n",
    )
    .expect("cannot write selfhost_code.rs");
    for k in [
        "PROM_SOURCE_HASH",
        "PROM_SELFHOST_SOURCES_HASH",
        "PROM_NATIVE_BUILD",
    ] {
        println!("cargo:rustc-env={k}=0000000000000000");
    }
    println!(
        "cargo:rustc-env=PROM_TARGET={}",
        std::env::var("TARGET").unwrap_or_default()
    );
    // As the root package's `build.rs` says, for the machine this runs on.
    println!("cargo:rustc-check-cfg=cfg(prom_native)");
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    if std::env::var_os("CARGO_FEATURE_NATIVE").is_some()
        && var("CARGO_CFG_TARGET_ARCH") != "wasm32"
        && var("CARGO_CFG_TARGET_POINTER_WIDTH") == "64"
    {
        println!("cargo:rustc-cfg=prom_native");
    }
}
