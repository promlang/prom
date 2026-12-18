//! Gives the compiler a fingerprint of its own sources, `PROM_SOURCE_HASH`:
//! a hash of every file under `src/` and `selfhost/`. The parse cache
//! (`src/cache/`) puts it in the key of each entry, with the version, so a
//! build with any change to the lexer, the parser, the interpreter or the
//! selfhost programs never reads what another build wrote, even when the
//! version has not changed yet.
//!
//! It also compiles the selfhost programs (`selfhost/*.prom`) and links
//! them into `prom` (spec/typed.md §6.50), with `prom-stage0`, the very
//! sources of the library built for the machine that runs this script:
//! their trees and syntax errors, read with the Rust lexer and parser
//! (`selfhost.ast`, in the format of the parse cache, decoded instead of
//! parsing 7,000 lines when the whole project is needed, see
//! `ParseCache::prebuilt`); their typed program, made by the Rust front
//! end, lowering and ownership (`selfhost.image`); and, for the native
//! engine, their machine code, compiled by Cranelift for the target and
//! put in `prom`'s text by a `global_asm!` (`selfhost.code`,
//! `selfhost_code.rs`). When the code cannot be made for the target, a
//! warning says why and prom compiles it when it runs, as before.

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

    selfhost_sources_hash(&root);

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

    link_selfhost();
}

/// The selfhost programs compiled for the target and linked into `prom`
/// (see the top of this file), written to `OUT_DIR`.
fn link_selfhost() {
    // What the code generator's level of each flow depends on.
    println!("cargo:rerun-if-env-changed=PROM_NATIVE_OPT");
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("set by cargo"));
    let write = |name: &str, bytes: &[u8]| {
        std::fs::write(out.join(name), bytes).unwrap_or_else(|e| panic!("cannot write {name}: {e}"))
    };
    if var("CARGO_CFG_TARGET_ARCH") == "wasm32" {
        // No selfhost programs in the browser playground.
        write("selfhost.ast", &[0]);
        write("selfhost.image", &[]);
        write("selfhost_code.rs", NO_CODE.as_bytes());
        return;
    }
    // Miri runs no machine code; the typed program is linked as for any
    // other target.
    let miri = std::env::var_os("CARGO_CFG_MIRI").is_some();
    let triple = var("TARGET");
    let features = var("CARGO_CFG_TARGET_FEATURE");
    let target = prom_stage0::selfhost::linking::Target {
        triple: &triple,
        features: features.split(',').filter(|f| !f.is_empty()).collect(),
        native: std::env::var_os("CARGO_FEATURE_NATIVE").is_some()
            && var("CARGO_CFG_TARGET_POINTER_WIDTH") == "64"
            && !miri,
        pointer_width: &var("CARGO_CFG_TARGET_POINTER_WIDTH"),
        endian: &var("CARGO_CFG_TARGET_ENDIAN"),
        debug_assertions: std::env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_some(),
    };
    let built = prom_stage0::selfhost::linking::build(&target);
    for note in &built.notes {
        println!("cargo:warning=selfhost: {note}");
    }
    write("selfhost.ast", &built.trees);
    write("selfhost.image", &built.image);
    let Some((code, align)) = built.code else {
        write("selfhost_code.rs", NO_CODE.as_bytes());
        return;
    };
    write("selfhost.code", &code);
    // The code in the text of `prom`, at a symbol of its own, aligned as
    // its flows ask. The path with `/` only: the assembler reads `\` in a
    // string as an escape (Windows takes either).
    let path = out
        .join("selfhost.code")
        .display()
        .to_string()
        .replace('\\', "/");
    let os = var("CARGO_CFG_TARGET_OS");
    let (section, symbol, hide) = match () {
        _ if var("CARGO_CFG_TARGET_VENDOR") == "apple" => (
            ".section __TEXT,__text,regular,pure_instructions",
            "_prom_selfhost_code",
            ".private_extern _prom_selfhost_code",
        ),
        _ if os == "windows" => (".section .text,\"xr\"", "prom_selfhost_code", ""),
        _ => (
            ".section .text.prom_selfhost,\"ax\",%progbits",
            "prom_selfhost_code",
            ".hidden prom_selfhost_code",
        ),
    };
    let asm = format!(
        "{section}\n.balign {align}\n.globl {symbol}\n{hide}\n{symbol}:\n.incbin \"{path}\"\n.text\n"
    );
    let rust = format!(
        "// Written by build.rs: the selfhost programs' machine code.\n\
         std::arch::global_asm!({asm:?});\n\
         unsafe extern \"C\" {{\n    static prom_selfhost_code: u8;\n}}\n\
         /// The first byte of the selfhost programs' machine code.\n\
         fn linked_code() -> Option<&'static u8> {{\n    \
         // SAFETY: a symbol of prom's text, defined above, never written.\n    \
         Some(unsafe {{ &*std::ptr::addr_of!(prom_selfhost_code) }})\n}}\n"
    );
    write("selfhost_code.rs", rust.as_bytes());
}

/// `selfhost_code.rs` without code linked into prom.
const NO_CODE: &str = "/// No machine code of the selfhost programs is linked into prom.\n\
                       fn linked_code() -> Option<&'static u8> {\n    None\n}\n";

/// `PROM_SELFHOST_SOURCES_HASH`: what `selfhost::sources_hash` would work
/// out at run time from the files it embeds (`SOURCES` in
/// `src/selfhost.rs`, these files in this order), worked out once here:
/// two chains of FNV-1a over each path and text, each after its length
/// (`cache::hash128`), of which the key keeps the second. The test
/// `the_sources_hash_is_the_sources` checks the two agree.
fn selfhost_sources_hash(root: &Path) {
    let dir = root.join("selfhost");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".prom"))
        .collect();
    names.sort();
    names.insert(0, "prom.toml".to_string());
    let mut h: u64 = 0x6c62_272e_07bb_0142;
    let mut eat = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for name in &names {
        let text = std::fs::read(dir.join(name)).unwrap_or_default();
        for part in [name.as_bytes(), &text] {
            eat(&(part.len() as u64).to_le_bytes());
            eat(part);
        }
    }
    println!("cargo:rustc-env=PROM_SELFHOST_SOURCES_HASH={h:016x}");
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
