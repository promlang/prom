//! The store: what prom keeps by content, one for each user, shared by
//! every project, checkout and worktree (spec/system.md §15).
//!
//! Its layout, naming and writing entries, and collecting them are written
//! in prom (`selfhost/store.prom`). This module finds the store's folder,
//! names an entry as `store.prom` does (so that the reads on the way of
//! every command, in Rust, find what it wrote), makes an entry's bytes
//! (as it reads them, [`super::entry_bytes`]), and hands the entries a
//! command makes to `store.prom` on a thread of its own while the command
//! runs ([`write`]); when the command ends, [`flush`] waits for that
//! thread and has `store.prom` sweep the store if a sweep is due. A
//! command that made no entry runs nothing here.
//!
//! An entry is read where it is needed ([`super::read_entry`]): its line,
//! key, text and checksum checked, a damaged or foreign one a miss. An
//! entry made in this command and not written yet is read from memory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// The folder of the store under the user's cache of prom
/// ([`super::user_dir`]).
pub const DIR: &str = "store";

/// The size limit of the store when `PROM_STORE_LIMIT` is not set.
pub const DEFAULT_LIMIT: u64 = 1 << 30;

/// The store's folder: `store/` in the user's cache of prom, `None`
/// when there is none (`PROM_CACHE_DIR` set empty, no home folder,
/// WebAssembly). Found once in a process, and made [`resolved`].
pub fn dir() -> Option<&'static Path> {
    static DIR_FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR_FOUND
        .get_or_init(|| super::user_dir().map(|d| resolved(&d.join(DIR))))
        .as_deref()
}

/// `path` as `store.prom`'s writes check it (spec/system.md §17 S5): made
/// absolute (a relative `PROM_CACHE_DIR` is taken from the folder prom was
/// started in, where Rust reads entries, not from the project's folder,
/// where `store.prom` would take it), with the links of the deepest
/// folder of it that is there followed and the rest as it is. A write is
/// checked with its links followed against the folder granted, which is
/// not there before the first write: a link on the way (`/var` on macOS,
/// a short name like `RUNNER~1` on Windows) would otherwise refuse every
/// write. On Windows, without the `\\?\` that following links puts
/// before a disk, after which `/` does not part folders.
fn resolved(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut rest = vec![];
    let mut at = abs.as_path();
    loop {
        if let Ok(real) = at.canonicalize() {
            let mut out = without_verbatim(real);
            out.extend(rest.iter().rev());
            return out;
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                at = parent;
            }
            _ => return abs,
        }
    }
}

/// `p` without `\\?\` before a disk (Windows): `C:\…` again.
fn without_verbatim(p: PathBuf) -> PathBuf {
    #[cfg(windows)]
    if let Some(rest) = p.to_str().and_then(|s| s.strip_prefix(r"\\?\"))
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return PathBuf::from(rest);
    }
    p
}

/// The size limit: `PROM_STORE_LIMIT` (`500MB`, `2GB`, a number of bytes,
/// or `none`), [`DEFAULT_LIMIT`] when it is not set. `None` is no limit.
/// A value that cannot be read is the default, and is the result's second
/// part.
pub fn limit() -> (Option<u64>, Option<String>) {
    match std::env::var("PROM_STORE_LIMIT") {
        Ok(v) if !v.trim().is_empty() => match super::gc::parse_size(&v) {
            Some(l) => (l, None),
            None => (Some(DEFAULT_LIMIT), Some(v)),
        },
        _ => (Some(DEFAULT_LIMIT), None),
    }
}

/// The name of an entry: the BLAKE3 digest of its kind, key and text, each
/// after its length in bytes as LEB128 (`store.prom` `name_of`).
pub fn name(kind: &str, key: &str, text: &str) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    for part in [kind, key, text] {
        let mut n = part.len() as u64;
        loop {
            let low = (n & 0x7f) as u8;
            n >>= 7;
            if n == 0 {
                h.update(&[low]);
                break;
            }
            h.update(&[low | 0x80]);
        }
        h.update(part.as_bytes());
    }
    *h.finalize().as_bytes()
}

