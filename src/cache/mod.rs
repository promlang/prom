//! Caching what the lexer and the parser give for a file, by its content.
//!
//! - In memory ([`ParseCache::memory`]), for `prom lsp`: the tree of every
//!   file whose text has not changed since the last check is used again,
//!   shared, without reading it again.
//! - On disk ([`ParseCache::disk`]), for `prom check`, `run` and `test`: in
//!   `.prom-cache/ast/` under the project root, one file per source text.
//!   `prom check --selfhost` also keeps there what the prom parser gives
//!   for each file (`.prom-cache/selfhost/`, see [`SelfhostCache`]; on the
//!   typed engines `.prom-cache/selfhost-typed/`, typed images that load
//!   straight into typed memory, spec/typed.md §6.11).
//! - Built into the binary ([`ParseCache::prebuilt`]), for the selfhost
//!   programs: `build.rs` reads them when prom is built.
//!
//! Entries on disk are kept in a folder of the build of prom that wrote
//! them (`.prom-cache/<build>/<kind>/`), which keeps the cache clean and
//! small: another build's folder, and the entries used least recently
//! when the cache is over its size limit, are removed now and then, never
//! in a run that only reads the cache ([`gc`]).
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
pub(crate) mod ast_codec;
pub(crate) mod bytes;
#[cfg(not(target_arch = "wasm32"))]
pub mod gc;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) mod value_codec;

use crate::ast::File;
use crate::diag::Diagnostic;
use crate::span::FileId;
use crate::{lexer, parser};
use bytes::{FNV_START, fnv, sum};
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

/// Read a file with the lexer and the parser written in prom, without a
/// cache (spec/typed.md §6.60), the browser playground included (§6.59);
/// with the Rust ones while prom is built, where nothing reads a file this
/// way (they stop the build if it does).
pub fn parse(file: FileId, text: &str) -> (File, Vec<Diagnostic>) {
    #[cfg(not(prom_stage0))]
    return crate::selfhost::parse(file, text);
    #[cfg(prom_stage0)]
    return parse_rust(file, text);
}

