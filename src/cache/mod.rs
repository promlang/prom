//! Caching what the lexer and the parser give for a file, by its content.
//!
//! - In memory ([`ParseCache::memory`]), for `prom lsp`: the tree of every
//!   file whose text has not changed since the last check is used again,
//!   shared, without reading it again.
//! - On disk ([`ParseCache::disk`]), for `prom check`, `run` and `test`: in
//!   `.prom-cache/ast/` under the project root, one file per source text.
//!   `prom check --selfhost` also keeps there what the prom parser gives
//!   for each file (`.prom-cache/selfhost/`, see [`SelfhostCache`]).
//! - Built into the binary ([`ParseCache::prebuilt`]), for the selfhost
//!   programs: `build.rs` reads them when prom is built.
//!
//! An entry on disk is found by a hash of its key and of the source text,
//! and holds both in full: the key is the prom version and a fingerprint of
//! the sources prom was built from (`build.rs`), and for `--selfhost` a
//! hash of the selfhost programs. An entry is used only when its key and
//! source text are exactly those wanted and its checksum is right; anything
//! else (a missing, unreadable, cut or corrupt file, another version) is a
//! miss, and the file is read again and its entry written again. Entries
//! are written to a file of their own first and then renamed into place, so
//! a reader, or another `prom` at the same time, sees a whole entry or
//! none. Deleting `.prom-cache/` is always safe.
//!
//! Tokens are not kept: nothing reads them after the parser has.

pub mod answers;
mod ast_codec;
pub(crate) mod bytes;
#[cfg(not(target_arch = "wasm32"))]
mod value_codec;

use crate::ast::File;
use crate::diag::Diagnostic;
use crate::span::FileId;
use crate::{lexer, parser};
use bytes::{FNV_START, fnv};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// The folder of the cache, under the project root.
pub const DIR: &str = ".prom-cache";

/// What every entry's key starts with: the version of prom and the
/// fingerprint of the sources it was built from.
pub fn build_key() -> String {
    format!(
        "prom {} sources {}",
        env!("CARGO_PKG_VERSION"),
        env!("PROM_SOURCE_HASH")
    )
}

/// The tree of a file and its syntax errors (lexer, then parser).
pub type Parsed = (Arc<File>, Vec<Diagnostic>);

/// Read a file with the lexer and the parser, without a cache.
pub fn parse(file: FileId, text: &str) -> (File, Vec<Diagnostic>) {
    let (tokens, mut diags) = lexer::lex(file, text);
    let (ast, mut more) = parser::parse(tokens);
    diags.append(&mut more);
    (ast, diags)
}

enum Mode {
    Off,
    Memory,
    Disk,
    Unread,
    Prebuilt(&'static [u8]),
}

/// Where the trees of files are kept between reads; see the module.
pub struct ParseCache {
    mode: Mode,
    /// The key of entries on disk; [`build_key`] but in tests.
    key: String,
    memory: Mutex<HashMap<(u64, FileId), MemoryEntry>>,
    hits: AtomicUsize,
    misses: AtomicUsize,
}

struct MemoryEntry {
    text: String,
    parsed: Parsed,
    /// Read since the last [`ParseCache::sweep`].
    used: bool,
}

impl Default for ParseCache {
    fn default() -> Self {
        ParseCache::off()
    }
}

impl ParseCache {
    fn new(mode: Mode) -> Self {
        ParseCache {
            mode,
            key: build_key(),
            memory: Mutex::default(),
            hits: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
        }
    }

    /// No cache: every file is read again.
    pub fn off() -> Self {
        ParseCache::new(Mode::Off)
    }

    /// No file is read: every tree is empty, with no syntax errors. For
    /// `--selfhost`, where the trees come from the parser written in prom.
    pub fn unread() -> Self {
        ParseCache::new(Mode::Unread)
    }

