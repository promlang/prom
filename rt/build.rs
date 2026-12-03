//! On musl, Rust's standard library unwinds with the `libunwind.a` that
//! comes with the toolchain, which the C compiler `prom build` links with
//! does not know of (`musl-gcc` would take the system compiler's unwinder,
//! made for glibc): put it inside `libprom_rt.a`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    if var("CARGO_CFG_TARGET_ENV") != "musl" {
        return;
    }
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let Ok(out) = std::process::Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
    else {
        return;
    };
    let sysroot = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let dir = std::path::Path::new(&sysroot)
        .join("lib/rustlib")
        .join(var("TARGET"))
        .join("lib/self-contained");
    if dir.join("libunwind.a").is_file() {
        println!("cargo:rustc-link-search=native={}", dir.display());
        println!("cargo:rustc-link-lib=static:+bundle,+whole-archive=unwind");
    }
}
