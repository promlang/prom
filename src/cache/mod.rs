//! Caching what the lexer and the parser give for a file, by its content:
//! its declarations as run time reads them ([`crate::decls`]) and its
//! syntax errors.
//!
//! - In memory ([`ParseCache::memory`]), for `prom fmt`: the declarations
//!   of every file whose text has not changed since the last read are used
//!   again, shared, without reading it again.
//! - On disk ([`ParseCache::disk`]): in `.prom-cache/<build>/decls/` under
//!   the project root, one file per source text.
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
// Read only to read a seed of format 2 (spec/typed.md §6.97).
pub(crate) mod ast_codec;
pub(crate) mod bytes;
#[cfg(not(target_arch = "wasm32"))]
pub mod gc;
#[cfg(not(target_arch = "wasm32"))]
pub mod pack;
#[cfg(not(target_arch = "wasm32"))]
pub mod store;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) mod value_codec;

use crate::decls::ModuleDecls;
use crate::diag::{Diagnostic, Severity};
use crate::span::{FileId, Span};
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

/// The declarations of a file and its syntax errors (lexer, then parser).
pub type Parsed = (Arc<ModuleDecls>, Vec<Diagnostic>);

/// Read a file with the lexer and the parser written in prom, without a
/// cache (spec/typed.md §6.60), the browser playground included (§6.59).
pub fn parse(file: FileId, text: &str) -> (ModuleDecls, Vec<Diagnostic>) {
    crate::selfhost::parse(file, text)
}

enum Mode {
    Off,
    Memory,
    Disk,
    Unread,
    Prebuilt(&'static [u8]),
}

/// Where the declarations of files are kept between reads; see the
/// module.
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

    /// No file is read: every file declares nothing and has no syntax
    /// errors. For the front end written in prom, which reads the files
    /// itself.
    pub fn unread() -> Self {
        ParseCache::new(Mode::Unread)
    }