    /// Trees read when prom was built (`selfhost.ast`, written by
    /// `build.rs`): each tree is used for exactly the text it was read
    /// from; any other text is read as with [`ParseCache::off`].
    pub fn prebuilt(trees: &'static [u8]) -> Self {
        ParseCache::new(Mode::Prebuilt(trees))
    }

    /// Kept in this process (`prom lsp`).
    pub fn memory() -> Self {
        ParseCache::new(Mode::Memory)
    }

    /// Kept in `.prom-cache/` under the project root (`prom check`). Where
    /// there is no disk (WebAssembly), the same as [`ParseCache::off`].
    pub fn disk() -> Self {
        if cfg!(target_arch = "wasm32") {
            ParseCache::off()
        } else {
            ParseCache::new(Mode::Disk)
        }
    }

    /// [`ParseCache::disk`] with another key, as a new version of prom
    /// would have: for tests.
    pub fn disk_with_key(key: &str) -> Self {
        let mut c = ParseCache::disk();
        c.key = key.to_string();
        c
    }

    /// How many files were found in the cache, and how many were read.
    pub fn stats(&self) -> (usize, usize) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }

    /// The tree and syntax errors of `text`, the file `file` of the project
    /// at `root`, from the cache when it has them.
    pub fn parse(&self, root: &Path, file: FileId, text: &str) -> Parsed {
        match self.mode {
            Mode::Off => {
                let (ast, diags) = parse(file, text);
                (Arc::new(ast), diags)
            }
            Mode::Memory => self.in_memory(file, text),
            Mode::Disk => self.on_disk(root, file, text),
            Mode::Unread => (Arc::new(File::default()), vec![]),
            Mode::Prebuilt(trees) => {
                if let Some((ast, diags)) =
                    prebuilt_tree(trees, text).and_then(|t| ast_codec::decode(file, t))
                {
                    self.hits.fetch_add(1, Ordering::Relaxed);
                    return (Arc::new(ast), diags);
                }
                self.misses.fetch_add(1, Ordering::Relaxed);
                let (ast, diags) = parse(file, text);
                (Arc::new(ast), diags)
            }
        }
    }

    fn in_memory(&self, file: FileId, text: &str) -> Parsed {
        // The tree holds the file's id in its spans, so the id is part of
        // the key: in a project whose files did not change, it is the same.
        let key = (fnv(FNV_START, text.as_bytes()), file);
        let mut memory = self.memory.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = memory.get_mut(&key)
            && e.text == text
        {
            e.used = true;
            self.hits.fetch_add(1, Ordering::Relaxed);
            return (e.parsed.0.clone(), e.parsed.1.clone());
        }
        drop(memory);
        self.misses.fetch_add(1, Ordering::Relaxed);
        let (ast, diags) = parse(file, text);
        let parsed = (Arc::new(ast), diags);
        let entry = MemoryEntry {
            text: text.to_string(),
            parsed: (parsed.0.clone(), parsed.1.clone()),
            used: true,
        };
        self.memory
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, entry);
        parsed
    }

    /// Forget the files not read since the last sweep, so an editor's old
    /// versions of a file do not pile up.
    pub fn sweep(&self) {
        let mut memory = self.memory.lock().unwrap_or_else(|e| e.into_inner());
        memory.retain(|_, e| std::mem::take(&mut e.used));
    }

    /// How many trees are kept in memory.
    pub fn len(&self) -> usize {
        self.memory.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn on_disk(&self, root: &Path, file: FileId, text: &str) -> Parsed {
        let path = entry_path(root, "ast", &self.key, text);
        if let Some(payload) = read_entry(&path, &self.key, text)
            && let Some((ast, diags)) = ast_codec::decode(file, &payload)
        {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return (Arc::new(ast), diags);
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let (ast, diags) = parse(file, text);
        if let Some(payload) = ast_codec::encode(file, &ast, &diags) {
            write_entry(&path, &self.key, text, &payload);
        }
        (Arc::new(ast), diags)
    }
}

/// The bytes of the tree of `text` in `trees` (see `build.rs`: the number
/// of files, then each text and its tree), if it has one.
fn prebuilt_tree<'a>(trees: &'a [u8], text: &str) -> Option<&'a [u8]> {
    let mut r = bytes::Reader::new(trees);
    for _ in 0..r.len()? {
        let n = r.len()?;
        let same = r.bytes(n)? == text.as_bytes();
        let n = r.len()?;
        let tree = r.bytes(n)?;
        if same {
            return Some(tree);
        }
    }
    None
}

