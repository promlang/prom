//! What several test files share.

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
/// it) and gives a copy of the test's own.
///
/// Cargo puts `libprom_rt.a` next to `prom` again on every build, even when
/// nothing changed: it removes the file, then copies it back. A `prom
/// build` in another test that links against it at that moment finds no
/// library. So no test links against that file: cargo runs under a lock
/// on a file next to it, held by one test process at a time, and while
/// the lock is held the library is linked (or copied) to a name of this
/// process's own, which no cargo run touches.
pub fn runtime_lib(prom: &Path) -> Result<RuntimeLib, String> {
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
    Ok(own)
}
