//! Keeping `.prom-cache/` clean and small.
//!
//! - **One folder per build.** Entries go in `.prom-cache/<build>/<kind>/`,
//!   where `<build>` names the version and build of prom
//!   ([`build_name`]). Another build never reads them, so a sweep can
//!   remove another build's folder in one go, once it has not been used
//!   for [`GRACE`] (two builds used side by side, an installed prom and a
//!   development one, do not clear each other's entries). The folders of
//!   the layout before (`.prom-cache/ast/` and the other kinds directly
//!   under `.prom-cache/`) are removed by the first sweep.
//! - **Last use.** An entry's modification time is the last time it was
//!   written or read: a read sets it again when it is older than
//!   [`REFRESH`], so a warm run costs no more than reading its entries.
//! - **A size limit.** [`limit`]: 100 MB by default, `PROM_CACHE_LIMIT`
//!   otherwise. When a sweep finds more, it removes the entries used least
//!   recently until what is left is at most four fifths of the limit.
//! - **When.** Never in a run that only reads the cache. After a `prom`
//!   command that wrote entries ([`finish`]), a sweep runs when the last
//!   one was more than [`INTERVAL`] ago or by another build of prom, or
//!   when what it left plus what was written since is over the limit;
//!   otherwise only that count is updated (`.prom-cache/sweep`).
//! - `answers/` (`prom run --reuse-answers`) is the user's: no sweep
//!   touches it, and it is not counted against the limit.
//!
//! Removing an entry while another `prom` reads it is safe: the reader
//! has the whole file or none (a miss). Every failure (a file in use, a
//! folder that cannot be written) is ignored: the cache never changes a
//! result.

use super::{DIR, MAGIC, build_key, hash128};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

/// An entry read that was last written or read longer ago than this has
/// its modification time set again.
pub const REFRESH: Duration = Duration::from_secs(10 * 60);
/// Another build's folder is removed once none of its entries has been
/// used for this long.
pub const GRACE: Duration = Duration::from_secs(60 * 60);
/// The most time between two sweeps of a cache that is written to.
pub const INTERVAL: Duration = Duration::from_secs(60 * 60);
/// A file being written (`.tmp-…`) older than this was left by a process
/// that stopped: a sweep removes it.
const TMP_AGE: Duration = Duration::from_secs(60 * 60);
/// The size limit when `PROM_CACHE_LIMIT` is not set.
pub const DEFAULT_LIMIT: u64 = 100 << 20;
/// The kinds of entries of the layout before the folder of each build.
const LEGACY: &[&str] = &["ast", "selfhost", "selfhost-typed", "typed", "native"];
/// The file where a sweep notes when it ran and how much it left.
const STATE: &str = "sweep";

/// The folder of this build's entries under `.prom-cache/`:
/// `v<version>-<hash of the build key and the format of entries>`.
pub fn build_name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let h = hash128(&[build_key().as_bytes(), MAGIC]);
        format!("v{}-{:016x}", env!("CARGO_PKG_VERSION"), h as u64)
    })
}

/// `.prom-cache/<build>/` under the project root `root`.
pub fn build_folder(root: &Path) -> PathBuf {
    root.join(DIR).join(build_name())
}

/// Whether a folder of `.prom-cache/` is the folder of a build.
fn is_build(name: &str) -> bool {
    name.strip_prefix('v')
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()) && rest.contains('-'))
}

/// The size limit: `PROM_CACHE_LIMIT` (`500KB`, `100MB`, `2GB`, a number
/// of bytes, or `none`), [`DEFAULT_LIMIT`] when it is not set. `None` is
/// no limit. A value that cannot be read is the default, and is the
/// error of the result's second part.
pub fn limit() -> (Option<u64>, Option<String>) {
    match std::env::var("PROM_CACHE_LIMIT") {
        Ok(v) if !v.trim().is_empty() => match parse_size(&v) {
            Some(l) => (l, None),
            None => (Some(DEFAULT_LIMIT), Some(v)),
        },
        _ => (Some(DEFAULT_LIMIT), None),
    }
}