/// Whether two trees of the file `file` are the same, span for span: their
/// bytes in the parse cache are.
pub fn same_tree(file: FileId, a: &File, b: &File) -> bool {
    match (
        ast_codec::encode(file, a, &[]),
        ast_codec::encode(file, b, &[]),
    ) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// What the prom parser (`parser.read_of`) gives for each file, kept in
/// `.prom-cache/selfhost/` for `prom check --selfhost`. The key adds a hash
/// of the selfhost programs built into prom to [`build_key`].
#[cfg(not(target_arch = "wasm32"))]
pub struct SelfhostCache {
    dir: PathBuf,
    key: String,
    hits: AtomicUsize,
    misses: AtomicUsize,
}

#[cfg(not(target_arch = "wasm32"))]
impl SelfhostCache {
    /// The cache of the project at `root`; `selfhost` is a hash of the
    /// selfhost sources.
    pub fn new(root: &Path, selfhost: u64) -> Self {
        Self::with_key(root, &format!("{} selfhost {selfhost:016x}", build_key()))
    }

    /// With another key, as another version of prom would have: for tests.
    pub fn with_key(root: &Path, key: &str) -> Self {
        SelfhostCache {
            dir: root.to_path_buf(),
            key: key.to_string(),
            hits: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
        }
    }

    pub fn get(&self, source: &str) -> Option<crate::value::Value> {
        let path = entry_path(&self.dir, "selfhost", &self.key, source);
        let v = read_entry(&path, &self.key, source).and_then(|p| value_codec::decode(&p));
        match v {
            Some(_) => self.hits.fetch_add(1, Ordering::Relaxed),
            None => self.misses.fetch_add(1, Ordering::Relaxed),
        };
        v
    }

    pub fn put(&self, source: &str, v: &crate::value::Value) {
        let path = entry_path(&self.dir, "selfhost", &self.key, source);
        write_entry(&path, &self.key, source, &value_codec::encode(v));
    }

    /// How many files were found in the cache, and how many were not.
    pub fn stats(&self) -> (usize, usize) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }
}

/// A hash of some text, for keys: two FNV-1a hashes from different starts.
pub fn hash128(parts: &[&[u8]]) -> u128 {
    let mut a = FNV_START;
    let mut b = 0x6c62_272e_07bb_0142;
    for p in parts {
        a = fnv(a, &(p.len() as u64).to_le_bytes());
        a = fnv(a, p);
        b = fnv(b, &(p.len() as u64).to_le_bytes());
        b = fnv(b, p);
    }
    (u128::from(a) << 64) | u128::from(b)
}

/// The user's own cache of prom, for what is the same whatever project is
/// worked on: `PROM_CACHE_DIR` when set (empty: none), else the platform's
/// cache folder (`~/Library/Caches/prom` on macOS, `%LOCALAPPDATA%\prom` on
/// Windows, `$XDG_CACHE_HOME/prom` or `~/.cache/prom` elsewhere). Entries
/// go in `.prom-cache/` there, as under a project root. `None` when there
/// is no such folder (no home, WebAssembly).
pub fn user_dir() -> Option<PathBuf> {
    if cfg!(target_arch = "wasm32") {
        return None;
    }
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(v) = std::env::var_os("PROM_CACHE_DIR") {
        return (!v.is_empty()).then(|| PathBuf::from(v));
    }
    if cfg!(target_os = "macos") {
        return var("HOME").map(|h| h.join("Library").join("Caches").join("prom"));
    }
    if cfg!(windows) {
        return var("LOCALAPPDATA").map(|d| d.join("prom"));
    }
    var("XDG_CACHE_HOME")
        .or_else(|| var("HOME").map(|h| h.join(".cache")))
        .map(|d| d.join("prom"))
}