/// Read a file with the Rust lexer and parser, without a cache:
/// `--rust-frontend`, kept for one release (spec/typed.md §6.60).
pub fn parse_rust(file: FileId, text: &str) -> (File, Vec<Diagnostic>) {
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
    /// Files are read with the Rust lexer and parser ([`parse_rust`],
    /// [`ParseCache::rust`]), else with the ones written in prom
    /// ([`parse`]).
    rust: bool,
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
            rust: false,
            key: build_key(),
            memory: Mutex::default(),
            hits: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
        }
    }

    /// The same cache, reading files with the Rust lexer and parser:
    /// `--rust-frontend` and `PROM_FRONTEND=rust`, kept for one release
    /// (spec/typed.md §6.60). Its entries on disk are kept apart from those
    /// of the parser written in prom.
    pub fn rust(mut self) -> Self {
        self.rust = true;
        self.key.push_str(" rust");
        self
    }

    /// A file's tree and syntax errors, read by this cache's parser.
    fn read(&self, file: FileId, text: &str) -> (File, Vec<Diagnostic>) {
        match self.rust {
            true => parse_rust(file, text),
            false => parse(file, text),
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
    /// from (found by a hash of it); there is no other text.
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
                let (ast, diags) = self.read(file, text);
                (Arc::new(ast), diags)
            }
            Mode::Memory => self.in_memory(file, text),
            Mode::Disk => self.on_disk(root, file, text),
            Mode::Unread => (Arc::new(File::default()), vec![]),
            Mode::Prebuilt(trees) => {
                let parts = prebuilt_parts(trees, text).unwrap_or_default();
                let decoded: Option<Vec<_>> =
                    parts.iter().map(|p| ast_codec::decode(file, p)).collect();
                if let Some(decoded) = decoded.filter(|d| !d.is_empty()) {
                    self.hits.fetch_add(1, Ordering::Relaxed);
                    let (ast, diags) = joined(decoded);
                    return (Arc::new(ast), diags);
                }
                // Only the selfhost programs are read from trees built into
                // prom, every one of their texts with its tree: a text
                // without one is a broken build.
                panic!(
                    "a text without a tree built into prom ({} bytes)",
                    text.len()
                )
            }
        }
    }

    /// For a cache of trees built into prom ([`ParseCache::prebuilt`]):
    /// the parts of the tree of `text` ([`ast_codec::encode_parts`]), to
    /// be decoded on threads ([`ast_codec::decode`]) and joined
    /// ([`ParseCache::joined`]); `None` when it has none (then
    /// [`ParseCache::parse`] reads the text).
    pub fn prebuilt_parts(&self, text: &str) -> Option<Vec<&'static [u8]>> {
        match self.mode {
            Mode::Prebuilt(trees) => prebuilt_parts(trees, text).filter(|p| !p.is_empty()),
            _ => None,
        }
    }

    /// The tree and syntax errors of a file of [`ParseCache::prebuilt_parts`]
    /// from its parts decoded, in order: a hit. `None` when one was not
    /// whole (then [`ParseCache::parse`] reads the text).
    pub fn joined(&self, parts: Vec<Option<(File, Vec<Diagnostic>)>>) -> Option<Parsed> {
        let parts: Vec<_> = parts.into_iter().collect::<Option<_>>()?;
        self.hits.fetch_add(1, Ordering::Relaxed);
        let (ast, diags) = joined(parts);
        Some((Arc::new(ast), diags))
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
        let (ast, diags) = self.read(file, text);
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

    /// Keep `parsed` as what this cache's parser gives for `text`, the file
    /// `file`, when the cache is kept in memory ([`ParseCache::memory`]):
    /// `prom fmt` reads each file before it loads the project, and its
    /// project then takes those trees rather than reading the files again
    /// (spec/typed.md §6.61). Other caches keep nothing.
    pub fn keep(&self, file: FileId, text: &str, parsed: Parsed) {
        if !matches!(self.mode, Mode::Memory) {
            return;
        }
        let key = (fnv(FNV_START, text.as_bytes()), file);
        let entry = MemoryEntry {
            text: text.to_string(),
            parsed,
            used: true,
        };
        self.memory
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, entry);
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

    /// [`ParseCache::parse`] of each of `files` (each with its text), in
    /// order. On disk, the trees of all of them are kept in one entry as
    /// well (`asts`, for exactly these texts in this order), so that a
    /// project none of whose files changed is read from one file rather
    /// than from one per file: opening a file is most of what reading a
    /// small entry costs (spec/typed.md §6.36). A miss reads each file as
    /// [`ParseCache::parse`] does (its own entry first), then writes the
    /// entry of all of them.
    pub fn parse_all(&self, root: &Path, files: &[(FileId, &str)]) -> Vec<Parsed> {
        let each = || files.iter().map(|&(f, t)| self.parse(root, f, t)).collect();
        if !matches!(self.mode, Mode::Disk) || files.len() < 2 {
            return each();
        }
        let mut all = String::new();
        for (_, t) in files {
            all.push_str(&t.len().to_string());
            all.push('\n');
            all.push_str(t);
        }
        let path = entry_path(root, "asts", &self.key, &all);
        if let Some(payload) = read_entry(&path, &self.key, &all)
            && let Some(parsed) = decode_all(files, &payload)
        {
            self.hits.fetch_add(files.len(), Ordering::Relaxed);
            return parsed;
        }
        let parsed: Vec<Parsed> = each();
        let mut w = bytes::Writer::default();
        w.len(files.len());
        for ((f, _), (ast, diags)) in files.iter().zip(&parsed) {
            let Some(payload) = ast_codec::encode(*f, ast, diags) else {
                return parsed;
            };
            w.len(payload.len());
            w.buf.extend_from_slice(&payload);
        }
        write_entry(&path, &self.key, &all, &w.buf);
        parsed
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
        let (ast, diags) = self.read(file, text);
        if let Some(payload) = ast_codec::encode(file, &ast, &diags) {
            write_entry(&path, &self.key, text, &payload);
        }
        (Arc::new(ast), diags)
    }
}

