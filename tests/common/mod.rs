//! What several test files share.

#![allow(dead_code)]

mod temp;
#[allow(unused_imports)]
pub use temp::TempDir;

use std::path::{Path, PathBuf};
use std::process::Command;

/// The runtime library `prom build` links against (`libprom_rt.a`), as a
/// file of the test's own, removed when this is dropped. Give it to
/// `prom build` as `PROM_RT_LIB`.
pub struct RuntimeLib {
    pub path: PathBuf,
}

impl Drop for RuntimeLib {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Builds the runtime library for the `prom` at `prom` (`cargo build -p
/// prom-rt`, with the same profile and target: `cargo test` does not build
/// it) and gives a copy of the test's own; `None` (the test is skipped,
/// and says why) when the sources changed after `prom` was built.
///
/// Cargo builds the library from the sources as they are when the test
/// runs, which are not always those `prom` was built from: edit a file (or
/// merge a branch) while `cargo test` runs, and the library is for another
/// build of prom (`prom_rt_abi_<build>`), which `prom build` cannot link
/// (the longer the tests take, as on a loaded machine, the likelier). No
/// library can be built for that `prom` any more, so the test is skipped,
/// naming the file; a library for another build when no source is newer
/// than `prom` is an error.
///
/// Cargo puts `libprom_rt.a` next to `prom` again on every build, even when
/// nothing changed: it removes the file, then copies it back. A `prom
/// build` in another test that links against it at that moment finds no
/// library. So no test links against that file: cargo runs under a lock
/// on a file next to it, held by one test process at a time, and while
/// the lock is held the library is linked (or copied) to a name of this
/// process's own, which no cargo run touches.
pub fn runtime_lib(prom: &Path) -> Result<Option<RuntimeLib>, String> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = prom.parent().ok_or("prom is in no folder")?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".prom-rt.lock"))
        .and_then(|f| f.lock().map(|_| f))
        .map_err(|e| format!("cannot lock the runtime library: {e}"))?;
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut c = Command::new(cargo);
    c.current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["build", "-q", "-p", "prom-rt"]);
    if prom.components().any(|c| c.as_os_str() == "release") {
        c.arg("--release");
    }
    // `cargo test --target <triple>` puts prom in `target/<triple>/<profile>`:
    // the library is built for the same target, next to it.
    let triple = env!("PROM_TARGET");
    if dir
        .parent()
        .and_then(|p| p.file_name())
        .is_some_and(|n| n == triple)
    {
        c.args(["--target", triple]);
    }
    let out = c.output().map_err(|e| format!("cannot run cargo: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cannot build the runtime library: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let lib = dir.join("libprom_rt.a");
    let own = RuntimeLib {
        path: dir.join(format!(
            "libprom_rt-test-{}-{}.a",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        )),
    };
    let _ = std::fs::remove_file(&own.path);
    std::fs::hard_link(&lib, &own.path)
        .or_else(|_| std::fs::copy(&lib, &own.path).map(|_| ()))
        .map_err(|e| format!("cannot copy {}: {e}", lib.display()))?;
    drop(lock);
    let want = env!("PROM_NATIVE_BUILD");
    match abi_of(&own.path) {
        Some(got) if got == want => Ok(Some(own)),
        got => {
            let got = got.unwrap_or_else(|| "unknown".into());
            match newer_source(prom) {
                Some(f) => {
                    eprintln!(
                        "skipped: {} changed after {} was built, so the runtime library built now is for another build of prom ({got}, not {want}); run the tests again",
                        f.display(),
                        prom.display()
                    );
                    Ok(None)
                }
                None => Err(format!(
                    "the runtime library {} is for build {got} of prom, and {} is build {want}, though no source changed since it was built",
                    lib.display(),
                    prom.display()
                )),
            }
        }
    }
}

/// The build of prom a runtime library is for: `<build>` of its symbol
/// `prom_rt_abi_<build>`, found in the archive's symbol table (its first
/// member, on macOS as on Linux).
fn abi_of(lib: &Path) -> Option<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(lib).ok()?;
    // The archive's magic, then the first member's header, whose size is
    // at bytes 48..58.
    let mut head = [0u8; 8 + 60];
    f.read_exact(&mut head).ok()?;
    if &head[..8] != b"!<arch>\n" {
        return None;
    }
    let size: usize = std::str::from_utf8(&head[56..66])
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let mut table = vec![0; size];
    f.read_exact(&mut table).ok()?;
    let key = b"prom_rt_abi_";
    let at = table.windows(key.len()).position(|w| w == key)? + key.len();
    let n = table[at..]
        .iter()
        .take_while(|b| b.is_ascii_hexdigit())
        .count();
    Some(String::from_utf8_lossy(&table[at..at + n]).into_owned())
}