    /// Declarations read when prom was built (`selfhost.decls`, written by
    /// `build.rs`): each file's are used for exactly the text they were
    /// read from (found by a hash of it); there is no other text.
    pub fn prebuilt(decls: &'static [u8]) -> Self {
        ParseCache::new(Mode::Prebuilt(decls))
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

    /// The declarations and syntax errors of `text`, the file `file` of the project
    /// at `_root`, from the cache when it has them (on disk, in the store,
    /// whatever the project).
    pub fn parse(&self, _root: &Path, file: FileId, text: &str) -> Parsed {
        match self.mode {
            Mode::Off => {
                let (decls, diags) = parse(file, text);
                (Arc::new(decls), diags)
            }
            Mode::Memory => self.in_memory(file, text),
            Mode::Disk => self.on_disk(file, text),
            Mode::Unread => (Arc::new(ModuleDecls::default()), vec![]),
            Mode::Prebuilt(all) => {
                if let Some(decls) = prebuilt_of(all, text).and_then(crate::decls::codec::decode) {
                    self.hits.fetch_add(1, Ordering::Relaxed);
                    return (Arc::new(decls), vec![]);
                }
                // Only the selfhost programs are read from declarations
                // built into prom, every one of their texts with its own: a
                // text without them is a broken build.
                panic!(
                    "a text without declarations built into prom ({} bytes)",
                    text.len()
                )
            }
        }
    }

    fn in_memory(&self, file: FileId, text: &str) -> Parsed {
        // The syntax errors hold the file's id in their spans, so the id is
        // part of the key: in a project whose files did not change, it is
        // the same.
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
        let (decls, diags) = parse(file, text);
        let parsed = (Arc::new(decls), diags);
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
    /// project then takes them rather than reading the files again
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

    /// How many files' declarations are kept in memory.
    pub fn len(&self) -> usize {
        self.memory.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// [`ParseCache::parse`] of each of `files` (each with its text), in
    /// order. On disk, the declarations of all of them are kept in one entry
    /// as well (`decls-all`, for exactly these texts in this order), so that a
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
        let path = entry_path("decls-all", &self.key, &all);
        if let Some(payload) = read_entry(&path, &self.key, &all)
            && let Some(parsed) = decode_all(files, &payload)
        {
            self.hits.fetch_add(files.len(), Ordering::Relaxed);
            return parsed;
        }
        let parsed: Vec<Parsed> = each();
        let mut w = bytes::Writer::default();
        w.len(files.len());
        for ((f, _), (decls, diags)) in files.iter().zip(&parsed) {
            let Some(payload) = encode_parsed(*f, decls, diags) else {
                return parsed;
            };
            w.len(payload.len());
            w.buf.extend_from_slice(&payload);
        }
        write_entry(&path, &self.key, &all, &w.buf);
        parsed
    }

    fn on_disk(&self, file: FileId, text: &str) -> Parsed {
        let path = entry_path("decls", &self.key, text);
        if let Some(payload) = read_entry(&path, &self.key, text)
            && let Some((decls, diags)) = decode_parsed(file, &payload)
        {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return (Arc::new(decls), diags);
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let (decls, diags) = parse(file, text);
        if let Some(payload) = encode_parsed(file, &decls, &diags) {
            write_entry(&path, &self.key, text, &payload);
        }
        (Arc::new(decls), diags)
    }
}

/// The declarations of `files` from the payload of their `decls-all`
/// entry ([`ParseCache::parse_all`]): how many, then each file's as its
/// own entry holds them, after its length. `None` unless it is whole.
fn decode_all(files: &[(FileId, &str)], payload: &[u8]) -> Option<Vec<Parsed>> {
    let mut r = bytes::Reader::new(payload);
    if r.len()? != files.len() {
        return None;
    }
    let mut out = Vec::with_capacity(files.len());
    for &(f, _) in files {
        let n = r.len()?;
        let (decls, diags) = decode_parsed(f, r.bytes(n)?)?;
        out.push((Arc::new(decls), diags));
    }
    r.at_end().then_some(out)
}

/// The declarations of `text` in `all` (see `build.rs`: the number of
/// files, then for each a hash of its text and its declarations), if it
/// has them.
fn prebuilt_of<'a>(all: &'a [u8], text: &str) -> Option<&'a [u8]> {
    let mut r = bytes::Reader::new(all);
    let hash = hash128(&[text.as_bytes()]).to_le_bytes();
    for _ in 0..r.len()? {
        let n = r.len()?;
        let same = r.bytes(n)? == hash;
        let n = r.len()?;
        let decls = r.bytes(n)?;
        if same {
            return Some(decls);
        }
    }
    None
}

/// What the parse cache keeps of a file: its declarations
/// (`decls::codec`, spec/tir-codec.md §5), then its syntax errors, each
/// with its span without its file (every span the lexer and the parser
/// make is in the file they read, or in no file, so the reader puts back
/// the [`FileId`] the file has in the project being loaded now). `None` if
/// a span is in another file (never made by the parser, but then it is
/// not kept).
pub(crate) fn encode_parsed(
    file: FileId,
    decls: &ModuleDecls,
    diags: &[Diagnostic],
) -> Option<Vec<u8>> {
    let mut w = bytes::Writer::default();
    crate::decls::codec::write(&mut w, decls);
    w.len(diags.len());
    for d in diags {
        w.bool(d.severity == Severity::Error);
        w.str(d.code);
        w.str(&d.message);
        match d.span.file {
            f if f == file => w.u8(0),
            NO_FILE => w.u8(1),
            _ => return None,
        }
        w.uint(u64::from(d.span.start));
        w.uint(u64::from(d.span.end));
        match &d.label {
            None => w.u8(0),
            Some(l) => {
                w.u8(1);
                w.str(l);
            }
        }
        w.len(d.notes.len());
        for n in &d.notes {
            w.str(n);
        }
    }
    Some(w.buf)
}

/// The other way round from [`encode_parsed`], with every span in `file`.
pub(crate) fn decode_parsed(
    file: FileId,
    payload: &[u8],
) -> Option<(ModuleDecls, Vec<Diagnostic>)> {
    let mut r = bytes::Reader::new(payload);
    let decls = crate::decls::codec::read(&mut r)?;
    let n = r.len()?;
    let mut diags = Vec::with_capacity(n.min(1024));
    for _ in 0..n {
        let severity = match r.bool()? {
            true => Severity::Error,
            false => Severity::Warning,
        };
        // A code like `E0201`: anything else is not kept for good.
        let code = r.str()?;
        if code.len() > 8 || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        let code = crate::diag::static_code(code);
        let message = r.string()?;
        let in_file = match r.u8()? {
            0 => file,
            1 => NO_FILE,
            _ => return None,
        };
        let (start, end) = (r.u32()?, r.u32()?);
        let label = match r.u8()? {
            0 => None,
            1 => Some(r.string()?),
            _ => return None,
        };
        let notes = (0..r.len()?).map(|_| r.string()).collect::<Option<_>>()?;
        diags.push(Diagnostic {
            severity,
            code,
            message,
            span: Span {
                file: in_file,
                start,
                end,
            },
            label,
            notes,
        });
    }
    r.at_end().then_some((decls, diags))
}

/// A span in no file.
const NO_FILE: FileId = FileId(u32::MAX);

/// The stack of a thread of [`on_threads`].
#[cfg(not(target_arch = "wasm32"))]
const THREAD_STACK_BYTES: usize = 64 << 20;

/// What the prom parser (`parser.read_of`) gives for each file, kept in
/// the store (`selfhost/`, and typed `selfhost-typed/`) for the front end
/// written in prom. The key adds a hash of the selfhost programs built into
/// prom to [`build_key`].
#[cfg(not(target_arch = "wasm32"))]
pub struct SelfhostCache {
    key: String,
    hits: AtomicUsize,
    misses: AtomicUsize,
}

#[cfg(not(target_arch = "wasm32"))]
impl SelfhostCache {
    /// The cache of the project at `root`; `selfhost` is a hash of the
    /// selfhost sources. Its entries are in the store, whatever the
    /// project; the project's `.prom-cache/` is cleared of the layout
    /// before the store when the command ends ([`gc::finish`]).
    pub fn new(root: &Path, selfhost: u64) -> Self {
        Self::with_key(root, &format!("{} selfhost {selfhost:016x}", build_key()))
    }