/// The trees of `files` from the payload of their `asts` entry
/// ([`ParseCache::parse_all`]): how many, then each file's tree as its own
/// entry holds it, after its length. `None` unless it is whole.
fn decode_all(files: &[(FileId, &str)], payload: &[u8]) -> Option<Vec<Parsed>> {
    let mut r = bytes::Reader::new(payload);
    if r.len()? != files.len() {
        return None;
    }
    let mut out = Vec::with_capacity(files.len());
    for &(f, _) in files {
        let n = r.len()?;
        let (ast, diags) = ast_codec::decode(f, r.bytes(n)?)?;
        out.push((Arc::new(ast), diags));
    }
    r.at_end().then_some(out)
}

/// The parts of the tree of `text` in `trees` (see `build.rs`: the number
/// of files, then for each a hash of its text, the number of its parts and
/// each part), if it has one.
fn prebuilt_parts<'a>(trees: &'a [u8], text: &str) -> Option<Vec<&'a [u8]>> {
    let mut r = bytes::Reader::new(trees);
    let hash = hash128(&[text.as_bytes()]).to_le_bytes();
    for _ in 0..r.len()? {
        let n = r.len()?;
        let same = r.bytes(n)? == hash;
        let mut parts = vec![];
        for _ in 0..r.len()? {
            let n = r.len()?;
            parts.push(r.bytes(n)?);
        }
        if same {
            return Some(parts);
        }
    }
    None
}

/// The file of `parts` decoded in order ([`ast_codec::encode_parts`]):
/// their declarations one after the other, and their syntax errors.
fn joined(parts: Vec<(File, Vec<Diagnostic>)>) -> (File, Vec<Diagnostic>) {
    let mut file = File::default();
    let mut diags = vec![];
    for (f, mut d) in parts {
        file.decls.extend(f.decls);
        diags.append(&mut d);
    }
    (file, diags)
}