/// A file the build of prom depends on (`build.rs`: `src/`, `selfhost/`,
/// `Cargo.lock`; and the runtime library's own) that changed after `prom`
/// was built, if one did.
fn newer_source(prom: &Path) -> Option<PathBuf> {
    fn newer(path: &Path, than: std::time::SystemTime) -> Option<PathBuf> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_dir() {
            return meta
                .modified()
                .is_ok_and(|m| m > than)
                .then(|| path.to_path_buf());
        }
        std::fs::read_dir(path)
            .ok()?
            .flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .find_map(|e| newer(&e.path(), than))
    }
    let built = std::fs::metadata(prom).and_then(|m| m.modified()).ok()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    [
        "src",
        "selfhost",
        "build.rs",
        "Cargo.toml",
        "Cargo.lock",
        "rt",
    ]
    .iter()
    .find_map(|p| newer(&root.join(p), built))
}

/// FNV-1a, 128 bits, in hexadecimal: how the golden files of
/// `tests/fixtures/golden/` keep an output.
pub fn fnv128(bytes: &[u8]) -> String {
    let mut h: u128 = 0x6c62272e07bb014262b821756295c58d;
    for &b in bytes {
        h ^= u128::from(b);
        h = h.wrapping_mul(0x0000000001000000000000000000013B);
    }
    format!("{h:032x}")
}

/// Compares what each case gives (its name, then its output) with
/// `tests/fixtures/golden/<file>`, which keeps, one line per case, its name
/// and a hash of its output ([`fnv128`]): what the Rust lexer, parser and
/// checker gave when they were the reference (prom 0.16), the reference of
/// the ones written in prom since (spec/typed.md §6.60). Gives the names
/// of the cases that differ, or that the file does not have. With
/// `PROM_BLESS=1`, writes the file from these outputs instead (read the
/// difference before committing it).
pub fn golden_hashes(file: &str, cases: &[(String, String)]) -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/golden")
        .join(file);
    if std::env::var_os("PROM_BLESS").is_some_and(|v| v == "1") {
        let mut out = String::new();
        for (name, output) in cases {
            assert!(!name.contains(['\t', '\n']), "a case named {name:?}");
            out.push_str(&format!("{name}\t{}\n", fnv128(output.as_bytes())));
        }
        std::fs::write(&path, out).unwrap();
        return vec![];
    }
    let kept = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e} (PROM_BLESS=1 writes it)", path.display()));
    let want: std::collections::HashMap<&str, &str> =
        kept.lines().filter_map(|l| l.split_once('\t')).collect();
    let mut failures = vec![];
    for (name, output) in cases {
        match want.get(name.as_str()) {
            Some(&h) if h == fnv128(output.as_bytes()) => {}
            // Only a hash is kept: the output given now is shown, to be
            // read against what the reference gave (its first 4,000
            // characters).
            Some(_) => failures.push(format!(
                "{name}: not the output kept in {file}; it gives now:\n{}",
                output.chars().take(4000).collect::<String>()
            )),
            None => failures.push(format!(
                "{name}: {file} has no such case (PROM_BLESS=1 writes it again)"
            )),
        }
    }
    if want.len() != cases.len() {
        failures.push(format!(
            "{file} keeps {} cases, the test has {}",
            want.len(),
            cases.len()
        ));
    }
    failures
}
