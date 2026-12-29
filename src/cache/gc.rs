//! What is left of a project's `.prom-cache/`, and the end of a command.
//!
//! What prom keeps by content is in the store, one for each user
//! ([`super::store`], spec/system.md §15): written, bounded and collected
//! by `selfhost/store.prom`. A project's `.prom-cache/` keeps only the
//! saved AI answers (`answers/`, `prom run --reuse-answers`), which are
//! the user's: never swept, never counted against a limit.
//!
//! - **The end of a command** ([`finish`]): it waits until the entries it
//!   made are written to the store (they are written while it runs), and
//!   `store.prom` sweeps the store when a sweep is due. A command that
//!   made none writes nothing and runs nothing.
//! - **The layout before the store.** `.prom-cache/<build>/<kind>/` (and,
//!   before that, the kinds directly under `.prom-cache/`) held a copy of
//!   each project's entries. A command that writes to the store removes
//!   them from the projects it used: they are never read again.
//! - **Last use** of an entry is its modification time: a read sets it
//!   again when it is older than [`REFRESH`] ([`used`]), so a warm run
//!   costs no more than reading its entries.

use super::{DIR, MAGIC, build_key, hash128};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

/// An entry read that was last written or read longer ago than this has
/// its modification time set again.
pub const REFRESH: Duration = Duration::from_secs(10 * 60);
/// The kinds of entries of the layout before the folder of each build.
const LEGACY: &[&str] = &["ast", "selfhost", "selfhost-typed", "typed", "native"];
/// The file where the sweep of the layout before noted when it ran.
const STATE: &str = "sweep";

/// The folder of this build's entries in the store:
/// `v<version>-<hash of the build key and the format of entries>`.
pub fn build_name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let h = hash128(&[build_key().as_bytes(), MAGIC]);
        format!("v{}-{:016x}", env!("CARGO_PKG_VERSION"), h as u64)
    })
}

/// Whether a folder is the folder of a build (in the store, or of the
/// layout before it under `.prom-cache/`).
fn is_build(name: &str) -> bool {
    name.strip_prefix('v')
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()) && rest.contains('-'))
}

/// A size as `PROM_STORE_LIMIT` takes it: a number, then `B`, `KB`, `MB`
/// or `GB` (powers of 1024; `K`, `M`, `G` too, any case), or `none`.
pub fn parse_size(text: &str) -> Option<Option<u64>> {
    let t = text.trim().to_ascii_lowercase();
    if matches!(t.as_str(), "none" | "off" | "unlimited") {
        return Some(None);
    }
    let split = t
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let n: f64 = num.parse().ok()?;
    let unit: u64 = match unit.trim() {
        "" | "b" => 1,
        "k" | "kb" => 1 << 10,
        "m" | "mb" => 1 << 20,
        "g" | "gb" => 1 << 30,
        _ => return None,
    };
    let bytes = n * unit as f64;
    (bytes.is_finite() && bytes >= 0.0 && bytes < u64::MAX as f64).then_some(Some(bytes as u64))
}

/// Called when an entry at `path` was read whole: its modification time
/// is set to now when it is older than [`REFRESH`].
pub(crate) fn used(path: &Path, meta: &std::fs::Metadata) {
    let now = SystemTime::now();
    let stale = meta
        .modified()
        .map_or(true, |m| now.duration_since(m).is_ok_and(|d| d > REFRESH));
    if stale {
        let _ = std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .and_then(|f| f.set_modified(now));
    }
}

/// The roots of the projects whose cache this process used.
static ROOTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Notes that this process used the cache of the project at `root`: if it
/// writes to the store, the project's `.prom-cache/` is cleared of the
/// layout before the store ([`finish`]).
pub(crate) fn used_by(root: &Path) {
    let mut roots = ROOTS.lock().unwrap_or_else(|e| e.into_inner());
    if !roots.iter().any(|r| r == root) {
        roots.push(root.to_path_buf());
    }
}

/// At the end of a `prom` command: the entries it made written to the
/// store, which is then swept when a sweep is due
/// ([`super::store::flush`]);
/// then, when it wrote any, the layout before the store removed from the
/// projects it used. Nothing when it made none.
pub fn finish() {
    let mut wrote = false;
    // Writing runs the selfhost programs, which may make entries of their
    // own (their machine code, where it is not linked into prom).
    for _ in 0..3 {
        crate::selfhost::wait_for_native_code();
        match super::store::flush() {
            Some(_) => wrote = true,
            None => break,
        }
    }
    if wrote {
        let roots = std::mem::take(&mut *ROOTS.lock().unwrap_or_else(|e| e.into_inner()));
        for root in roots {
            retire(&root);
        }
    }
}