/// A part of a tree built into prom ([`ParseCache::prebuilt_parts`]),
/// decoded with every span in `file`.
pub fn decode_part(file: FileId, part: &[u8]) -> Option<(File, Vec<Diagnostic>)> {
    ast_codec::decode(file, part)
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

/// The stack of a thread of [`on_threads`].
#[cfg(not(target_arch = "wasm32"))]
const THREAD_STACK_BYTES: usize = 64 << 20;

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

    /// What is kept for `source`, if its entry is there and whole.
    pub fn get(&self, source: &str) -> Option<crate::value::Value> {
        let path = entry_path(&self.dir, "selfhost", &self.key, source);
        let v = read_entry(&path, &self.key, source).and_then(|p| value_codec::decode(&p));
        match v {
            Some(_) => self.hits.fetch_add(1, Ordering::Relaxed),
            None => self.misses.fetch_add(1, Ordering::Relaxed),
        };
        v
    }

    /// [`SelfhostCache::get`] of each of `sources`, in order, the entries
    /// read and decoded on several threads ([`on_threads`]).
    pub fn get_all(&self, sources: &[&str]) -> Vec<Option<crate::value::Value>> {
        on_threads(
            sources.len(),
            |i| sources[i].len(),
            |i| self.get(sources[i]),
        )
    }

    pub fn put(&self, source: &str, v: &crate::value::Value) {
        let path = entry_path(&self.dir, "selfhost", &self.key, source);
        if let Some(payload) = value_codec::encode(v) {
            write_entry(&path, &self.key, source, &payload);
        }
    }

    /// [`SelfhostCache::put`] of each source and its value, encoded and
    /// written on several threads.
    pub fn put_all(&self, entries: &[(&str, crate::value::Value)]) {
        on_threads(
            entries.len(),
            |i| entries[i].0.len(),
            |i| self.put(entries[i].0, &entries[i].1),
        );
    }

    /// What is kept typed for each of `sources`, in order, made by `load`
    /// of its entry's payload when the entry is there and whole
    /// (`.prom-cache/selfhost-typed/`, the typed images of
    /// `crate::typed::image`), read and loaded on several threads
    /// ([`on_threads`]). A file found counts as found; one not found is
    /// not counted, as the caller looks for it next with
    /// [`SelfhostCache::get_all`].
    pub fn get_typed_all<T: Send>(
        &self,
        sources: &[&str],
        load: impl Fn(&[u8]) -> Option<T> + Sync,
    ) -> Vec<Option<T>> {
        let got = on_threads(
            sources.len(),
            |i| sources[i].len(),
            |i| {
                let path = entry_path(&self.dir, TYPED, &self.key, sources[i]);
                read_entry(&path, &self.key, sources[i]).and_then(|p| load(&p))
            },
        );
        let found = got.iter().filter(|g| g.is_some()).count();
        self.hits.fetch_add(found, Ordering::Relaxed);
        got
    }

    /// The payload of the typed entry of `source`, read but not loaded
    /// (spec/typed.md §6.53).
    pub(crate) fn read_typed(&self, source: &str) -> Option<Payload> {
        read_entry(
            &entry_path(&self.dir, TYPED, &self.key, source),
            &self.key,
            source,
        )
    }

    /// Counts `n` sources found typed by other means than
    /// [`SelfhostCache::get_typed_all`]: read with
    /// [`SelfhostCache::read_typed`] as the project was read
    /// (spec/typed.md §6.53).
    pub(crate) fn found(&self, n: usize) {
        self.hits.fetch_add(n, Ordering::Relaxed);
    }

    /// Writes the typed entry of each source and its value, its payload
    /// made by `encode` (none when it gives none), on several threads.
    pub fn put_typed_all<T: Sync>(
        &self,
        entries: &[(&str, T)],
        encode: impl Fn(&T) -> Option<Vec<u8>> + Sync,
    ) {
        on_threads(
            entries.len(),
            |i| entries[i].0.len(),
            |i| {
                let (source, v) = &entries[i];
                if let Some(payload) = encode(v) {
                    let path = entry_path(&self.dir, TYPED, &self.key, source);
                    write_entry(&path, &self.key, source, &payload);
                }
            },
        );
    }

    /// The typed entry of the project checked as `target` (spec/typed.md
    /// §6.53, §6.54): one file for all its modules, as the parse cache
    /// keeps the trees of a project (`asts`). Its name is made from
    /// `target` alone, so that it can be read before the modules' texts
    /// are: it holds the texts it was written for, and is the project's
    /// only when they are the modules' ([`ProjectPayloads::is_for`]). The
    /// payload of each module, if the entry is there and whole.
    pub(crate) fn read_typed_project(&self, target: &str) -> Option<ProjectPayloads> {
        let path = entry_path(&self.dir, TYPED_PROJECT, &self.key, target);
        let (payload, texts) = read_entry_any_text(&path, &self.key)?;
        let mut r = bytes::Reader::new(&payload);
        let n = r.len()?;
        let mut parts = Vec::with_capacity(n.min(payload.len()));
        let start = payload.as_ptr().addr();
        for _ in 0..n {
            let len = r.len()?;
            let part = r.bytes(len)?;
            let at = part.as_ptr().addr() - start;
            parts.push(at..at + len);
        }
        r.at_end().then_some(ProjectPayloads {
            payload: Arc::new(payload),
            texts,
            parts,
        })
    }

    /// Writes the typed entry of the project checked as `target`
    /// ([`read_typed_project`]): each module's text and payload, in order.
    ///
    /// [`read_typed_project`]: SelfhostCache::read_typed_project
    pub(crate) fn put_typed_project(&self, target: &str, modules: &[(&str, &[u8])]) {
        let sources: Vec<&str> = modules.iter().map(|(s, _)| *s).collect();
        let all = whole_text(&sources);
        let mut w = bytes::Writer::default();
        w.len(modules.len());
        for (_, payload) in modules {
            w.len(payload.len());
            w.buf.extend_from_slice(payload);
        }
        let path = entry_path(&self.dir, TYPED_PROJECT, &self.key, target);
        write_entry(&path, &self.key, &all, &w.buf);
    }

    /// How many files were found in the cache, and how many were not.
    pub fn stats(&self) -> (usize, usize) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }
}

/// The kind of the typed entries of [`SelfhostCache`].
#[cfg(not(target_arch = "wasm32"))]
const TYPED: &str = "selfhost-typed";

/// The kind of the typed entries of whole projects
/// ([`SelfhostCache::read_typed_project`]).
#[cfg(not(target_arch = "wasm32"))]
const TYPED_PROJECT: &str = "selfhost-project";