/// The BLAKE3 digest of `parts`, each after its length (as [`name`] takes
/// its three), as 64 hex digits: for keys made of a project's sources.
pub fn digest_hex(parts: &[&[u8]]) -> String {
    let mut h = blake3::Hasher::new();
    for p in parts {
        h.update(&(p.len() as u64).to_le_bytes());
        h.update(p);
    }
    hex(h.finalize().as_bytes())
}

/// 64 lowercase hex digits.
pub fn hex(d: &[u8; 32]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(64);
    for b in d {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// The file of the entry named `d` of `kind`:
/// `<store>/<build>/<kind>/<hh>/<62 hex digits>`, where `<build>` is the
/// folder of this build of prom ([`super::gc::build_name`]). An empty path
/// when there is no store: nothing is read from it, or written.
pub fn path_named(kind: &str, d: &[u8; 32]) -> PathBuf {
    let Some(dir) = dir() else {
        return PathBuf::new();
    };
    let h = hex(d);
    dir.join(super::gc::build_name())
        .join(kind)
        .join(&h[..2])
        .join(&h[2..])
}

/// The file of the entry of `kind` for `key` and `text` ([`name`],
/// [`path_named`]).
pub fn entry_path(kind: &str, key: &str, text: &str) -> PathBuf {
    match dir() {
        Some(_) => path_named(kind, &name(kind, key, text)),
        None => PathBuf::new(),
    }
}

/// An entry made in this process, not written yet: its file's bytes.
struct Pending {
    key: String,
    text: String,
    #[cfg(not(target_arch = "wasm32"))]
    entry: crate::value::Bytes,
}

/// The entries made in this process and not written yet, by their file.
/// One is let go of once it is written, so that a read meanwhile, on
/// another thread, still finds it.
static PENDING: Mutex<Option<HashMap<PathBuf, Arc<Pending>>>> = Mutex::new(None);

fn pending() -> std::sync::MutexGuard<'static, Option<HashMap<PathBuf, Arc<Pending>>>> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// The writer: the entries waiting for it, whether it is at work, and what
/// it wrote since the last [`flush`].
#[derive(Default)]
struct Writer {
    /// Each entry waiting, with its size.
    waiting: Vec<(PathBuf, usize)>,
    /// The writer threads at work.
    busy: usize,
    entries: i64,
    written: i64,
}

static WRITER: Mutex<Writer> = Mutex::new(Writer {
    waiting: Vec::new(),
    busy: 0,
    entries: 0,
    written: 0,
});

/// At most this many writer threads at once: large entries made together
/// (a project's modules) are written side by side.
const WRITERS: usize = 4;

/// A writer thread takes the entries waiting up to this many bytes, or
/// this many entries, at a time (at least one entry), so that the others
/// have some to take: writing a file and renaming it costs a tenth of a
/// millisecond or more whatever its size.
const BATCH: usize = 4 << 20;
const BATCH_ENTRIES: usize = 4;
static IDLE: std::sync::Condvar = std::sync::Condvar::new();

fn writer() -> std::sync::MutexGuard<'static, Writer> {
    WRITER.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keeps the entry at `path` (made by [`entry_path`]) for `key` and
/// `text`, and has it written: by `store.prom` `write_all`, on a thread of
/// its own, while the command goes on. The same entry made again replaces
/// it. Until it is written it is read from memory ([`pending_bytes`]).
pub(crate) fn write(path: &Path, key: &str, text: &str, payload: &[u8]) {
    if path.as_os_str().is_empty() {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let entry = crate::value::Bytes::new(super::entry_bytes(key, text, payload));
        let size = entry.as_slice().len();
        pending().get_or_insert_with(HashMap::new).insert(
            path.to_path_buf(),
            Arc::new(Pending {
                key: key.to_string(),
                text: text.to_string(),
                entry,
            }),
        );
        let mut w = writer();
        w.waiting.push((path.to_path_buf(), size));
        let queued: usize = w.waiting.iter().map(|(_, n)| n).sum();
        if w.busy == 0
            || (w.busy < WRITERS && (queued >= BATCH || w.waiting.len() >= BATCH_ENTRIES))
        {
            w.busy += 1;
            let started = crate::selfhost::spawn_large("prom-store", write_waiting);
            if started.is_err() {
                // No thread: written by another one, or by `flush`.
                w.busy -= 1;
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (key, text, payload);
}

/// The writer's thread: writes what waits, until nothing does.
#[cfg(not(target_arch = "wasm32"))]
fn write_waiting() {
    loop {
        let paths = {
            let mut w = writer();
            if w.waiting.is_empty() {
                w.busy -= 1;
                if w.busy == 0 {
                    IDLE.notify_all();
                }
                return;
            }
            let mut size = 0;
            let mut n = 0;
            while n < w.waiting.len() && (n == 0 || (size < BATCH && n < BATCH_ENTRIES)) {
                size += w.waiting[n].1;
                n += 1;
            }
            w.waiting.drain(..n).map(|(p, _)| p).collect::<Vec<_>>()
        };
        let (entries, written) = write_now(paths);
        let mut w = writer();
        w.entries += entries;
        w.written += written;
    }
}

/// Writes the entries at `paths` that are still waiting, with `store.prom`
/// `write_all`, and lets go of them: the entries and bytes written.
#[cfg(not(target_arch = "wasm32"))]
fn write_now(mut paths: Vec<PathBuf>) -> (i64, i64) {
    use crate::value::Value;
    let Some(dir) = dir() else {
        return (0, 0);
    };
    paths.sort();
    paths.dedup();
    let made: Vec<(PathBuf, Arc<Pending>)> = {
        let guard = pending();
        let Some(map) = guard.as_ref() else {
            return (0, 0);
        };
        paths
            .into_iter()
            .filter_map(|p| map.get(&p).cloned().map(|e| (p, e)))
            .collect()
    };
    let entries: Vec<Value> = made
        .iter()
        .filter_map(|(path, p)| {
            Some(crate::selfhost::record(vec![
                ("kind", Value::text(kind_of(path)?)),
                ("key", Value::text(p.key.as_str())),
                ("source", Value::text(p.text.as_str())),
                ("entry", Value::Bytes(p.entry.clone())),
            ]))
        })
        .collect();
    let out = crate::selfhost::store_run(
        "write_all",
        vec![
            ("store", Value::text(crate::runtime::system::prom_path(dir))),
            ("build", Value::text(super::gc::build_name())),
            ("entries", Value::list(entries)),
        ],
    );
    // Written, or not to be: let go of, unless made again meanwhile.
    if let Some(map) = pending().as_mut() {
        for (path, p) in &made {
            if map.get(path).is_some_and(|q| Arc::ptr_eq(p, q)) {
                map.remove(path);
            }
        }
    }
    match out {
        Ok(v) => (field(&v, "entries"), field(&v, "written")),
        Err(e) => {
            if std::env::var_os("PROM_STORE_STATS").is_some() {
                eprintln!("prom store: not written: {e}");
            }
            (0, 0)
        }
    }
}

/// The bytes of the entry at `path` made in this process and not written
/// yet, when it is for `key` and (unless `None`) `text`: as its file will
/// hold them.
pub(crate) fn pending_bytes(path: &Path, key: &str, text: Option<&str>) -> Option<Vec<u8>> {
    let guard = pending();
    let p = guard.as_ref()?.get(path)?;
    if p.key != key || text.is_some_and(|t| t != p.text) {
        return None;
    }
    #[cfg(not(target_arch = "wasm32"))]
    return Some(p.entry.as_slice().to_vec());
    #[cfg(target_arch = "wasm32")]
    None
}

/// Whether an entry at `path` was made in this process and is not written
/// yet.
pub(crate) fn is_pending(path: &Path) -> bool {
    pending().as_ref().is_some_and(|m| m.contains_key(path))
}

/// The kind of the entry at `path`: `<store>/<build>/<kind>/<hh>/<rest>`.
fn kind_of(path: &Path) -> Option<String> {
    Some(
        path.parent()?
            .parent()?
            .file_name()?
            .to_string_lossy()
            .into_owned(),
    )
}

/// What [`flush`] did, for `PROM_STORE_STATS` and tests.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Flushed {
    pub entries: i64,
    pub written: i64,
    pub swept: bool,
    pub removed: i64,
    pub left: i64,
}

/// Waits until the entries made in this process ([`write`]) are written,
/// then has `store.prom` `settle` the store: a sweep when one is due.
/// Nothing when none was made. An entry that could not be written is left
/// out: the next command that needs it makes it again.
pub fn flush() -> Option<Flushed> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use crate::value::Value;
        let started = std::time::Instant::now();
        let (entries, written) = {
            let mut w = writer();
            while w.busy > 0 {
                w = IDLE.wait(w).unwrap_or_else(|e| e.into_inner());
            }
            // What no thread took (none could be started).
            let left: Vec<PathBuf> = w.waiting.drain(..).map(|(p, _)| p).collect();
            if !left.is_empty() {
                let (n, b) = write_now(left);
                w.entries += n;
                w.written += b;
            }
            (
                std::mem::take(&mut w.entries),
                std::mem::take(&mut w.written),
            )
        };
        let waited = started.elapsed();
        if entries == 0 {
            return None;
        }
        let dir = dir()?;
        let limit = match limit().0 {
            Some(l) => i64::try_from(l).unwrap_or(i64::MAX),
            None => -1,
        };
        let out = crate::selfhost::store_run(
            "settle",
            vec![
                ("store", Value::text(crate::runtime::system::prom_path(dir))),
                ("build", Value::text(super::gc::build_name())),
                ("written", Value::Int(written)),
                ("limit", Value::Int(limit)),
            ],
        );
        let got = match out {
            Ok(v) => Flushed {
                entries,
                written,
                swept: matches!(record_field(&v, "ran"), Some(Value::Bool(true))),
                removed: field(&v, "removed"),
                left: field(&v, "left"),
            },
            Err(e) => {
                if std::env::var_os("PROM_STORE_STATS").is_some() {
                    eprintln!("prom store: not settled: {e}");
                }
                Flushed {
                    entries,
                    written,
                    ..Flushed::default()
                }
            }
        };
        if std::env::var_os("PROM_STORE_STATS").is_some() {
            eprintln!(
                "prom store: {} entries written ({} bytes); waited {} us, settled in {} us{}",
                got.entries,
                got.written,
                waited.as_micros(),
                (started.elapsed() - waited).as_micros(),
                if got.swept {
                    format!(
                        "; swept: {} files removed, {} bytes left",
                        got.removed, got.left
                    )
                } else {
                    String::new()
                }
            );
        }
        Some(got)
    }
    #[cfg(target_arch = "wasm32")]
    None
}

/// Field `f` of the record `v`.
#[cfg(not(target_arch = "wasm32"))]
fn record_field(v: &crate::value::Value, f: &str) -> Option<crate::value::Value> {
    match v {
        crate::value::Value::Record(r) => r.get(f).cloned(),
        _ => None,
    }
}

/// The integer field `f` of the record `v`, 0 when it has none.
#[cfg(not(target_arch = "wasm32"))]
fn field(v: &crate::value::Value, f: &str) -> i64 {
    match record_field(v, f) {
        Some(crate::value::Value::Int(n)) => n,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_blake3_of_each_part_after_its_length() {
        let mut framed = vec![];
        for part in ["typed", "k", "text"] {
            framed.push(part.len() as u8);
            framed.extend_from_slice(part.as_bytes());
        }
        assert_eq!(
            name("typed", "k", "text"),
            *blake3::hash(&framed).as_bytes()
        );
        // A length of 200 takes two bytes.
        let long = "x".repeat(200);
        let mut framed = vec![1, b'a', 0, 200, 1];
        framed.extend_from_slice(long.as_bytes());
        assert_eq!(name("a", "", &long), *blake3::hash(&framed).as_bytes());
        assert_ne!(name("a", "bc", ""), name("a", "b", "c"));
    }
}