/// The file of an entry: `.prom-cache/<kind>/<hash>`. The first two digits
/// of the hash are a folder, so no folder gets too many files.
pub(crate) fn entry_path(root: &Path, kind: &str, key: &str, text: &str) -> PathBuf {
    let h = hash128(&[kind.as_bytes(), key.as_bytes(), text.as_bytes()]);
    let name = format!("{h:032x}");
    root.join(DIR).join(kind).join(&name[..2]).join(&name[2..])
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
const MAGIC: &[u8] = b"prom-cache 1\n";

/// An entry: the magic line, the key, the source text, a checksum of the
/// payload, then the payload.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn entry_bytes(key: &str, text: &str, payload: &[u8]) -> Vec<u8> {
    let mut w = bytes::Writer::default();
    w.buf.extend_from_slice(MAGIC);
    w.str(key);
    w.str(text);
    w.buf
        .extend_from_slice(&fnv(FNV_START, payload).to_le_bytes());
    w.buf.extend_from_slice(payload);
    w.buf
}

/// The payload of an entry, if it is whole and is for `key` and `text`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn entry_payload<'a>(bytes: &'a [u8], key: &str, text: &str) -> Option<&'a [u8]> {
    let rest = bytes.strip_prefix(MAGIC)?;
    let mut r = bytes::Reader::new(rest);
    if r.str()? != key || r.str()? != text {
        return None;
    }
    let sum = u64::from_le_bytes(r.bytes(8)?.try_into().ok()?);
    let payload = r.rest();
    (fnv(FNV_START, payload) == sum).then_some(payload)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_entry(path: &Path, key: &str, text: &str) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    entry_payload(&bytes, key, text).map(<[u8]>::to_vec)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn read_entry(_: &Path, _: &str, _: &str) -> Option<Vec<u8>> {
    None
}

/// Write an entry so that it appears whole or not at all: to a file of
/// its own in the same folder, then renamed into place. Any failure (a
/// folder that cannot be written, a full disk) leaves no entry, silently.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn write_entry(path: &Path, key: &str, text: &str, payload: &[u8]) {
    use std::io::Write;
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let tmp = dir.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let written = std::fs::File::create(&tmp).and_then(|mut f| {
        f.write_all(&entry_bytes(key, text, payload))?;
        f.flush()
    });
    if written.is_err() || std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn write_entry(_: &Path, _: &str, _: &str, _: &[u8]) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_is_read_only_for_its_key_and_text() {
        let e = entry_bytes("k", "text", b"payload");
        assert_eq!(entry_payload(&e, "k", "text"), Some(&b"payload"[..]));
        assert_eq!(entry_payload(&e, "k2", "text"), None);
        assert_eq!(entry_payload(&e, "k", "text2"), None);
        for cut in 0..e.len() {
            assert_eq!(entry_payload(&e[..cut], "k", "text"), None);
        }
        let mut bad = e.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(entry_payload(&bad, "k", "text"), None);
    }

    #[test]
    fn memory_keeps_a_tree_until_it_is_not_used() {
        let c = ParseCache::memory();
        let root = Path::new("");
        let a = c.parse(root, FileId(0), "flow a:\n  finish\n");
        let b = c.parse(root, FileId(0), "flow a:\n  finish\n");
        assert!(Arc::ptr_eq(&a.0, &b.0));
        assert_eq!(c.stats(), (1, 1));
        // Another id is another tree: its spans differ.
        c.parse(root, FileId(1), "flow a:\n  finish\n");
        assert_eq!(c.stats(), (1, 2));
        c.sweep();
        assert_eq!(c.len(), 2);
        c.parse(root, FileId(0), "flow a:\n  finish\n");
        c.sweep();
        assert_eq!(c.len(), 1);
    }
}
