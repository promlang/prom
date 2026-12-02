//! Gives the compiler a fingerprint of its own sources, `PROM_SOURCE_HASH`:
//! a hash of every file under `src/` and `selfhost/`. The parse cache
//! (`src/cache/`) puts it in the key of each entry, with the version, so a
//! build with any change to the lexer, the parser, the interpreter or the
//! selfhost programs never reads what another build wrote, even when the
//! version has not changed yet.

use std::path::{Path, PathBuf};

fn main() {
    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let mut files = vec![];
    for dir in ["src", "selfhost"] {
        collect(&root.join(dir), &mut files);
    }
    files.sort();
    // `src/` as a folder, so a new file there counts; the files of
    // `selfhost/` one by one, because running `prom check selfhost` writes
    // `selfhost/.prom-cache/`, which must not make cargo build again.
    println!("cargo:rerun-if-changed=src");
    for f in files
        .iter()
        .filter(|f| f.starts_with(root.join("selfhost")))
    {
        println!("cargo:rerun-if-changed={}", f.display());
    }
    println!("cargo:rerun-if-changed=build.rs");
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for f in &files {
        let rel = f.strip_prefix(&root).unwrap_or(f);
        eat(rel.to_string_lossy().replace('\\', "/").as_bytes());
        eat(&[0]);
        // Line ends are made the same, so a checkout on Windows gives the
        // same fingerprint.
        let text = std::fs::read(f).unwrap_or_default();
        let text: Vec<u8> = text.into_iter().filter(|&b| b != b'\r').collect();
        eat(&(text.len() as u64).to_le_bytes());
        eat(&text);
    }
    println!("cargo:rustc-env=PROM_SOURCE_HASH={h:016x}");

    // `PROM_NATIVE_BUILD`: what else machine code compiled by this build
    // depends on besides the sources: the locked versions of the crates
    // (Cranelift), the compiler, the target and the profile. The cache of
    // native code (`.prom-cache/native/`) keys its entries with it, and
    // `prom build` links only against a runtime built the same way.
    println!("cargo:rerun-if-changed=Cargo.lock");
    let lock = std::fs::read(root.join("Cargo.lock")).unwrap_or_default();
    let mut h2 = h;
    let mut eat = |bytes: &[u8]| {
        for &b in bytes {
            h2 ^= u64::from(b);
            h2 = h2.wrapping_mul(0x0100_0000_01b3);
        }
    };
    let rustc = std::env::var_os("RUSTC")
        .and_then(|r| std::process::Command::new(r).arg("-vV").output().ok())
        .map(|o| o.stdout)
        .unwrap_or_default();
    eat(&(lock.len() as u64).to_le_bytes());
    eat(&lock);
    eat(&rustc);
    for k in ["TARGET", "PROFILE", "OPT_LEVEL", "DEBUG"] {
        eat(k.as_bytes());
        eat(std::env::var(k).unwrap_or_default().as_bytes());
    }
    println!("cargo:rustc-env=PROM_NATIVE_BUILD={h2:016x}");
    println!(
        "cargo:rustc-env=PROM_TARGET={}",
        std::env::var("TARGET").unwrap_or_default()
    );

    // `cfg(prom_native)`: the native engine (`src/runtime/native/`) is
    // built: the `native` feature, on a 64-bit target that is not
    // WebAssembly (Cranelift does not run in a browser).
    println!("cargo:rustc-check-cfg=cfg(prom_native)");
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    if std::env::var_os("CARGO_FEATURE_NATIVE").is_some()
        && var("CARGO_CFG_TARGET_ARCH") != "wasm32"
        && var("CARGO_CFG_TARGET_POINTER_WIDTH") == "64"
    {
        println!("cargo:rustc-cfg=prom_native");
    }
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect(&path, out);
        } else {
            out.push(path);
        }
    }
}