/// The texts of a project's modules as one, for the key of an entry of
/// the whole project: each text after its length, as `asts` has them.
#[cfg(not(target_arch = "wasm32"))]
fn whole_text(sources: &[&str]) -> String {
    let mut all = String::with_capacity(sources.iter().map(|s| s.len() + 8).sum());
    for t in sources {
        all.push_str(&t.len().to_string());
        all.push('\n');
        all.push_str(t);
    }
    all
}

/// The payloads of the modules of a project read from one entry
/// ([`SelfhostCache::read_typed_project`]): where each is in the entry's,
/// and where the texts it was written for are in the entry's bytes.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct ProjectPayloads {
    pub payload: Arc<Payload>,
    texts: std::ops::Range<usize>,
    pub parts: Vec<std::ops::Range<usize>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl ProjectPayloads {
    /// Whether the entry was written for modules of these texts, in this
    /// order ([`whole_text`] of them), compared where they are.
    pub(crate) fn is_for(&self, sources: &[&str]) -> bool {
        let mut rest = &self.payload.bytes[self.texts.clone()];
        for t in sources {
            let n = t.len().to_string();
            let Some(r) = rest
                .strip_prefix(n.as_bytes())
                .and_then(|r| r.strip_prefix(b"\n"))
                .and_then(|r| r.strip_prefix(t.as_bytes()))
            else {
                return false;
            };
            rest = r;
        }
        rest.is_empty()
    }
}

/// How many bytes of source text [`on_threads`] works through on the
/// thread that asks, when it has a large stack, rather than on threads of
/// their own.
#[cfg(not(target_arch = "wasm32"))]
const ON_THREADS_FROM: usize = 128 << 10;

/// `f` of each of `0..n`, in order, worked out on as many threads as there
/// are cores (at most `n`): the largest first (by `size`), each thread
/// taking the next when it is done with one. The threads have a large
/// stack: decoding and encoding recurse as deep as values are nested.
/// Less than [`ON_THREADS_FROM`] bytes in all, asked for on a thread with
/// a large stack: on that thread.
#[cfg(not(target_arch = "wasm32"))]
fn on_threads<T: Send>(
    n: usize,
    size: impl Fn(usize) -> usize,
    f: impl Fn(usize) -> T + Sync,
) -> Vec<T> {
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(n);
    // A few small files are done here, on a thread with stack enough: on
    // a busy machine a thread starts a tenth of a millisecond or more after
    // it is asked for, longer than they take (spec/typed.md §6.51).
    let small = || (0..n).map(&size).sum::<usize>() < ON_THREADS_FROM;
    if threads <= 1 || (crate::selfhost::on_large_stack_now() && small()) {
        return (0..n).map(f).collect();
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(size(i)));
    let next = AtomicUsize::new(0);
    let take = || {
        let mut got = vec![];
        loop {
            let k = next.fetch_add(1, Ordering::Relaxed);
            let Some(&i) = order.get(k) else { break };
            got.push((i, f(i)));
        }
        got
    };
    let mut out: Vec<Option<T>> = (0..n).map(|_| None).collect();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                std::thread::Builder::new()
                    .name("prom-cache".into())
                    .stack_size(THREAD_STACK_BYTES)
                    .spawn_scoped(scope, take)
            })
            .collect();
        let mut got = vec![];
        for w in workers.into_iter().flatten() {
            match w.join() {
                Ok(mut g) => got.append(&mut g),
                Err(e) => std::panic::resume_unwind(e),
            }
        }
        // What no thread took (none could be started) is done here.
        got.append(&mut take());
        for (i, v) in got {
            out[i] = Some(v);
        }
    });
    out.into_iter()
        .map(|v| v.expect("every item is done"))
        .collect()
}