/// A size as `PROM_CACHE_LIMIT` takes it: a number, then `B`, `KB`, `MB`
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

/// The bytes written in this process, by cache folder (`.prom-cache/`).
static WRITTEN: Mutex<Vec<(PathBuf, u64)>> = Mutex::new(Vec::new());

/// Called when an entry of `bytes` was written at `path`
/// (`.prom-cache/<build>/<kind>/<xx>/<rest>`).
pub(crate) fn written(path: &Path, bytes: u64) {
    let Some(cache) = path.ancestors().nth(4) else {
        return;
    };
    let mut w = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    match w.iter_mut().find(|(d, _)| d == cache) {
        Some((_, n)) => *n += bytes,
        None => w.push((cache.to_path_buf(), bytes)),
    }
}

/// At the end of a `prom` command: for each cache it wrote to, a sweep
/// when one is due (see the module), else the count of what it holds
/// brought up to date. Nothing when it wrote nothing.
pub fn finish() {
    let written = std::mem::take(&mut *WRITTEN.lock().unwrap_or_else(|e| e.into_inner()));
    if written.is_empty() {
        return;
    }
    let (limit, _) = limit();
    for (cache, bytes) in written {
        let now = secs(SystemTime::now());
        let due = match read_state(&cache) {
            None => true,
            Some((at, total, build)) => {
                let total = total.saturating_add(bytes);
                if build != build_name()
                    || now.saturating_sub(at) >= INTERVAL.as_secs()
                    || limit.is_some_and(|l| total > l)
                {
                    true
                } else {
                    write_state(&cache, at, total);
                    false
                }
            }
        };
        if due {
            sweep(&cache, limit);
        }
    }
}