/// Removes the layout before the store from `.prom-cache/` under `root`:
/// the folders of builds, the kinds that were directly under it, and the
/// note of its sweeps. The answers stay; so does anything else. The
/// folder itself goes when nothing is left in it.
pub fn retire(root: &Path) {
    let cache = root.join(DIR);
    let Ok(top) = std::fs::read_dir(&cache) else {
        return;
    };
    for e in top.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        if is_dir && (is_build(&name) || LEGACY.contains(&name.as_str())) {
            let _ = std::fs::remove_dir_all(e.path());
        } else if !is_dir && (name == STATE || name.starts_with(".tmp-")) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let _ = std::fs::remove_dir(&cache);
}

/// What a `.prom-cache/` holds, for `prom cache size`.
#[derive(Debug, Default)]
pub struct Usage {
    /// The layout before the store (`.prom-cache/<build>/`,
    /// `.prom-cache/ast/`…), and anything else that is not `answers/`:
    /// files, bytes.
    pub other: (u64, u64),
    /// `answers/`: files, bytes.
    pub answers: (u64, u64),
}

impl Usage {
    pub fn total_bytes(&self) -> u64 {
        self.other.1 + self.answers.1
    }
}

/// The files and bytes under `dir`, every level down.
fn tree_size(dir: &Path) -> (u64, u64) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    let mut n = (0, 0);
    for e in rd.flatten() {
        let Ok(t) = e.file_type() else { continue };
        if t.is_dir() {
            let (f, b) = tree_size(&e.path());
            n.0 += f;
            n.1 += b;
        } else if let Ok(m) = e.metadata() {
            n.0 += 1;
            n.1 += m.len();
        }
    }
    n
}

/// What the cache of the project at `root` holds.
pub fn usage(root: &Path) -> Usage {
    let cache = root.join(DIR);
    let mut u = Usage::default();
    let Ok(top) = std::fs::read_dir(&cache) else {
        return u;
    };
    for e in top.flatten() {
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        if is_dir && e.file_name() == super::answers::DIR {
            u.answers = tree_size(&e.path());
        } else if is_dir {
            let (f, b) = tree_size(&e.path());
            u.other.0 += f;
            u.other.1 += b;
        } else {
            u.other.0 += 1;
            u.other.1 += e.metadata().map_or(0, |m| m.len());
        }
    }
    u
}

/// Remove the cache of the project at `root`: everything in `.prom-cache/`
/// but `answers/`, or with `answers` everything. Returns the bytes
/// removed. A missing folder is not an error.
pub fn clear(root: &Path, answers: bool) -> std::io::Result<u64> {
    let cache = root.join(DIR);
    let top = match std::fs::read_dir(&cache) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut removed = 0;
    for e in top.flatten() {
        let path = e.path();
        if e.file_type()?.is_dir() {
            if !answers && e.file_name() == super::answers::DIR {
                continue;
            }
            removed += tree_size(&path).1;
            std::fs::remove_dir_all(&path)?;
        } else {
            removed += e.metadata().map_or(0, |m| m.len());
            std::fs::remove_file(&path)?;
        }
    }
    let _ = std::fs::remove_dir(&cache);
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("100MB"), Some(Some(100 << 20)));
        assert_eq!(parse_size(" 1.5 gb "), Some(Some(3 << 29)));
        assert_eq!(parse_size("500k"), Some(Some(500 << 10)));
        assert_eq!(parse_size("1234"), Some(Some(1234)));
        assert_eq!(parse_size("none"), Some(None));
        assert_eq!(parse_size("lots"), None);
        assert_eq!(parse_size("10TB"), None);
        assert_eq!(parse_size("-1"), None);
    }

    #[test]
    fn build_names() {
        assert!(is_build(build_name()));
        assert!(is_build("v0.1.0-0123456789abcdef"));
        for not in ["answers", "ast", "native", "v", "vx-1", "v1"] {
            assert!(!is_build(not), "{not}");
        }
    }

    #[test]
    fn the_layout_before_the_store_is_retired_but_the_answers() {
        let dir = std::env::temp_dir().join(format!("prom-retire-{}", std::process::id()));
        let cache = dir.join(DIR);
        for f in [
            "v0.16.0-0123456789abcdef/typed/ab/cd",
            "ast/ab/cd",
            "answers/x.json",
            "keep/me",
        ] {
            let p = cache.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"x").unwrap();
        }
        std::fs::write(cache.join(STATE), b"1 2 v").unwrap();
        retire(&dir);
        let mut left: Vec<String> = std::fs::read_dir(&cache)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["answers", "keep"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