/// A hash of some text, for keys: two FNV-1a hashes from different starts.
pub fn hash128(parts: &[&[u8]]) -> u128 {
    // Both halves in one pass: each byte waits on the multiply of the one
    // before it in its half only, so the two run side by side
    // (spec/typed.md §6.36). The same as [`fnv`] of each half in turn.
    let mut a = FNV_START;
    let mut b = 0x6c62_272e_07bb_0142;
    let step = |(a, b): (u64, u64), x: u8| {
        let x = u64::from(x);
        (
            (a ^ x).wrapping_mul(0x0100_0000_01b3),
            (b ^ x).wrapping_mul(0x0100_0000_01b3),
        )
    };
    for p in parts {
        for &x in (p.len() as u64).to_le_bytes().iter().chain(p.iter()) {
            (a, b) = step((a, b), x);
        }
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

/// The file of an entry: `.prom-cache/<build>/<kind>/<hash>`, where
/// `<build>` is the folder of this build of prom ([`gc::build_name`]). The
/// first two digits of the hash are a folder, so no folder gets too many
/// files.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn entry_path(root: &Path, kind: &str, key: &str, text: &str) -> PathBuf {
    let h = hash128(&[kind.as_bytes(), key.as_bytes(), text.as_bytes()]);
    let name = format!("{h:032x}");
    gc::build_folder(root)
        .join(kind)
        .join(&name[..2])
        .join(&name[2..])
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn entry_path(root: &Path, kind: &str, _: &str, _: &str) -> PathBuf {
    root.join(DIR).join(kind)
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
/// The first line of every entry: the version of the format of entries.
/// An entry of another version is a miss, and is written again:
/// `prom-cache 1` (its checksum was FNV-1a), `prom-cache 2` (before
/// `.prom-cache/selfhost-typed/`, spec/typed.md §6.11), `prom-cache 3`
/// (before the code of a whole program was kept in one entry, and each
/// flow's code was found by a fingerprint of its `Debug` text, §6.12),
/// `prom-cache 4` (before a file read in a run gave the checker its lines,
/// §6.16), `prom-cache 5` (before calls and `deep` in kept TIR said how
/// many levels below the flow's own they are, §6.24), `prom-cache 6`
/// (before choices with fields were kept in place, §6.25), `prom-cache 7`
/// (before kept TIR had the steps of loops and room made for lists, §6.26),
/// `prom-cache 8` (before a flow's machine code said where it starts in
/// its bytes, §6.27), `prom-cache 9` (before the cold paths of flows made
/// their constants from the context's word that is always 0, §6.28),
/// `prom-cache 10` (before the frame's addresses and constants were made
/// where they are used, after Cranelift's optimizations, §6.29),
/// `prom-cache 11` (before records of up to 80 bytes of fields were kept
/// in place, §6.32), `prom-cache 12` (before ranges were tested with one
/// comparison and loops laid out with their body first, §6.33),
/// `prom-cache 14` (before closed record types lost their `extra` word,
/// §6.35), `prom-cache 15` (before a program's code said which kept TIR it
/// is the code of, §6.36), `prom-cache 16` (before `first`, `last` and
/// `+` of lists with an empty one were made in native code, §6.40),
/// `prom-cache 17` (before quoted text where an answer is wanted was made
/// that answer, PROM-102), `prom-cache 18` (before native code compared
/// integers as integers first in branches and counted lists and choices
/// that never change with one test, §6.43), `prom-cache 19` (before
/// loops whose lists have room for all their rounds ran a copy whose `add`s
/// check nothing, and flows checked how deep they run once, §6.45),
/// `prom-cache 20` (before a text that is only ever one character was held
/// in one word in native code, and characters of a view were read from
/// where the flow started, §6.48).
const MAGIC: &[u8] = b"prom-cache 21\n";

/// An entry: the magic line, the key, the source text, a checksum of the
/// payload ([`bytes::sum`]), then the payload.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn entry_bytes(key: &str, text: &str, payload: &[u8]) -> Vec<u8> {
    let mut w = bytes::Writer::default();
    w.buf.extend_from_slice(MAGIC);
    w.str(key);
    w.str(text);
    w.buf.extend_from_slice(&sum(payload).to_le_bytes());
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
    let want = u64::from_le_bytes(r.bytes(8)?.try_into().ok()?);
    let payload = r.rest();
    (sum(payload) == want).then_some(payload)
}

/// The payload of an entry read from disk: the bytes of the whole file,
/// and where the payload starts in them (it is not copied).
pub(crate) struct Payload {
    bytes: Vec<u8>,
    at: usize,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl Payload {
    /// The checksum the entry holds of its payload ([`bytes::sum`]),
    /// checked when the entry was read.
    pub(crate) fn sum(&self) -> u64 {
        let at = self.at - 8;
        u64::from_le_bytes(self.bytes[at..self.at].try_into().expect("eight bytes"))
    }
}

impl std::ops::Deref for Payload {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes[self.at..]
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_entry(path: &Path, key: &str, text: &str) -> Option<Payload> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).ok()?);
    f.read_to_end(&mut bytes).ok()?;
    let at = bytes.len() - entry_payload(&bytes, key, text)?.len();
    gc::used(path, &meta);
    Some(Payload { bytes, at })
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn read_entry(_: &Path, _: &str, _: &str) -> Option<Payload> {
    None
}

/// [`read_entry`] of an entry for `key` whatever text it was written for:
/// its payload, and where that text is in its bytes, not compared.
#[cfg(not(target_arch = "wasm32"))]
fn read_entry_any_text(path: &Path, key: &str) -> Option<(Payload, std::ops::Range<usize>)> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).ok()?);
    f.read_to_end(&mut bytes).ok()?;
    let rest = bytes.strip_prefix(MAGIC)?;
    let mut r = bytes::Reader::new(rest);
    if r.str()? != key {
        return None;
    }
    let n = r.len()?;
    let text = r.bytes(n)?;
    let start = bytes.as_ptr().addr();
    let at = text.as_ptr().addr() - start;
    let texts = at..at + n;
    let want = u64::from_le_bytes(r.bytes(8)?.try_into().ok()?);
    let payload = r.rest();
    if sum(payload) != want {
        return None;
    }
    let at = payload.as_ptr().addr() - start;
    gc::used(path, &meta);
    Some((Payload { bytes, at }, texts))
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
    let bytes = entry_bytes(key, text, payload);
    let written = std::fs::File::create(&tmp).and_then(|mut f| {
        f.write_all(&bytes)?;
        f.flush()
    });
    if written.is_err() || std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    } else {
        gc::written(path, bytes.len() as u64);
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn write_entry(_: &Path, _: &str, _: &str, _: &[u8]) {}

#[cfg(test)]
mod tests {
    use super::*;

    /// `hash128` runs its two halves in one pass: the same as FNV-1a of
    /// each half in turn, over each part's length and bytes (entries
    /// written before are found under the same names).
    #[test]
    fn hash128_is_two_fnv_halves() {
        let reference = |parts: &[&[u8]]| {
            let (mut a, mut b) = (FNV_START, 0x6c62_272e_07bb_0142);
            for p in parts {
                a = fnv(a, &(p.len() as u64).to_le_bytes());
                a = fnv(a, p);
                b = fnv(b, &(p.len() as u64).to_le_bytes());
                b = fnv(b, p);
            }
            (u128::from(a) << 64) | u128::from(b)
        };
        let long: Vec<u8> = (0..5000u32).map(|i| (i * 7 + 3) as u8).collect();
        for parts in [
            vec![],
            vec![&b""[..]],
            vec![&b"ast"[..], b"key", b"text"],
            vec![&long[..], b"", &long[17..]],
        ] {
            assert_eq!(hash128(&parts), reference(&parts));
        }
    }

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

    /// An entry of a version before (`prom-cache 1`, whose checksum was
    /// FNV-1a, `prom-cache 2` to `prom-cache 6`) is not read, even for the
    /// same key and text.
    #[test]
    fn an_entry_of_another_version_is_not_read() {
        let e = entry_bytes("k", "text", b"payload");
        let mut old = b"prom-cache 1\n".to_vec();
        old.extend_from_slice(&e[MAGIC.len()..]);
        assert_eq!(entry_payload(&old, "k", "text"), None);
        let mut w = bytes::Writer::default();
        w.buf.extend_from_slice(b"prom-cache 1\n");
        w.str("k");
        w.str("text");
        w.buf
            .extend_from_slice(&fnv(FNV_START, b"payload").to_le_bytes());
        w.buf.extend_from_slice(b"payload");
        assert_eq!(entry_payload(&w.buf, "k", "text"), None);
        let earlier: [&[u8]; 9] = [
            b"prom-cache 2\n",
            b"prom-cache 3\n",
            b"prom-cache 4\n",
            b"prom-cache 5\n",
            b"prom-cache 6\n",
            b"prom-cache 7\n",
            b"prom-cache 8\n",
            b"prom-cache 9\n",
            b"prom-cache 10\n",
        ];
        for before in earlier {
            let mut old = before.to_vec();
            old.extend_from_slice(&e[MAGIC.len()..]);
            assert_eq!(entry_payload(&old, "k", "text"), None);
        }
    }

    /// An entry of `.prom-cache/selfhost/` whose payload is cut or changed
    /// is a miss, whether or not its checksum was made for the bad payload
    /// (then the value does not decode), one entry at a time or several
    /// at once on threads.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_bad_selfhost_entry_is_a_miss() {
        use crate::value::Value;
        let dir = crate::test_temp::TempDir::new("prom-selfhost-entry");
        let c = SelfhostCache::with_key(&dir, "k");
        let v = Value::list(vec![Value::text("a long enough text"), Value::Int(7)]);
        let sources = ["a", "b", "c", "d"];
        for s in sources {
            c.put(s, &v);
        }
        assert_eq!(c.get_all(&sources), vec![Some(v.clone()); 4]);
        assert_eq!(c.stats(), (4, 0));
        let payload = value_codec::encode(&v).unwrap();
        let path = |s: &str| entry_path(&dir, "selfhost", "k", s);
        // Cut, with the checksum of what is left.
        write_entry(&path("a"), "k", "a", &payload[..payload.len() - 2]);
        // Changed, with the checksum of the change.
        let mut changed = payload.clone();
        changed[0] = 42;
        write_entry(&path("b"), "k", "b", &changed);
        // Cut after the checksum: the checksum is wrong.
        let whole = std::fs::read(path("c")).unwrap();
        std::fs::write(path("c"), &whole[..whole.len() - 3]).unwrap();
        assert_eq!(c.get_all(&sources), vec![None, None, None, Some(v.clone())]);
        assert_eq!(c.stats(), (5, 3));
        for s in ["a", "b", "c"] {
            assert_eq!(c.get(s), None);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The typed entry of a project is found by the target it was checked
    /// as, and gives back each module's payload; it is for the same texts
    /// in the same order only; a cut entry is a miss (spec/typed.md §6.53,
    /// §6.54).
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_entry_of_a_project_is_its_modules() {
        let dir = crate::test_temp::TempDir::new("prom-selfhost-whole");
        let c = SelfhostCache::with_key(&dir, "k");
        let sources = ["flow a:\n", "flow b:\n", ""];
        let payloads: [&[u8]; 3] = [b"first", b"", b"third payload"];
        assert!(c.read_typed_project("/p").is_none());
        let modules: Vec<(&str, &[u8])> = sources.iter().copied().zip(payloads).collect();
        c.put_typed_project("/p", &modules);
        assert!(c.read_typed_project("/q").is_none(), "another target");
        let w = c.read_typed_project("/p").expect("written");
        let got: Vec<&[u8]> = w.parts.iter().map(|r| &w.payload[r.clone()]).collect();
        assert_eq!(got, payloads);
        assert!(w.is_for(&sources));
        // Other texts, or the same in another order, or fewer: not for them.
        assert!(!w.is_for(&["flow a:\n", "flow b:\n", "x"]));
        assert!(!w.is_for(&["flow b:\n", "flow a:\n", ""]));
        assert!(!w.is_for(&sources[..2]));
        assert!(!w.is_for(&["flow a:\n", "flow b:\n", "", ""]));
        // Texts that run together otherwise are told apart by their lengths.
        assert!(!w.is_for(&["flow a:\nflow b:\n", "", ""]));
        // Another build's key: a miss.
        assert!(
            SelfhostCache::with_key(&dir, "other")
                .read_typed_project("/p")
                .is_none()
        );
        let path = entry_path(&dir, TYPED_PROJECT, "k", "/p");
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
        assert!(c.read_typed_project("/p").is_none());
        let _ = std::fs::remove_dir_all(&dir);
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