fn secs(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// When the last sweep of `cache` ran, how many bytes it counted then
/// (with those written since), and the build of prom that ran it.
fn read_state(cache: &Path) -> Option<(u64, u64, String)> {
    let text = std::fs::read_to_string(cache.join(STATE)).ok()?;
    let mut words = text.split_whitespace();
    let at = words.next()?.parse().ok()?;
    let total = words.next()?.parse().ok()?;
    Some((at, total, words.next()?.to_string()))
}

fn write_state(cache: &Path, at: u64, total: u64) {
    let tmp = cache.join(format!(".tmp-{STATE}-{}", std::process::id()));
    if std::fs::write(&tmp, format!("{at} {total} {}\n", build_name())).is_err()
        || std::fs::rename(&tmp, cache.join(STATE)).is_err()
    {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// An entry file found by a sweep.
struct Entry {
    path: PathBuf,
    bytes: u64,
    used: SystemTime,
}

/// The entry files (and files being written) under a build's folder:
/// `<kind>/<xx>/<rest>`.
fn walk_build(dir: &Path, out: &mut Vec<Entry>) {
    let Ok(kinds) = std::fs::read_dir(dir) else {
        return;
    };
    for kind in kinds.flatten() {
        let Ok(subs) = std::fs::read_dir(kind.path()) else {
            continue;
        };
        for sub in subs.flatten() {
            let Ok(files) = std::fs::read_dir(sub.path()) else {
                continue;
            };
            for f in files.flatten() {
                let Ok(meta) = f.metadata() else { continue };
                if !meta.is_file() {
                    continue;
                }
                out.push(Entry {
                    path: f.path(),
                    bytes: meta.len(),
                    used: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                });
            }
        }
    }
}

/// Sweep the cache folder `cache` (a `.prom-cache/`): remove the layout
/// before, other builds' folders unused for [`GRACE`], files left half
/// written, and, over `limit`, the entries used least recently, down to
/// four fifths of it. Returns the bytes left (`answers/` not counted).
pub fn sweep(cache: &Path, limit: Option<u64>) -> u64 {
    let now = SystemTime::now();
    let age = |t: SystemTime| now.duration_since(t).unwrap_or_default();
    let Ok(top) = std::fs::read_dir(cache) else {
        return 0;
    };
    let mut entries = vec![];
    for e in top.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !e.file_type().is_ok_and(|t| t.is_dir()) || name == super::answers::DIR {
            continue;
        }
        let path = e.path();
        if LEGACY.contains(&name.as_str()) {
            let _ = std::fs::remove_dir_all(&path);
            continue;
        }
        if !is_build(&name) {
            continue;
        }
        let mut found = vec![];
        walk_build(&path, &mut found);
        if name != build_name() {
            let last = found
                .iter()
                .map(|f| f.used)
                .max()
                .or_else(|| e.metadata().and_then(|m| m.modified()).ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            if age(last) > GRACE {
                let _ = std::fs::remove_dir_all(&path);
                continue;
            }
        }
        entries.extend(found);
    }
    // Files being written by a process that stopped.
    entries.retain(|f| {
        let tmp = f
            .path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with(".tmp-"));
        if tmp && age(f.used) > TMP_AGE {
            let _ = std::fs::remove_file(&f.path);
            return false;
        }
        true
    });
    let mut total: u64 = entries.iter().map(|f| f.bytes).sum();
    if let Some(limit) = limit.filter(|&l| total > l) {
        let low = limit / 5 * 4;
        entries.sort_by_key(|f| f.used);
        for f in &entries {
            if total <= low {
                break;
            }
            if std::fs::remove_file(&f.path).is_ok() {
                total -= f.bytes;
                // The folders it leaves empty; not one that is not.
                if let Some(sub) = f.path.parent()
                    && std::fs::remove_dir(sub).is_ok()
                    && let Some(kind) = sub.parent()
                {
                    let _ = std::fs::remove_dir(kind);
                }
            }
        }
    }
    write_state(cache, secs(now), total);
    total
}

/// What a `.prom-cache/` holds, for `prom cache size`.
#[derive(Debug, Default)]
pub struct Usage {
    /// This build's entries by kind: name, files, bytes.
    pub kinds: Vec<(String, u64, u64)>,
    /// Other builds' folders: how many, files, bytes.
    pub other_builds: (u64, u64, u64),
    /// The layout before (`.prom-cache/ast/`…), and anything else that
    /// is not `answers/`: files, bytes.
    pub other: (u64, u64),
    /// `answers/`: files, bytes.
    pub answers: (u64, u64),
}

impl Usage {
    /// Every byte but the answers'.
    pub fn cache_bytes(&self) -> u64 {
        self.kinds.iter().map(|k| k.2).sum::<u64>() + self.other_builds.2 + self.other.1
    }

    pub fn total_bytes(&self) -> u64 {
        self.cache_bytes() + self.answers.1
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
        let name = e.file_name().to_string_lossy().into_owned();
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        if !is_dir {
            if name != STATE {
                u.other.0 += 1;
                u.other.1 += e.metadata().map_or(0, |m| m.len());
            }
            continue;
        }
        if name == super::answers::DIR {
            u.answers = tree_size(&e.path());
        } else if name == build_name() {
            let Ok(kinds) = std::fs::read_dir(e.path()) else {
                continue;
            };
            for k in kinds.flatten() {
                let (f, b) = tree_size(&k.path());
                u.kinds
                    .push((k.file_name().to_string_lossy().into_owned(), f, b));
            }
        } else if is_build(&name) {
            let (f, b) = tree_size(&e.path());
            u.other_builds.0 += 1;
            u.other_builds.1 += f;
            u.other_builds.2 += b;
        } else {
            let (f, b) = tree_size(&e.path());
            u.other.0 += f;
            u.other.1 += b;
        }
    }
    u.kinds.sort();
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
    if answers {
        let _ = std::fs::remove_dir(&cache);
    }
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
}