    /// With another key, as another version of prom would have: for tests.
    pub fn with_key(root: &Path, key: &str) -> Self {
        gc::used_by(root);
        SelfhostCache {
            key: key.to_string(),
            hits: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
        }
    }

    /// What is kept for `source`, if its entry is there and whole.
    pub fn get(&self, source: &str) -> Option<crate::value::Value> {
        let path = entry_path("selfhost", &self.key, source);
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
        let path = entry_path("selfhost", &self.key, source);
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
                let path = entry_path(TYPED, &self.key, sources[i]);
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
        read_entry(&entry_path(TYPED, &self.key, source), &self.key, source)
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
                    let path = entry_path(TYPED, &self.key, source);
                    write_entry(&path, &self.key, source, &payload);
                }
            },
        );
    }

    /// The typed entries of the modules of the project checked as `target`
    /// (spec/typed.md §6.53, §6.54, §6.86), found before the modules'
    /// texts are read: the project's head, found by `target`, names the
    /// entry of each module (`selfhost-typed`, by its name in the store),
    /// and each of those holds the text it was written for. They are the
    /// project's only when those are the modules' texts
    /// ([`ProjectPayloads::is_for`]). The payload of each module, if the
    /// head and every entry it names are there and whole.
    pub(crate) fn read_typed_project(&self, target: &str) -> Option<ProjectPayloads> {
        let path = entry_path(TYPED_PROJECT, &self.key, target);
        let head = read_entry(&path, &self.key, target)?;
        let mut r = bytes::Reader::new(&head);
        let n = r.len()?;
        if head.len() < n.saturating_mul(32) {
            return None;
        }
        let mut modules = Vec::with_capacity(n);
        for _ in 0..n {
            let name: [u8; 32] = r.bytes(32)?.try_into().ok()?;
            let at = store::path_named(TYPED, &name);
            let (payload, text) = read_entry_any_text(&at, &self.key)?;
            modules.push((Arc::new(payload), text));
        }
        r.at_end().then_some(ProjectPayloads { modules })
    }

    /// Writes the head of the project checked as `target`
    /// ([`read_typed_project`]): how many modules, then the name in the
    /// store of the typed entry of each module's text, in order. A few
    /// bytes for each module: the entries are the modules' own, shared by
    /// every project and worktree that has the same texts.
    ///
    /// [`read_typed_project`]: SelfhostCache::read_typed_project
    pub(crate) fn put_typed_project(&self, target: &str, sources: &[&str]) {
        let mut w = bytes::Writer::default();
        w.len(sources.len());
        for t in sources {
            w.buf.extend_from_slice(&store::name(TYPED, &self.key, t));
        }
        let path = entry_path(TYPED_PROJECT, &self.key, target);
        write_entry(&path, &self.key, target, &w.buf);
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

/// The kind of the heads of whole projects
/// ([`SelfhostCache::read_typed_project`]).
#[cfg(not(target_arch = "wasm32"))]
const TYPED_PROJECT: &str = "selfhost-project";

/// The typed entries of the modules of a project, read by its head
/// ([`SelfhostCache::read_typed_project`]): each module's payload, and
/// where the text it was written for is in that entry's bytes.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct ProjectPayloads {
    pub modules: Vec<(Arc<Payload>, std::ops::Range<usize>)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl ProjectPayloads {
    /// Whether the entries were written for modules of these texts, in
    /// this order, compared where they are.
    pub(crate) fn is_for(&self, sources: &[&str]) -> bool {
        self.modules.len() == sources.len()
            && self
                .modules
                .iter()
                .zip(sources)
                .all(|((p, at), t)| p.bytes.get(at.clone()) == Some(t.as_bytes()))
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

/// The file of an entry in the store (spec/system.md §15):
/// `<store>/<build>/<kind>/<hh>/<62 hex digits>`, named by the BLAKE3
/// digest of its kind, its key and `text` ([`store::entry_path`]), the same
/// whatever project makes it. An empty path when there is no store: it is
/// never read, and nothing is written there.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn entry_path(kind: &str, key: &str, text: &str) -> PathBuf {
    store::entry_path(kind, key, text)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn entry_path(kind: &str, _: &str, _: &str) -> PathBuf {
    PathBuf::from(kind)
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

/// The payload of the entry at `path`, if it is there, whole, and for
/// `key` and `text`: made in this command and not written yet
/// ([`store::write`]), or read from its file, whose time of last use it
/// sets ([`gc::used`]). Anything else (no file, a cut, damaged or foreign
/// one) is `None`: the caller makes the entry again, and it is written over.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_entry(path: &Path, key: &str, text: &str) -> Option<Payload> {
    let (bytes, meta) = read_file(path, key, Some(text))?;
    let at = bytes.len() - entry_payload(&bytes, key, text)?.len();
    if let Some(meta) = meta {
        gc::used(path, &meta);
    }
    Some(Payload { bytes, at })
}

/// The bytes of the entry at `path`: made in this command and not
/// written yet (for `key` and, unless `None`, `text`), or its file's and
/// its details. `None` when there is neither.
#[cfg(not(target_arch = "wasm32"))]
fn read_file(
    path: &Path,
    key: &str,
    text: Option<&str>,
) -> Option<(Vec<u8>, Option<std::fs::Metadata>)> {
    use std::io::Read;
    if path.as_os_str().is_empty() {
        return None;
    }
    if let Some(bytes) = store::pending_bytes(path, key, text) {
        return Some((bytes, None));
    }
    let mut f = std::fs::File::open(path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).ok()?);
    f.read_to_end(&mut bytes).ok()?;
    Some((bytes, Some(meta)))
}

/// Whether there is an entry at `path` (not read: it may still not be
/// whole), on disk or made in this command.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn entry_there(path: &Path) -> bool {
    !path.as_os_str().is_empty() && (store::is_pending(path) || path.is_file())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn read_entry(_: &Path, _: &str, _: &str) -> Option<Payload> {
    None
}

/// [`read_entry`] of an entry for `key` whatever text it was written for:
/// its payload, and where that text is in its bytes, not compared.
#[cfg(not(target_arch = "wasm32"))]
fn read_entry_any_text(path: &Path, key: &str) -> Option<(Payload, std::ops::Range<usize>)> {
    let (bytes, meta) = read_file(path, key, None)?;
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
    if let Some(meta) = meta {
        gc::used(path, &meta);
    }
    Some((Payload { bytes, at }, texts))
}

/// Keep an entry at `path` ([`entry_path`]): written to the store, by
/// `selfhost/store.prom`, when the command ends ([`store::flush`]), to a
/// file of its own first and then renamed into place, so that it appears
/// whole or not at all. Until then [`read_entry`] finds it in memory. Any
/// failure (a folder that cannot be written, a full disk) leaves no entry,
/// silently.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn write_entry(path: &Path, key: &str, text: &str, payload: &[u8]) {
    store::write(path, key, text, payload);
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

    /// A key of a test of its own: the store is the process's, shared
    /// with every test and earlier runs.
    #[cfg(not(target_arch = "wasm32"))]
    fn unique(name: &str) -> String {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!("test {name} {} {t}", std::process::id())
    }

    /// An entry of `selfhost/` whose payload is cut or changed is a miss,
    /// whether or not its checksum was made for the bad payload (then the
    /// value does not decode), one entry at a time or several at once on
    /// threads; in memory before it is written, and in the store after.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_bad_selfhost_entry_is_a_miss() {
        use crate::value::Value;
        for written in [false, true] {
            let k = unique("bad selfhost entry");
            let c = SelfhostCache::with_key(Path::new("."), &k);
            let v = Value::list(vec![Value::text("a long enough text"), Value::Int(7)]);
            let sources = ["a", "b", "c", "d"];
            for s in sources {
                c.put(s, &v);
            }
            if written {
                store::flush();
            }
            assert_eq!(c.get_all(&sources), vec![Some(v.clone()); 4]);
            assert_eq!(c.stats(), (4, 0));
            let payload = value_codec::encode(&v).unwrap();
            let path = |s: &str| entry_path("selfhost", &k, s);
            // Cut, with the checksum of what is left.
            write_entry(&path("a"), &k, "a", &payload[..payload.len() - 2]);
            // Changed, with the checksum of the change.
            let mut changed = payload.clone();
            changed[0] = 42;
            write_entry(&path("b"), &k, "b", &changed);
            if written {
                store::flush();
                // Cut after the checksum: the checksum is wrong.
                let whole = std::fs::read(path("c")).unwrap();
                std::fs::write(path("c"), &whole[..whole.len() - 3]).unwrap();
                assert_eq!(c.get_all(&sources), vec![None, None, None, Some(v.clone())]);
                assert_eq!(c.stats(), (5, 3));
            } else {
                let some = Some(v.clone());
                assert_eq!(c.get_all(&sources), vec![None, None, some.clone(), some]);
                assert_eq!(c.stats(), (6, 2));
            }
            for s in ["a", "b"] {
                assert_eq!(c.get(s), None);
            }
        }
    }

    /// The head of a project is found by the target it was checked as, and
    /// gives back each module's entry, found by its name in the store; it
    /// is for the same texts in the same order only; a cut head, or a
    /// module's entry gone, is a miss (spec/typed.md §6.53, §6.54, §6.86).
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_head_of_a_project_names_its_modules() {
        let k = unique("project head");
        let c = SelfhostCache::with_key(Path::new("."), &k);
        let sources = ["flow a:\n", "flow b:\n", ""];
        let payloads: [&[u8]; 3] = [b"first", b"", b"third payload"];
        assert!(c.read_typed_project("/p").is_none());
        for (s, p) in sources.iter().zip(payloads) {
            write_entry(&entry_path(TYPED, &k, s), &k, s, p);
        }
        c.put_typed_project("/p", &sources);
        store::flush();
        assert!(c.read_typed_project("/q").is_none(), "another target");
        let w = c.read_typed_project("/p").expect("written");
        let got: Vec<&[u8]> = w.modules.iter().map(|(p, _)| &***p).collect();
        assert_eq!(got, payloads);
        assert!(w.is_for(&sources));
        // Other texts, or the same in another order, or fewer: not for them.
        assert!(!w.is_for(&["flow a:\n", "flow b:\n", "x"]));
        assert!(!w.is_for(&["flow b:\n", "flow a:\n", ""]));
        assert!(!w.is_for(&sources[..2]));
        assert!(!w.is_for(&["flow a:\n", "flow b:\n", "", ""]));
        assert!(!w.is_for(&["flow a:\nflow b:\n", "", ""]));
        // Another build's key: a miss.
        assert!(
            SelfhostCache::with_key(Path::new("."), &format!("{k} other"))
                .read_typed_project("/p")
                .is_none()
        );
        // A module's entry gone: the head is a miss.
        let second = entry_path(TYPED, &k, sources[1]);
        let kept = std::fs::read(&second).unwrap();
        std::fs::remove_file(&second).unwrap();
        assert!(c.read_typed_project("/p").is_none());
        std::fs::write(&second, kept).unwrap();
        assert!(c.read_typed_project("/p").is_some());
        let path = entry_path(TYPED_PROJECT, &k, "/p");
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
        assert!(c.read_typed_project("/p").is_none());
    }

    #[test]
    fn memory_keeps_declarations_until_they_are_not_used() {
        let c = ParseCache::memory();
        let root = Path::new("");
        let a = c.parse(root, FileId(0), "flow a:\n  finish\n");
        let b = c.parse(root, FileId(0), "flow a:\n  finish\n");
        assert!(Arc::ptr_eq(&a.0, &b.0));
        assert_eq!(c.stats(), (1, 1));
        // Another id is another entry: its spans differ.
        c.parse(root, FileId(1), "flow a:\n  finish\n");
        assert_eq!(c.stats(), (1, 2));
        c.sweep();
        assert_eq!(c.len(), 2);
        c.parse(root, FileId(0), "flow a:\n  finish\n");
        c.sweep();
        assert_eq!(c.len(), 1);
    }
}
