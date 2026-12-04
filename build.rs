//! Gives the compiler a fingerprint of its own sources, `PROM_SOURCE_HASH`:
//! a hash of every file under `src/` and `selfhost/`. The parse cache
//! (`src/cache/`) puts it in the key of each entry, with the version, so a
//! build with any change to the lexer, the parser, the interpreter or the
//! selfhost programs never reads what another build wrote, even when the
//! version has not changed yet.
//!
//! It also reads the selfhost programs (`selfhost/*.prom`) with the Rust
//! lexer and parser, the very files of `src/` included below, and writes
//! their trees and syntax errors to `selfhost.ast` in `OUT_DIR`, in the
//! format of the parse cache (`src/cache/ast_codec.rs`). The binary
//! decodes them when it starts the front end written in prom
//! (`src/selfhost.rs`) instead of lexing and parsing 7,000 lines on every
//! `--selfhost` run. Each tree is kept with the text it was read from, and
//! used only for that very text (see `ParseCache::prebuilt`).

use std::path::{Path, PathBuf};

// The lexer, the parser and the codec of the parse cache, as the crate has
// them: each names the others by `crate::`, which is this build script.
#[allow(dead_code)]
#[path = "src/ast.rs"]
mod ast;
#[allow(dead_code)]
#[path = "src/cache/ast_codec.rs"]
mod ast_codec;
#[allow(dead_code)]
#[path = "src/cache/bytes.rs"]
mod bytes;
#[allow(dead_code)]
#[path = "src/diag.rs"]
mod diag;
#[allow(dead_code)]
#[path = "src/lexer.rs"]
mod lexer;
#[allow(dead_code)]
#[path = "src/parser.rs"]
mod parser;
#[allow(dead_code)]
#[path = "src/span.rs"]
mod span;

/// `ast::label_text` quotes with `crate::trace::quote`; nothing here calls
/// it, and the real one needs the whole runtime.
mod trace {
    pub fn quote(_: &str) -> String {
        unreachable!("the build script never shows a label")
    }
}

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

    prebuild_selfhost(&root, &files);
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
}

/// `selfhost.ast` in `OUT_DIR`: for each `.prom` file at the top of
/// `selfhost/`, its text and the bytes of its tree and syntax errors in
/// parts of about 16 KB (`ast_codec::encode_parts`), decoded on threads
/// at the start of a `--selfhost` run; as `cache::bytes` writes them: the
/// number of files, then each text, the number of its parts and each part,
/// as a length and the bytes.
fn prebuild_selfhost(root: &Path, files: &[PathBuf]) {
    let mut entries = vec![];
    for f in files {
        if f.parent() != Some(&root.join("selfhost"))
            || f.extension().and_then(|e| e.to_str()) != Some("prom")
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(f) else {
            continue;
        };
        let file = span::FileId(0);
        let (tokens, mut diags) = lexer::lex(file, &text);
        let (tree, mut more) = parser::parse(tokens);
        diags.append(&mut more);
        // `None` (a span in another file) never happens; such a file is
        // left out, and read at run time as before.
        if let Some(parts) = ast_codec::encode_parts(file, &tree, &diags, 16 << 10) {
            entries.push((text, parts));
        }
    }
    let mut w = bytes::Writer::default();
    w.len(entries.len());
    for (text, parts) in &entries {
        w.str(text);
        w.len(parts.len());
        for part in parts {
            w.len(part.len());
            w.buf.extend_from_slice(part);
        }
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("set by cargo"));
    std::fs::write(out.join("selfhost.ast"), &w.buf).expect("cannot write selfhost.ast");
}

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
