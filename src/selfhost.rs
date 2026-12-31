//! The front end written in prom: what `prom check`, `run`, `test`,
//! `replay`, `serve`, `build`, `lsp`, `fmt`, `tokens` and `ast` read (and
//! check) a project with (spec/typed.md §6.55), the only one since the
//! Rust lexer, parser and checker were removed (§6.62).
//!
//! The lexer, the parser and the checker written in prom (`selfhost/`) are
//! built into the binary, compiled: when prom is built, `build.rs` reads
//! them with themselves, as compiled from the seed (`stage0/seed/`,
//! spec/typed.md §6.57), makes their typed program
//! with the prom checker's types and, for `native`, its machine code, and
//! links both into prom ([`IMAGE`], the code in prom's text; §6.50). On the typed engines,
//! loading them (once per process) reads that program and puts that code
//! in place: nothing is parsed, lowered, verified, compiled or read from a
//! cache. The project they run in then has the declarations of their
//! flows without the flows' bodies, which the program replaces; the
//! project with every tree ([`whole`], decoded from trees `build.rs` read
//! too, [`ParseCache::prebuilt`]) is made only for what needs them: the
//! flows that run with every value `dyn`, tests. They run on
//! the engine `PROM_ENGINE` picks, in one run of `checker.check_sources`:
//! `parser.read_of` reads each file of the project (tokens, tree and syntax
//! errors) and `checker.check` gives the whole document of `prom check
//! --json` (`spec/diagnostics.md`), the trees going from one to the other
//! as they are (spec/typed.md §6.7).
//!
//! In the browser playground (WebAssembly: one thread, no files), the
//! selfhost programs run on the typed VM, on their typed program linked
//! into it as into prom (`IMAGE`, made by `build.rs` on a 64-bit machine,
//! laid out there as in WebAssembly; spec/typed.md §6.63), without machine
//! code, a file and its documents read and checked in one run by
//! [`load_memory`] and colored by [`tokens`] (§6.59).
//!
//! Loading the project (finding its root, reading `prom.toml`, listing its
//! files) stays in Rust: the problems found there (E0200, E0205, E0209) are
//! given to the prom checker as `earlier`. Everything else, the syntax
//! errors included, comes from prom.
//!
//! The selfhost programs run on their machine code linked into prom
//! whatever engine runs the user's program ([`engine`]), and on the typed
//! virtual machine in a binary without that code.

#[cfg(not(target_arch = "wasm32"))]
use crate::cache::SelfhostCache;
use crate::cache::{self, ParseCache};
use crate::check_json;
use crate::diag::{Diagnostic, Severity};
use crate::project::{self, Project};
use crate::runtime::Linked;
use crate::runtime::{Ai, Answer, AskRequest, Engine, Halt, Runtime};
#[cfg(not(target_arch = "wasm32"))]
use crate::runtime::{GivenTyped, TakenTyped};
use crate::span::{FileId, SourceFile, Span};
#[cfg(not(target_arch = "wasm32"))]
use crate::typed::Layouts;
#[cfg(not(target_arch = "wasm32"))]
use crate::typed::image::{self, Loaded};
#[cfg(not(target_arch = "wasm32"))]
use crate::types::TypeId;
use crate::value::Value;
use serde_json::Value as Json;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::sync::OnceLock;

/// The paths of the files of the selfhost project, as they are in
/// `selfhost/`: `prom.toml`, then the `.prom` files by name.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const PATHS: [&str; 17] = [
    "prom.toml",
    "calls.prom",
    "checker.prom",
    "dump.prom",
    "estimate.prom",
    "fmt.prom",
    "lexer.prom",
    "lower.prom",
    "lsp.prom",
    "offline.prom",
    "output.prom",
    "parser.prom",
    "places.prom",
    "serve.prom",
    "statements.prom",
    "store.prom",
    "values.prom",
];

/// The selfhost project's `prom.toml`, which loading it reads.
#[cfg(not(target_arch = "wasm32"))]
const CONFIG_TEXT: &str = include_str!("../selfhost/prom.toml");

/// The selfhost project, as it is in `selfhost/`: in the copy of these
/// sources `build.rs` runs (`prom-stage0`), which reads them.
#[cfg(all(prom_stage0, not(target_arch = "wasm32")))]
const SOURCES: &[(&str, &str)] = &[
    ("prom.toml", CONFIG_TEXT),
    ("calls.prom", include_str!("../selfhost/calls.prom")),
    ("checker.prom", include_str!("../selfhost/checker.prom")),
    ("dump.prom", include_str!("../selfhost/dump.prom")),
    ("estimate.prom", include_str!("../selfhost/estimate.prom")),
    ("fmt.prom", include_str!("../selfhost/fmt.prom")),
    ("lexer.prom", include_str!("../selfhost/lexer.prom")),
    ("lower.prom", include_str!("../selfhost/lower.prom")),
    ("lsp.prom", include_str!("../selfhost/lsp.prom")),
    ("offline.prom", include_str!("../selfhost/offline.prom")),
    ("output.prom", include_str!("../selfhost/output.prom")),
    ("parser.prom", include_str!("../selfhost/parser.prom")),
    ("places.prom", include_str!("../selfhost/places.prom")),
    ("serve.prom", include_str!("../selfhost/serve.prom")),
    (
        "statements.prom",
        include_str!("../selfhost/statements.prom"),
    ),
    ("store.prom", include_str!("../selfhost/store.prom")),
    ("values.prom", include_str!("../selfhost/values.prom")),
];

/// The path and text of each file of the selfhost project ([`PATHS`]), in
/// order.
#[cfg(all(prom_stage0, not(target_arch = "wasm32")))]
pub(crate) fn sources() -> &'static [(&'static str, &'static str)] {
    SOURCES
}

/// The texts of the selfhost sources, written by `build.rs`
/// ([`linking::write_texts`]) and packed (`cache::pack`, spec/typed.md
/// §6.67): a native `prom` runs the program linked into it and never reads
/// them but to show a place in them, to read the whole project
/// ([`whole`]) or in tests.
#[cfg(all(not(prom_stage0), not(target_arch = "wasm32")))]
static TEXTS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/selfhost.text"));

/// The path and text of each file of the selfhost project ([`PATHS`]), in
/// order: [`TEXTS`] unpacked the first time they are asked for.
#[cfg(all(not(prom_stage0), not(target_arch = "wasm32")))]
pub(crate) fn sources() -> &'static [(&'static str, &'static str)] {
    static SOURCES: OnceLock<Vec<(&'static str, &'static str)>> = OnceLock::new();
    SOURCES.get_or_init(|| {
        cache::pack::unpacked(TEXTS)
            .and_then(linking::read_texts)
            .filter(|files| files.iter().map(|(p, _)| *p).eq(PATHS))
            .expect("the texts of the selfhost sources linked into prom are whole")
    })
}

/// The text of the `at`th file of [`sources`]: what a file of the
/// selfhost project linked into prom shows when it is asked for its text
/// ([`crate::span::SourceMap::set_later`]).
#[cfg(not(target_arch = "wasm32"))]
fn text_of(at: usize) -> &'static str {
    sources()[at].1
}

/// The trees and syntax errors of the `.prom` files of [`sources`], read
/// by `build.rs` when prom was built, each with the text it was read from,
/// packed in a native build (spec/typed.md §6.67): [`prebuilt`] unpacks
/// them.
#[cfg(not(target_arch = "wasm32"))]
static PREBUILT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/selfhost.ast"));

/// [`PREBUILT`] unpacked, the first time they are needed: by [`whole`],
/// which only a run that leaves the typed engines and tests need.
#[cfg(not(target_arch = "wasm32"))]
fn prebuilt() -> &'static [u8] {
    static TREES: OnceLock<&'static [u8]> = OnceLock::new();
    TREES.get_or_init(|| {
        cache::pack::unpacked(PREBUILT)
            .expect("the trees of the selfhost sources linked into prom are whole")
    })
}

/// The selfhost programs as `build.rs` compiled them when prom was built
/// ([`linking::build`]): the trees of their declarations without the
/// flows' bodies, their typed program and what their machine code needs.
/// Empty in the copy of these sources `build.rs` runs (`prom-stage0`).
/// In the browser playground, the same but for the machine code
/// (spec/typed.md §6.63).
static IMAGE: &[u8] = &IMAGE_ALIGNED.0;

/// [`IMAGE`]'s bytes, at a multiple of 8 in the binary: parts of it are
/// used where they are (spec/typed.md §6.53).
static IMAGE_ALIGNED: &Aligned<[u8]> =
    &Aligned(*include_bytes!(concat!(env!("OUT_DIR"), "/selfhost.image")));

/// Bytes at a multiple of 8.
#[repr(C, align(8))]
struct Aligned<T: ?Sized>(T);

// `linked_code`: the first byte of the selfhost programs' machine code,
// linked into prom's text by `build.rs` (spec/typed.md §6.50), or `None`
// when it was not (another target than the machine's, no `native`).
#[cfg(not(target_arch = "wasm32"))]
include!(concat!(env!("OUT_DIR"), "/selfhost_code.rs"));

/// How much stack the prom lexer, parser and checker get: they recurse
/// deeply, and so does the interpreter running them.
pub const STACK_BYTES: usize = 512 * 1024 * 1024;

/// The selfhost project, loaded from the sources built into the binary, and
/// where its lexer, parser and checker are.
pub struct Selfhost {
    /// What the selfhost programs run in: on the typed engines, with the
    /// program linked into prom, the declarations without the flows'
    /// bodies ([`whole`] has them).
    pub project: &'static Project,
    pub lexer: usize,
    pub parser: usize,
    pub checker: usize,
    /// `prom fmt` (`selfhost/fmt.prom`): `None` in the programs of a seed
    /// made before it was written, which only ever compile the sources.
    pub fmt: Option<usize>,
    /// `prom lsp`'s answers (`selfhost/lsp.prom`): `None` in the programs
    /// of a seed made before it was written.
    pub lsp: Option<usize>,
    /// `prom run --estimate` and `prom test --estimate`
    /// (`selfhost/estimate.prom`): `None` in the programs of a seed made
    /// before it was written.
    pub estimate: Option<usize>,
    /// What `prom check` prints (`selfhost/output.prom`): `None` in the
    /// programs of a seed made before it was written.
    pub output: Option<usize>,
    /// What `prom tokens` and `prom ast` print (`selfhost/dump.prom`):
    /// `None` in the programs of a seed made before it was written.
    pub dump: Option<usize>,
    /// Lowering's types (`selfhost/lower.prom`, spec/typed.md §6.82):
    /// `None` in the programs of a seed made before it was written.
    pub lower: Option<usize>,
    /// The store (`selfhost/store.prom`, spec/system.md §15, typed.md
    /// §6.86): `None` in the programs of a seed made before it was
    /// written, and in the browser playground.
    pub store: Option<usize>,
    /// `prom serve` (`selfhost/serve.prom`, spec/system.md §13, typed.md
    /// §6.94): `None` in the programs of a seed made before it was
    /// written, and in the browser playground.
    pub serve: Option<usize>,
    /// The flows and records of each file by name, from the image linked
    /// into prom (by file id): `None` when the project has its trees.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    names: Option<Vec<&'static [u8]>>,
    /// The problems found loading the embedded sources and reading their
    /// trees: none.
    pub problems: Vec<Diagnostic>,
}

static LOADED: OnceLock<Selfhost> = OnceLock::new();

/// The selfhost project, loaded on first use and kept for the rest of the
/// process: on the typed engines, run on the program linked into prom
/// (spec/typed.md §6.50); else [`whole`]. While prom is built
/// (`prom-stage0`), those of the seed ([`linking::build`], §6.57).
pub fn selfhost() -> &'static Selfhost {
    #[cfg(prom_stage0)]
    if let Some(sh) = linking::seeded() {
        return sh;
    }
    LOADED.get_or_init(load_selfhost)
}

#[cfg(not(target_arch = "wasm32"))]
static WHOLE: OnceLock<(Project, Vec<Diagnostic>)> = OnceLock::new();

/// The selfhost project with every tree, made the first time it is
/// needed, and the problems found in it (none). Its trees are the ones
/// built into prom ([`prebuilt`]), read by the prom parser when prom was
/// built, and so are its types.
#[cfg(not(target_arch = "wasm32"))]
pub fn whole() -> &'static Project {
    &whole_and_problems().0
}

#[cfg(not(target_arch = "wasm32"))]
fn whole_and_problems() -> &'static (Project, Vec<Diagnostic>) {
    WHOLE.get_or_init(|| {
        let (mut p, problems) = project::from_memory_cached(
            sources(),
            &ParseCache::prebuilt(prebuilt()),
            Path::new(""),
        );
        // Lowered, when it is (a run that leaves the typed engines, no
        // typed program linked into prom, tests), with the types and TIR
        // `selfhost/lower.prom` gave of the selfhost programs when prom was
        // built (spec/typed.md §6.60, §6.96).
        p.shapes.carry_types(prebuilt_types);
        grant_store(&mut p);
        (p, problems)
    })
}

/// What `selfhost/lower.prom` gave of the selfhost programs when prom was
/// built: the types lowering takes and the TIR of every flow (spec/tir-codec.md
/// §9, spec/typed.md §6.96), after their trees in `trees`
/// ([`linking::build`] writes them).
#[cfg(not(target_arch = "wasm32"))]
fn prebuilt_lowered(trees: &'static [u8]) -> Option<&'static [u8]> {
    let mut r = cache::bytes::Reader::new(trees);
    for _ in 0..r.len()? {
        let n = r.len()?;
        r.bytes(n)?;
        for _ in 0..r.len()? {
            let n = r.len()?;
            r.bytes(n)?;
        }
    }
    let n = r.len()?;
    let lowered = r.bytes(n)?;
    r.at_end().then_some(lowered)
}

/// The types [`whole`] is lowered with: what `selfhost/lower.prom` gave of
/// the selfhost programs when prom was built ([`prebuilt_lowered`]), each
/// flow's TIR with them. They are linked into prom with the trees they
/// were made from: bytes that cannot be read (never, but for a bug) stop
/// the process.
#[cfg(not(target_arch = "wasm32"))]
fn prebuilt_types(p: &Project) -> crate::types::Types {
    let read = prebuilt_lowered(prebuilt())
        .ok_or_else(|| "prom carries none".to_string())
        .and_then(|bytes| crate::prom_types::decode(p, bytes));
    match read {
        Ok(types) => types,
        Err(e) => panic!("the types of the selfhost programs linked into prom: {e}"),
    }
}

/// The parts of [`IMAGE`] ([`linking::build`] writes them): the selfhost
/// programs' declarations, whether every flow runs typed, the typed program
/// and what its machine code needs (empty without it).
struct Image {
    /// For each file of [`sources`], in turn: the bytes of its declarations
    /// (`decls::codec`, spec/typed.md §6.79), empty for a file that is not
    /// a `.prom` one.
    decls: Vec<&'static [u8]>,
    /// For each file of [`sources`], in turn: its flows and records by
    /// name ([`linking::names`]), so that a run finds the declaration it
    /// starts with without decoding the file's tree (spec/typed.md §6.53).
    names: Vec<&'static [u8]>,
    all_typed: bool,
    program: &'static [u8],
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    native: &'static [u8],
}

/// The version of [`IMAGE`]'s layout: 7 has each file's declarations
/// rather than a tree of them (spec/typed.md §6.79).
const IMAGE_FORMAT: u64 = 7;

/// [`IMAGE`] read, for the files of [`sources`].
#[cfg(not(target_arch = "wasm32"))]
fn linked_image() -> Option<Image> {
    image_of(PATHS.len())
}

/// [`IMAGE`] read, for a project of `files` files: `None` when it is not
/// one (empty: nothing was linked).
fn image_of(files: usize) -> Option<Image> {
    let mut r = cache::bytes::Reader::new(IMAGE);
    if r.uint()? != IMAGE_FORMAT {
        return None;
    }
    let mut part = || -> Option<&'static [u8]> {
        let n = r.len()?;
        r.bytes(n)
    };
    let mut decls = Vec::with_capacity(files);
    let mut names = Vec::with_capacity(files);
    for _ in 0..files {
        decls.push(part()?);
        names.push(part()?);
    }
    // The padding that puts the program at a multiple of 8.
    part()?;
    let program = part()?;
    let native = part()?;
    let all_typed = r.bool()?;
    r.at_end().then_some(Image {
        decls,
        names,
        all_typed,
        program,
        native,
    })
}

/// Before a process that ran the selfhost programs ends, once what it
/// prints is written: when their machine code was not in the user's cache
/// whole and is being compiled meanwhile, waits for it to be done and
/// written there ([`cache::user_dir`]), so that the next command finds the
/// code of the whole program (spec/typed.md §6.49). A command on a small
/// project ends long before every flow is compiled: without this the code
/// would be written a few flows at a time, over hundreds of commands,
/// each of them also making the fingerprints of every flow again. Nothing
/// when the code was found, or the selfhost programs did not run.
#[cfg(not(target_arch = "wasm32"))]
pub fn wait_for_native_code() {
    if let Some(sh) = LOADED.get() {
        sh.project.shapes.finish_workers();
    }
}

/// The image linked into prom when the selfhost programs run on it, and
/// their machine code if it is linked and they run on it: when their
/// engine ([`engine`]) is a typed one, unless
/// `PROM_SELFHOST_LINKED=0` (the program then made from the trees when
/// the selfhost programs first run, and its code compiled then, as on a
/// target nothing is linked for: for tests, and to compare).
#[cfg(not(target_arch = "wasm32"))]
fn image_and_code() -> Option<(Image, Option<&'static u8>)> {
    let image = linked_image().filter(|_| engine().takes_typed() && linked_wanted())?;
    Some((image, linked_code().filter(|_| engine() == Engine::Native)))
}

/// Whether the program linked into prom is to be used: not with
/// `PROM_SELFHOST_LINKED=0`.
#[cfg(not(target_arch = "wasm32"))]
fn linked_wanted() -> bool {
    std::env::var_os("PROM_SELFHOST_LINKED").is_none_or(|v| v != "0")
}

/// Whether this binary has the selfhost programs' typed program and their
/// machine code linked into it, and the native engine to run that code
/// (spec/typed.md §6.50): what makes the front end written in prom the
/// default (§6.55). Not on another target than the machine's, without
/// `native`, or on WebAssembly.
#[cfg(not(target_arch = "wasm32"))]
pub fn has_linked_code() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| {
        Engine::native_available()
            && linked_code().is_some()
            && linked_image().is_some_and(|i| i.all_typed && !i.native.is_empty())
    })
}

/// The engine the selfhost programs run on (spec/typed.md §6.55): their
/// machine code linked into prom, whatever engine runs the program they
/// read (`PROM_ENGINE` and `--native` choose the engine of the user's
/// program, not of prom's own front end); in a binary with their typed
/// program linked but not their machine code (built without `native`),
/// the typed VM, whatever the program's engine (§6.60); else, with
/// `PROM_SELFHOST_LINKED=0`, when blocks are counted, or in a binary
/// without either, the engine of the program.
pub(crate) fn engine() -> Engine {
    // In the browser playground, the typed VM, whatever engine runs the
    // program they read (spec/typed.md §6.59).
    #[cfg(target_arch = "wasm32")]
    return Engine::Vm;
    #[cfg(not(target_arch = "wasm32"))]
    return native_engine();
}

/// [`engine`] where there are threads and linked programs.
#[cfg(not(target_arch = "wasm32"))]
fn native_engine() -> Engine {
    if linked_wanted() && Engine::Vm.takes_typed() {
        if has_linked_code() {
            return Engine::Native;
        }
        if has_linked_program() {
            return Engine::Vm;
        }
    }
    Engine::default_engine()
}

/// Whether this binary has the selfhost programs' typed program linked
/// into it, every flow of it typed (spec/typed.md §6.50): every 64-bit
/// little-endian target, with or without `native`.
#[cfg(not(target_arch = "wasm32"))]
fn has_linked_program() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| linked_image().is_some_and(|i| i.all_typed))
}

/// A runtime of the selfhost programs, on their engine ([`engine`]).
fn runtime(p: &'static Project) -> Runtime<'static, 'static> {
    let mut rt = Runtime::new(p, &NoAi);
    rt.engine = engine();
    rt
}

/// The program linked into prom, being read since [`read_ahead`], until
/// [`load_selfhost`] takes it.
#[cfg(not(target_arch = "wasm32"))]
static AHEAD: std::sync::Mutex<Option<Linked>> = std::sync::Mutex::new(None);

/// Starts reading the program linked into prom (and putting its code in
/// place), on threads of their own, when the selfhost programs are about
/// to run and are not loaded yet: the first thing `prom check --selfhost`
/// does, so that it is read while everything else is (spec/typed.md
/// §6.51). The thread that loads the selfhost programs decodes the
/// declarations meanwhile ([`load_selfhost`], §6.52).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_ahead() {
    if LOADED.get().is_some() {
        return;
    }
    let mut ahead = AHEAD.lock().unwrap_or_else(|e| e.into_inner());
    if ahead.is_some() {
        return;
    }
    if let Some((i, code)) = image_and_code() {
        *ahead = Some(Linked::new(i.program, i.native, code, whole));
    }
}

/// The selfhost project's `prom.toml` read, if it has one, as the project
/// reads it ([`project::config_of`]).
#[cfg(not(target_arch = "wasm32"))]
type Config = Option<project::ConfigRead>;

#[cfg(not(target_arch = "wasm32"))]
fn config() -> Config {
    (PATHS[0] == project::CONFIG_FILE).then(|| project::config_of(CONFIG_TEXT))
}

#[cfg(not(target_arch = "wasm32"))]
fn load_selfhost() -> Selfhost {
    let image = image_and_code();
    let code = image.as_ref().and_then(|(_, c)| *c);
    let image = image.map(|(i, _)| i);
    // The program is read while the project is made: since `read_ahead`,
    // or from now on.
    let early = AHEAD.lock().unwrap_or_else(|e| e.into_inner()).take();
    let linked = match (early, &image) {
        (_, None) => None,
        (Some(l), Some(_)) => Some(l),
        (None, Some(i)) => Some(Linked::new(i.program, i.native, code, whole)),
    };
    let (project, problems): (&'static Project, Vec<Diagnostic>) = match &image {
        // Every flow runs typed: the program never needs their bodies, and
        // the declarations are all the project needs.
        Some(i) if i.all_typed => {
            // Each file's declarations decoded when first read: a check
            // reads none, finding the flow it runs and the records it
            // gives by name in the image ([`Selfhost::decl_of`],
            // spec/typed.md §6.53). The project has no tree (§6.79): the
            // declarations of the selfhost sources have no syntax errors
            // (tested), so none are left unsaid; bytes that are not whole
            // (never) stop the process.
            let cf = config();
            // The files with the text of `prom.toml` alone: each `.prom`
            // file's is unpacked the first time it is asked for (to show a
            // place in it, never on the way of a check), spec/typed.md
            // §6.67.
            let files: &'static [(&'static str, &'static str)] = Box::leak(
                PATHS
                    .iter()
                    .map(|&path| match path == project::CONFIG_FILE {
                        true => (path, CONFIG_TEXT),
                        false => (path, ""),
                    })
                    .collect(),
            );
            let (mut p, problems) = project::from_memory_trees(
                files,
                &|path, _| {
                    let at = PATHS.iter().position(|p| *p == path)?;
                    let (bytes, path) = (*i.decls.get(at)?, PATHS[at]);
                    Some((
                        project::Ast::lazy_decls(move || {
                            match crate::decls::codec::decode(bytes) {
                                Some(decls) => decls,
                                None => {
                                    panic!("the declarations linked into prom are whole ({path})")
                                }
                            }
                        }),
                        vec![],
                    ))
                },
                cf,
            );
            let later: Vec<(FileId, usize)> = p
                .sources
                .files()
                .filter_map(|(id, f)| {
                    let at = PATHS.iter().position(|q| f.path == Path::new(q))?;
                    PATHS[at].ends_with(".prom").then_some((id, at))
                })
                .collect();
            for (id, at) in later {
                p.sources.set_later(id, text_of, at);
            }
            // Never lowered (every flow is in the program linked into
            // prom; one that leaves it runs on [`whole`]): it has no trees
            // to lower.
            p.shapes.carry_types(never_lowered);
            grant_store(&mut p);
            (Box::leak(Box::new(p)), problems)
        }
        _ => {
            let (p, problems) = whole_and_problems();
            (p, problems.clone())
        }
    };
    let at = |rel: &str| {
        project
            .modules
            .iter()
            .position(|m| m.rel == rel)
            .unwrap_or_else(|| panic!("the selfhost project has no module {rel}"))
    };
    let (lexer, parser, checker) = (at("/lexer"), at("/parser"), at("/checker"));
    let fmt = Some(at("/fmt"));
    let lsp = Some(at("/lsp"));
    let estimate = Some(at("/estimate"));
    let output = Some(at("/output"));
    let dump = Some(at("/dump"));
    let lower = Some(at("/lower"));
    let store = Some(at("/store"));
    let serve = Some(at("/serve"));
    if let Some(linked) = linked {
        project.shapes.link(linked);
    }
    // Without machine code linked into prom (`native` on a target the
    // selfhost programs could not be compiled for when prom was built):
    // compiled when they first run, and kept in the store, the same for
    // every project they check (spec/typed.md §6.49, §6.86). The layout
    // before the store, `.prom-cache/` in the user's cache, is retired.
    if code.is_none()
        && let Some(dir) = cache::user_dir()
    {
        cache::gc::used_by(&dir);
        project.shapes.keep_code_in(dir);
    }
    let names = image.filter(|i| i.all_typed).map(|i| i.names);
    Selfhost {
        project,
        lexer,
        parser,
        checker,
        fmt,
        lsp,
        estimate,
        output,
        dump,
        lower,
        store,
        serve,
        names,
        problems,
    }
}

/// The seed of the selfhost sources as they are now, which `build.rs`
/// writes for the browser playground when it links no typed program into
/// it (never, but for a build that could not make one; spec/typed.md
/// §6.59): their trees and the prom checker's types for them, from which
/// they are lowered when they first run, on the typed VM ([`engine`]).
/// Empty with the typed program ([`FILES`]).
#[cfg(target_arch = "wasm32")]
static SEED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/selfhost.seed"));

/// With the typed program linked into the browser playground ([`IMAGE`]),
/// the path and text of each selfhost source (`linking::write_files`), the
/// files of the project it runs in (spec/typed.md §6.63); else empty.
#[cfg(target_arch = "wasm32")]
static FILES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/selfhost.files"));

/// How deep the selfhost programs' flows may run each other in the browser
/// playground: as deep as anywhere else (`MAX_DEPTH` in `src/runtime.rs`
/// outside WebAssembly), so that a program nested too deeply for the prom
/// checker is too deep where it is for `prom check`, rather than the 250
/// levels a program's own flows get there (spec/typed.md §6.59,
/// `playground/test-depth.sh` measures how deep Chrome lets them go).
#[cfg(target_arch = "wasm32")]
pub const SELFHOST_MAX_DEPTH: usize = 1000;

/// In the browser playground, the selfhost programs run on the typed
/// program linked into it ([`IMAGE`], spec/typed.md §6.63): the project
/// made of the selfhost sources ([`FILES`]) and the declarations of the
/// image, each file's decoded when first read, as [`load_selfhost`] makes
/// it where there are threads. Without them (a build that could not make
/// the image), the seed's ([`SEED`]), lowered when each flow first runs
/// (§6.59).
#[cfg(target_arch = "wasm32")]
fn load_selfhost() -> Selfhost {
    let fail = |e: String| -> ! { panic!("the selfhost programs built into the playground: {e}") };
    let linked = linking::read_files(FILES).and_then(|files| {
        let image = image_of(files.len()).filter(|i| i.all_typed)?;
        Some((files, image))
    });
    let Some((files, i)) = linked else {
        return linking::Seed::read(SEED)
            .and_then(|seed| seed.selfhost())
            .unwrap_or_else(|e| fail(e));
    };
    let files: &'static [(&'static str, &'static str)] = Box::leak(files.into());
    let config = files
        .first()
        .filter(|(p, _)| *p == project::CONFIG_FILE)
        .map(|(_, t)| project::config_of(t));
    let (p, problems) = project::from_memory_trees(
        files,
        &|path, _| {
            let at = files.iter().position(|(p, _)| *p == path)?;
            let bytes = *i.decls.get(at)?;
            Some((
                project::Ast::lazy_decls(move || match crate::decls::codec::decode(bytes) {
                    Some(decls) => decls,
                    None => panic!("the declarations linked into the playground are whole"),
                }),
                vec![],
            ))
        },
        config,
    );
    if !problems.is_empty() {
        fail(format!("the project has problems: {problems:?}"));
    }
    // Never lowered: every flow is in the program linked in.
    p.shapes.carry_types(never_lowered);
    let project: &'static Project = Box::leak(Box::new(p));
    let at = |rel: &str| {
        project
            .modules
            .iter()
            .position(|m| m.rel == rel)
            .unwrap_or_else(|| fail(format!("no module {rel}")))
    };
    let (lexer, parser, checker) = (at("/lexer"), at("/parser"), at("/checker"));
    // The tools the playground never runs are not in its project
    // (`linking::PLAYGROUND_LEFT_OUT`).
    let found = |rel: &str| project.modules.iter().position(|m| m.rel == rel);
    let (fmt, lsp, estimate) = (found("/fmt"), found("/lsp"), found("/estimate"));
    let (output, dump, lower) = (found("/output"), found("/dump"), found("/lower"));
    let store = found("/store");
    let serve = found("/serve");
    project.shapes.link(Linked::new(i.program, no_whole));
    Selfhost {
        project,
        lexer,
        parser,
        checker,
        fmt,
        lsp,
        estimate,
        output,
        dump,
        lower,
        store,
        serve,
        names: Some(i.names),
        problems,
    }
}

/// The types of the selfhost project made of the declarations linked into
/// prom (or the playground), which is never lowered: every flow of it is
/// in the program linked in.
fn never_lowered(_: &Project) -> crate::types::Types {
    panic!("the selfhost programs linked into prom are never lowered")
}

/// The selfhost project with every tree, for a flow that leaves the typed
/// VM: none does in the browser playground, which has the typed program
/// linked only when every flow of it runs typed (spec/typed.md §6.63), and
/// carries no trees then.
#[cfg(target_arch = "wasm32")]
fn no_whole() -> &'static Project {
    panic!("every flow of the selfhost programs linked into the playground runs typed")
}

/// The types lowering takes, in the browser playground, for a project
/// whose check gave none: one with errors, which is never run, so none.
#[cfg(target_arch = "wasm32")]
pub(crate) fn types_again(_: &Project) -> crate::types::Types {
    crate::types::Types::default()
}

/// A project held in memory ([`project::from_memory`]), read and checked
/// by the front end written in prom (spec/typed.md §6.59): the browser
/// playground's, where there are no threads, no files and no cache. The
/// prom lexer, parser and checker read and check its files in one run of
/// `checker.check_sources`,
/// the tree of every module is the prom parser's, read back into the Rust
/// tree, and the types lowering takes are the prom checker's, as for
/// `load_typed_then`. Gives the project and the document of `prom check
/// --json`; the trees are there when the document has no errors.
pub fn load_memory(files: &[(&str, &str)]) -> (Project, Result<Json, String>) {
    let (mut project, earlier) =
        project::from_memory_cached(files, &ParseCache::unread(), Path::new(""));
    project.browser = true;
    let out = check_memory(&project, &earlier);
    let doc = out.and_then(|(doc, reads, typing)| {
        let errors = doc["errors"].as_u64().unwrap_or(0);
        if reads.len() != project.modules.len() {
            return Err("the prom parser read fewer files than the project has".into());
        }
        let sources = &project.sources;
        for (m, read) in project.modules.iter_mut().zip(&reads) {
            match tree_of(sources.get(m.file), m.file, read) {
                Ok(tree) => m.ast = Arc::new(tree).into(),
                // As in `load_typed_then`: a file with syntax errors is
                // never run.
                Err(_) if errors > 0 => {}
                Err(e) => return Err(format!("cannot read the tree of {}: {e}", m.rel)),
            }
        }
        project.shapes.clear_types();
        project.shapes.type_with(prom_types);
        if errors == 0
            && let Some(typing) = typing
        {
            project.shapes.give_typing(typing);
        }
        project.lower_reported(&doc);
        Ok(doc)
    });
    (project, doc)
}

/// The tokens of `source` as the prom lexer reads it (`lexer.tokens_of`),
/// each with its place in the text ([`crate::ast_read::spanned`]): what the
/// browser playground colors a file by (spec/typed.md §6.59).
pub fn tokens(source: &str) -> Result<Vec<crate::ast_read::Spanned>, String> {
    let out = run_once(
        selfhost().lexer,
        "tokens_of",
        vec![("source", Value::text(source))],
    )?;
    let file = SourceFile::new(Default::default(), source.to_string());
    crate::ast_read::spanned(&file, &out)
}

/// Runs the flow `flow` of the selfhost module `m` once, on this thread
/// (the run starts one of its own with a large stack where there are
/// threads, [`Runtime::run`]), with values this module builds itself, as
/// `Session::run` does but without a session: [`load_memory`] and
/// [`tokens`], for the browser playground.
fn run_once(m: usize, flow: &str, inputs: Vec<(&str, Value)>) -> Result<Value, String> {
    let sh = selfhost();
    let mut rt = runtime(sh.project);
    rt.trusted = true;
    // As deep as `prom` lets them go, not the playground's 250 levels for
    // a program's own flows (a build that measures how deep a browser
    // goes lets them go as deep as it lets those).
    #[cfg(target_arch = "wasm32")]
    {
        rt.max_depth = rt.max_depth.max(SELFHOST_MAX_DEPTH);
    }
    // Only the flows it runs and those they run are built into the
    // playground (spec/typed.md §6.66).
    #[cfg(target_arch = "wasm32")]
    if !linking::PLAYGROUND_ROOTS.contains(&(sh.project.modules[m].rel.as_str(), flow)) {
        return Err(format!(
            "the flow {flow} of the selfhost programs is not built into the playground"
        ));
    }
    let f = rt
        .flow(m, flow)
        .ok_or_else(|| format!("the selfhost project has no flow {flow}"))?;
    let inputs = inputs
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect::<HashMap<_, _>>();
    rt.run(m, f, inputs).map_err(|h| match h {
        Halt::Stop(m) | Halt::Error(m) | Halt::NeedsAi(m) => m,
    })
}

/// [`load_memory`]'s check: one run of `checker.check_sources`
/// ([`run_once`]), asked for what the prom parser read of
/// every module and for the types lowering takes. The project's files are
/// those it holds.
fn check_memory(
    p: &Project,
    earlier: &[Diagnostic],
) -> Result<(Json, Vec<Value>, Option<Value>), String> {
    let files = p
        .sources
        .files()
        .map(|(_, f)| file_value(&p.root, &f.path))
        .collect();
    let sources = p
        .modules
        .iter()
        .map(|m| {
            record(vec![
                ("name", Value::text(m.rel.as_str())),
                ("short", Value::text(m.short.as_str())),
                ("file", Value::text(relative(&p.root, &m.path))),
                ("source", Value::text(p.sources.get(m.file).text())),
            ])
        })
        .collect();
    let input = project_record(p, earlier, "", vec![], Some(files), true);
    let out = run_once(
        selfhost().checker,
        "check_sources",
        vec![
            ("project", input),
            ("sources", Value::list(sources)),
            ("give_reads", Value::Bool(true)),
            ("hold", Value::Bool(false)),
        ],
    )?;
    let Value::Record(out) = out else {
        return Err("check_sources gives a record".into());
    };
    let report = out
        .get("report")
        .cloned()
        .unwrap_or(Value::Missing)
        .to_json();
    let reads = match out.get("reads") {
        Some(Value::List(l)) => l.iter().cloned().collect(),
        _ => vec![],
    };
    let typing = match out.get("typing") {
        Some(Value::Missing) | None => None,
        Some(t) => Some(t.clone()),
    };
    Ok((report, reads, typing))
}

/// What a declaration [`Selfhost::decl_of`] looks for is.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeclKind {
    Flow = 0,
    Record = 1,
}

#[cfg(not(target_arch = "wasm32"))]
impl Selfhost {
    /// The place among the declarations of module `m` of the flow or
    /// record `name`: from the names linked into prom when the program is,
    /// without decoding the module's tree; else from its declarations
    /// ([`crate::decls`]).
    pub(crate) fn decl_of(&self, m: usize, kind: DeclKind, name: &str) -> Option<usize> {
        let module = self.project.modules.get(m)?;
        if let Some(names) = &self.names {
            let mut r = cache::bytes::Reader::new(names.get(module.file.0 as usize)?);
            for _ in 0..r.len()? {
                let (k, decl, n) = (r.u8()?, usize::try_from(r.uint()?).ok()?, r.str()?);
                if k == kind as u8 && n == name {
                    return Some(decl);
                }
            }
            return None;
        }
        module.decls().decls.iter().position(|d| match (d, kind) {
            (crate::decls::Decl::Flow(f), DeclKind::Flow) => f.name == name,
            (crate::decls::Decl::Record(r), DeclKind::Record) => r.name == name,
            _ => false,
        })
    }
}

/// The AI of the selfhost programs: they never ask, so a question is an
/// error.
struct NoAi;

impl Ai for NoAi {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        Err(Halt::Error(format!(
            "the prom checker asked the AI ({}); it never should",
            req.key.step
        )))
    }
}

/// Run `f` on a thread with [`STACK_BYTES`] of stack, and give its result.
#[cfg(not(target_arch = "wasm32"))]
pub fn on_large_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        let run = std::thread::Builder::new()
            .name("prom-selfhost".into())
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || {
                LARGE_STACK.set(true);
                f()
            })
            .expect("cannot start a thread for the prom checker");
        match run.join() {
            Ok(v) => v,
            Err(e) => std::panic::resume_unwind(e),
        }
    })
}

/// Starts a thread of its own, named `name`, with [`STACK_BYTES`] of stack,
/// that runs `f`: the selfhost programs run on it as they are (the store's
/// writers, `crate::cache::store`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn spawn_large(
    name: &str,
    f: impl FnOnce() + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(STACK_BYTES)
        .spawn(move || {
            LARGE_STACK.set(true);
            f()
        })
}

/// Whether this thread has [`STACK_BYTES`] of stack: one
/// [`on_large_stack`] started, or the one that checks a project for
/// `prom check --selfhost`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn on_large_stack_now() -> bool {
    LARGE_STACK.get()
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// Whether this thread is one [`on_large_stack`] started: the selfhost
    /// programs run on it as they are, without a thread of their own.
    static LARGE_STACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A hash of the selfhost sources built into prom: part of the key of what
/// `prom check --selfhost` keeps in `.prom-cache/selfhost/`. It is
/// [`cache::hash128`] of each path and text of [`sources`], as `u64`,
/// worked out by `build.rs` from the same files (`PROM_SELFHOST_SOURCES_HASH`)
/// rather than over 400 KB at the start of every `--selfhost` run.
#[cfg(not(target_arch = "wasm32"))]
pub fn sources_hash() -> u64 {
    const HASH: u64 = match u64::from_str_radix(env!("PROM_SELFHOST_SOURCES_HASH"), 16) {
        Ok(h) => h,
        Err(_) => panic!("PROM_SELFHOST_SOURCES_HASH is a hexadecimal number"),
    };
    HASH
}

/// Runs the selfhost programs, and keeps what `parser.read_of` gives for
/// each distinct source, so a file met again is read once. With a
/// [`SelfhostCache`], what it gives is also kept on disk, and a file read
/// by an earlier `prom check --selfhost` is not read again.
///
/// [`Session::check`] runs the lexer, the parser and the checker in one run
/// of `checker.check_sources`, so the tokens and trees go from the parser to
/// the checker as typed values, never made `Value`s in between; only what
/// the session keeps is given back to Rust. A session made by
/// [`Session::once`] keeps nothing, so nothing is given back at all.
#[cfg(not(target_arch = "wasm32"))]
pub struct Session {
    read: HashMap<String, Value>,
    disk: Option<SelfhostCache>,
    /// Whether what is read is kept in memory (`read`).
    keep: bool,
    /// Whether the process ends right after the check
    /// ([`Session::exiting`]).
    exiting: bool,
    /// What was read for the next check already ([`Session::with_read`]).
    read_ahead: Option<ReadAhead>,
    /// Whether a check also gives the types lowering needs
    /// ([`Session::typing`], spec/typed.md §6.56).
    typing: bool,
    /// What the last check gave of them, `checked.typing`: taken by
    /// [`Session::take_typing`].
    typed: Option<Value>,
    /// Whether, with `PROM_LOWER` set to `prom` or `compare`, the check
    /// itself works out the types and the TIR lowering takes
    /// (`lower.check_sources`); not when they are worked out beside what
    /// follows the check ([`crate::prom_types::lower_aside`]).
    lower_in_check: bool,
    /// Whether the lists a run is given are kept among the crossings of
    /// the selfhost programs' runs ([`Session::keeping_given`]).
    keep_given: bool,
}

/// What the thread that loads a project reads for its check while the
/// selfhost programs are made ready on another ([`front_end`], spec/typed.md
/// §6.51): what the cache keeps typed of its files, for a check that loads
/// them, and every file under its folder ([`all_files`]).
#[cfg(not(target_arch = "wasm32"))]
struct ReadAhead {
    typed: Option<Arc<EntriesAhead>>,
    files: Vec<Value>,
}

/// What the cache keeps typed of each module of a project, read and loaded
/// while the selfhost programs run (spec/typed.md §6.53, §6.54). The
/// project's own entry is found by the target it is checked as, so the
/// thread that checks the project reads it, and starts loading its
/// modules' parts, while the project is being read ([`EntriesAhead::guess`]);
/// the thread that loads the project tells the root and target once it has
/// found them, then each text as it reads it ([`project::Tell`]), then,
/// once it has handed the project over,
/// keeps what was loaded ahead when the entry was written for those texts,
/// else leaves the entry of each module to read ([`EntriesAhead::all_told`]);
/// it and the thread that checks the project then each read or load the
/// next entry left ([`EntriesAhead::work`]), so that they are loaded on two
/// threads.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct EntriesAhead {
    state: std::sync::Mutex<AheadState>,
    changed: std::sync::Condvar,
    cache: OnceLock<SelfhostCache>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct AheadState {
    /// The modules' texts, as told.
    texts: Vec<String>,
    /// The project's root and the canonical target it is checked as, once
    /// told ([`project::Tell::root`]).
    found: Option<(std::path::PathBuf, String)>,
    to_do: std::collections::VecDeque<Task>,
    /// How many modules the project has, once every task is to do.
    all: Option<usize>,
    /// What was loaded of each module done, by place.
    loaded: Vec<Option<Loaded>>,
    /// The payload of each module's own entry, when it was read and loaded
    /// (to write the entry of the whole project with).
    read: Vec<Option<cache::Payload>>,
    done: usize,
    /// The tasks of this generation only are the project's: those of the
    /// ones before were of an entry read ahead and found not to be its.
    generation: u32,
    /// The project's entry, read before its texts were told.
    guess: Guess,
    /// The canonical target the project's entry is found by, when that
    /// entry is to be written: there was none, or not for these texts.
    project_missing: Option<String>,
}

/// The project's entry read ahead ([`EntriesAhead::guess`]).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
enum Guess {
    /// Not looked for yet.
    #[default]
    NotYet,
    /// Being read.
    Reading,
    /// Read: the entry, when there was one.
    Read(Option<cache::ProjectPayloads>),
    /// Every text was told first, or what was read is taken.
    Over,
}

/// An entry to read and load ([`EntriesAhead`]), of a generation.
#[cfg(not(target_arch = "wasm32"))]
enum Task {
    /// The entry of the module at this place, of this text.
    Read(u32, usize, String),
    /// The module's entry, named by the project's head.
    Load(u32, usize, Arc<cache::Payload>, std::ops::Range<usize>),
}

#[cfg(not(target_arch = "wasm32"))]
impl project::Tell for EntriesAhead {
    fn root(&self, target: &Path, root: &Path) {
        self.state().found = Some((root.to_path_buf(), target.to_string_lossy().into_owned()));
        self.changed.notify_all();
    }

    /// The text of the next module of the project at `root`, just read.
    fn text(&self, root: &Path, text: &str) {
        self.cache
            .get_or_init(|| SelfhostCache::new(root, sources_hash()));
        self.state().texts.push(text.to_string());
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl EntriesAhead {
    fn state(&self) -> std::sync::MutexGuard<'_, AheadState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Before the project's files are read: its entry, found by the target
    /// once the root and target are told, is read and its modules' parts
    /// left to load ([`EntriesAhead::work`]). Its texts are those told when
    /// [`EntriesAhead::all_told`] finds them so; otherwise what is loaded is
    /// not used. Nothing when every text was told already.
    fn guess(&self) {
        let mut s = self.state();
        while s.found.is_none() && s.all.is_none() {
            s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        if !matches!(s.guess, Guess::NotYet) || s.all.is_some() {
            return;
        }
        let Some((root, target)) = s.found.clone() else {
            return;
        };
        s.guess = Guess::Reading;
        drop(s);
        let read = SelfhostCache::new(&root, sources_hash()).read_typed_project(&target);
        let mut s = self.state();
        if let Some(w) = &read {
            let g = s.generation;
            for (at, (payload, _)) in w.modules.iter().enumerate() {
                s.to_do
                    .push_back(Task::Load(g, at, payload.clone(), 0..payload.len()));
            }
            let n = w.modules.len();
            s.loaded.resize_with(n, || None);
            s.read.resize_with(n, || None);
        }
        s.guess = Guess::Read(read);
        drop(s);
        self.changed.notify_all();
    }

    /// Every module of the project was told: what was loaded ahead of the
    /// project's entry is kept when it was written for these texts, in
    /// this order. Otherwise it is let go of, and the entry is read now if
    /// it was not read ahead, and kept if it is for these texts; without
    /// it, the entry of each module is left to read.
    fn all_told(&self) {
        let mut s = self.state();
        let texts = std::mem::take(&mut s.texts);
        let n = texts.len();
        while matches!(s.guess, Guess::Reading) {
            s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        let guess = std::mem::replace(&mut s.guess, Guess::Over);
        let target = s.found.as_ref().map(|(_, t)| t.clone());
        drop(s);
        let sources: Vec<&str> = texts.iter().map(String::as_str).collect();
        let fits = |w: &cache::ProjectPayloads| w.is_for(&sources);
        // Whether what was loaded ahead is the project's; else the entry
        // read now, when it is.
        let (ahead, now) = match guess {
            Guess::Read(read) => (read.as_ref().is_some_and(fits), None),
            _ => match (self.cache.get(), &target, n) {
                (Some(c), Some(t), 1..) => (false, c.read_typed_project(t).filter(fits)),
                _ => (false, None),
            },
        };
        let mut s = self.state();
        if !ahead {
            s.generation += 1;
            s.to_do.clear();
            s.loaded.clear();
            s.read.clear();
            s.done = 0;
            let g = s.generation;
            match now {
                Some(w) => {
                    for (at, (payload, _)) in w.modules.into_iter().enumerate() {
                        let all = 0..payload.len();
                        s.to_do.push_back(Task::Load(g, at, payload, all));
                    }
                }
                None => {
                    s.project_missing = target.filter(|_| n > 0 && self.cache.get().is_some());
                    s.to_do.extend(
                        texts
                            .into_iter()
                            .enumerate()
                            .map(|(at, t)| Task::Read(g, at, t)),
                    );
                }
            }
            s.loaded.resize_with(n, || None);
            s.read.resize_with(n, || None);
        }
        s.all = Some(n);
        drop(s);
        self.changed.notify_all();
    }

    /// Reads and loads the entries left, one after another, until none is
    /// left to do.
    fn work(&self) {
        loop {
            let Some(task) = self.state().to_do.pop_front() else {
                return;
            };
            let load = |bytes: &[u8]| {
                let k = typed_reads()?;
                image::load(&k.layouts, k.t, k.fp, bytes)
            };
            let (g, at, got, read) = match task {
                Task::Read(g, at, text) => {
                    let payload = self.cache.get().and_then(|c| c.read_typed(&text));
                    let got = payload.as_deref().and_then(load);
                    (g, at, got, payload)
                }
                Task::Load(g, at, payload, part) => (g, at, payload.get(part).and_then(load), None),
            };
            let mut s = self.state();
            if g != s.generation {
                // Of an entry found not to be the project's.
                continue;
            }
            if let Some(slot) = s.read.get_mut(at)
                && got.is_some()
            {
                *slot = read;
            }
            if let Some(slot) = s.loaded.get_mut(at) {
                *slot = got;
            }
            s.done += 1;
            drop(s);
            self.changed.notify_all();
        }
    }

    /// Works ([`EntriesAhead::work`]) until every module is told and
    /// done: what was loaded of each, in order.
    fn wait(&self) -> Vec<Option<Loaded>> {
        loop {
            self.work();
            let mut s = self.state();
            loop {
                if !s.to_do.is_empty() {
                    break;
                }
                if let Some(n) = s.all
                    && s.done == n
                {
                    return std::mem::take(&mut s.loaded);
                }
                s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    /// When the project's entry is to be written: the canonical target it
    /// is found by, and the payload of each module's own entry that was
    /// read and loaded, by place.
    fn for_project(&self) -> Option<(String, Vec<Option<cache::Payload>>)> {
        let mut s = self.state();
        let target = s.project_missing.take()?;
        Some((target, std::mem::take(&mut s.read)))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for Session {
    fn default() -> Self {
        Session {
            read: HashMap::new(),
            disk: None,
            keep: true,
            exiting: false,
            read_ahead: None,
            typing: false,
            typed: None,
            lower_in_check: true,
            keep_given: false,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Session {
    /// A session that keeps what the prom parser gives in memory.
    pub fn new() -> Self {
        Session::default()
    }

    /// A session for one check, which keeps nothing: `prom check
    /// --selfhost --no-cache`.
    pub fn once() -> Self {
        Session {
            keep: false,
            ..Session::default()
        }
    }

    /// A session that keeps what the prom parser gives in `disk`.
    pub fn with_cache(disk: SelfhostCache) -> Self {
        Session {
            disk: Some(disk),
            keep: false,
            ..Session::default()
        }
    }

    /// The same session, for a process that ends right after its check
    /// (`prom check --selfhost`): the files' tokens and trees, which the
    /// check's run would let go of at its end, block by block, are left to
    /// the end of the process instead (on the typed engines).
    pub fn exiting(self) -> Self {
        Session {
            exiting: true,
            ..self
        }
    }

    /// The same session, its checks giving the types lowering needs too
    /// (spec/typed.md §6.56), taken by [`Session::take_typing`].
    pub fn typing(self, typing: bool) -> Self {
        Session { typing, ..self }
    }

    /// The same session, its checks leaving lowering's types and TIR to be
    /// worked out after them, on a thread of their own
    /// ([`crate::prom_types::lower_aside`], spec/typed.md §6.91).
    #[cfg(not(target_arch = "wasm32"))]
    fn lowering_aside(self) -> Self {
        Session {
            lower_in_check: false,
            ..self
        }
    }

    /// The same session, its runs keeping the lists they are given among
    /// the crossings of the selfhost programs' runs, so that a run given
    /// them again finds them made ([`Runtime::keep_given`]): what
    /// `prom lsp` gives each request (spec/typed.md §6.68).
    pub fn keeping_given(self) -> Self {
        Session {
            keep_given: true,
            ..self
        }
    }

    /// What the last check gave of the types lowering needs
    /// (`checked.typing`), when the session asks for them
    /// ([`Session::typing`]): read with [`crate::prom_types::types`].
    pub fn take_typing(&mut self) -> Option<Value> {
        self.typed.take()
    }

    /// The same session, what its next check reads read already.
    fn with_read(self, read: ReadAhead) -> Self {
        Session {
            read_ahead: Some(read),
            ..self
        }
    }

    /// Forget what was read of the sources `keep` does not keep, so an
    /// editor's old versions of a file do not pile up (`prom lsp`).
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.read.retain(|source, _| keep(source));
    }

    /// How many texts the session keeps what the prom parser read of
    /// (`prom lsp`, tests).
    pub fn kept(&self) -> usize {
        self.read.len()
    }

    /// The on-disk cache of this session, if it has one.
    pub fn cache(&self) -> Option<&SelfhostCache> {
        self.disk.as_ref()
    }

    /// Run the flow `flow` of the selfhost module `m` (see [`Selfhost`]).
    /// The values given are this module's own (texts, records it builds,
    /// and what the selfhost programs gave before, kept in memory or on
    /// disk), so the typed engines take them without checking them first
    /// ([`Runtime::trusted`]).
    pub fn run(&self, m: usize, flow: &str, inputs: Vec<(&str, Value)>) -> Result<Value, String> {
        self.run_typed(m, flow, inputs, None, None).map(|(v, _)| v)
    }

    /// [`Session::run`], with values given typed ([`GivenTyped`]), and
    /// what it gives in field `take` taken typed when it runs typed
    /// ([`TakenTyped`]).
    fn run_typed(
        &self,
        m: usize,
        flow: &str,
        inputs: Vec<(&str, Value)>,
        given: Option<GivenTyped>,
        take: Option<&'static str>,
    ) -> Result<(Value, Option<TakenTyped>), String> {
        let sh = selfhost();
        let mut rt = runtime(sh.project);
        rt.trusted = true;
        rt.keep_given = self.keep_given;
        if let Some(g) = given {
            rt.give_typed(g);
        }
        if let Some(field) = take {
            rt.take_typed(field);
        }
        let decl = sh
            .decl_of(m, DeclKind::Flow, flow)
            .ok_or_else(|| format!("the selfhost project has no flow {flow}"))?;
        let inputs = inputs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<HashMap<_, _>>();
        let out = match LARGE_STACK.get() {
            true => rt.run_here_at(m, decl, inputs),
            false => match rt.flow(m, flow) {
                Some(f) => rt.run(m, f, inputs),
                None => return Err(format!("the selfhost project has no flow {flow}")),
            },
        };
        let out = out.map_err(|h| match h {
            Halt::Stop(m) | Halt::Error(m) | Halt::NeedsAi(m) => m,
        });
        let taken = rt.taken_typed();
        out.map(|v| (v, taken))
    }

    /// What `parser.read_of` gives for `source`: its `tokens`, its `tree`
    /// and its syntax errors (`problems`).
    pub fn read(&mut self, source: &str) -> Result<Value, String> {
        if let Some(v) = self.read.get(source) {
            return Ok(v.clone());
        }
        if let Some(v) = self.disk.as_ref().and_then(|d| d.get(source)) {
            self.read.insert(source.to_string(), v.clone());
            return Ok(v);
        }
        let out = self.run(
            selfhost().parser,
            "read_of",
            vec![("source", Value::text(source))],
        )?;
        if let Some(d) = &self.disk {
            d.put(source, &out);
        }
        self.read.insert(source.to_string(), out.clone());
        Ok(out)
    }

    /// What is known of each file of `sources` without reading it: kept in
    /// memory, or on disk (the entries decoded on several threads,
    /// [`SelfhostCache::get_all`]); nothing for the files `skip` says.
    fn known(&mut self, sources: &[&str], skip: &[bool]) -> Vec<Option<Value>> {
        let mut out: Vec<Option<Value>> =
            sources.iter().map(|s| self.read.get(*s).cloned()).collect();
        let Some(d) = &self.disk else { return out };
        let (at, wanted): (Vec<usize>, Vec<&str>) = sources
            .iter()
            .enumerate()
            .filter(|(i, _)| out[*i].is_none() && !skip.get(*i).is_some_and(|s| *s))
            .map(|(i, s)| (i, *s))
            .unzip();
        for (i, v) in at.into_iter().zip(d.get_all(&wanted)) {
            if let Some(v) = &v
                && self.keep
            {
                self.read.insert(sources[i].to_string(), v.clone());
            }
            out[i] = v;
        }
        out
    }

    /// The project as the prom checker takes it (`project` in
    /// `selfhost/checker.prom`). `earlier` are the problems found while
    /// loading it; `shown_root` is how the report shows its folder.
    pub fn project_value(
        &mut self,
        p: &Project,
        earlier: &[Diagnostic],
        shown_root: &str,
    ) -> Result<Value, String> {
        self.project_value_listing(p, earlier, shown_root, None)
    }

    /// [`Session::project_value`], with `files` as the files under its
    /// folder (`project.files`) when they are given: the checker reads
    /// them only to say whether the file of a `knowledge` line is there,
    /// which a run of `calls_of` never reports (`--estimate`).
    pub fn project_value_listing(
        &mut self,
        p: &Project,
        earlier: &[Diagnostic],
        shown_root: &str,
        files: Option<Vec<Value>>,
    ) -> Result<Value, String> {
        let texts: Vec<&str> = p
            .modules
            .iter()
            .map(|m| p.sources.get(m.file).text())
            .collect();
        let known = self.known(&texts, &[]);
        let mut modules = vec![];
        for (m, read) in p.modules.iter().zip(known) {
            let src = p.sources.get(m.file).text();
            let read = match read {
                Some(r) => r,
                None => self.read(src)?,
            };
            let field = |name: &str| match &read {
                Value::Record(r) => r.get(name).cloned().unwrap_or(Value::Missing),
                _ => Value::Missing,
            };
            modules.push(record(vec![
                ("name", Value::text(m.rel.as_str())),
                ("short", Value::text(m.short.as_str())),
                ("file", Value::text(relative(&p.root, &m.path))),
                ("source", Value::text(src)),
                ("tree", field("tree")),
                ("tokens", field("tokens")),
                ("problems", field("problems")),
            ]));
        }
        Ok(project_record(
            p, earlier, shown_root, modules, files, false,
        ))
    }

    /// The document of `prom check --json` for a loaded project, from the
    /// prom lexer, parser and checker.
    pub fn check(
        &mut self,
        p: &Project,
        earlier: &[Diagnostic],
        shown_root: &str,
    ) -> Result<Json, String> {
        self.check_reading(p, earlier, shown_root, false)
            .map(|(report, _)| report.to_json())
    }

    /// Whether what the cache keeps of files is kept typed
    /// (`.prom-cache/selfhost-typed/`, spec/typed.md §6.11): for a check
    /// on the typed engines that keeps nothing in memory and gives nothing
    /// back but the report, with a cache on disk, unless blocks are
    /// counted. Otherwise the cache keeps `Value`s (`.prom-cache/selfhost/`).
    fn keeps_typed(&self, reads: bool) -> bool {
        !reads && !self.keep && self.disk.is_some() && engine().takes_typed()
    }

    /// [`Session::check`], the report as the checker gives it (a `Value`
    /// of `checker.report`), and with `reads`, what `parser.read_of` gives
    /// for each module of `p`, in order.
    ///
    /// One run of `checker.check_sources` reads the files and checks the
    /// project: each file is given as its text, with what is known of it
    /// already (in memory or on disk), and what the run reads is given back
    /// only when it is to be kept or `reads` asks for it. On the typed
    /// engines, what the cache keeps typed is loaded straight into typed
    /// memory and given to the run as it is ([`GivenTyped`]); a file it
    /// does not keep typed is looked for among the `Value`s it keeps, and
    /// kept typed after the run.
    pub fn check_reading(
        &mut self,
        p: &Project,
        earlier: &[Diagnostic],
        shown_root: &str,
        reads: bool,
    ) -> Result<(Value, Vec<Value>), String> {
        self.check_showing(p, earlier, shown_root, reads, None)
            .map(|(report, reads, _)| (report, reads))
    }

    /// [`Session::check_reading`]; with `show`, what `prom check` prints
    /// of the report (`output.printed`), made in the same run
    /// (`output.check_shown`), and no report (`Value::Missing`).
    pub(crate) fn check_showing(
        &mut self,
        p: &Project,
        earlier: &[Diagnostic],
        shown_root: &str,
        reads: bool,
        show: Option<Show>,
    ) -> Result<(Value, Vec<Value>, Option<Value>), String> {
        let texts: Vec<&str> = p
            .modules
            .iter()
            .map(|m| p.sources.get(m.file).text())
            .collect();
        let load = |b: &[u8]| {
            let k = typed_reads()?;
            image::load(&k.layouts, k.t, k.fp, b)
        };
        let (typed_read, files) = match self.read_ahead.take() {
            Some(r) => (r.typed, Some(r.files)),
            None => (None, None),
        };
        // Read and loaded while the project was read ([`EntriesAhead`]),
        // for the modules it has.
        let typed_read = typed_read.filter(|_| self.keeps_typed(reads));
        let ahead = typed_read
            .as_ref()
            .map(|a| a.wait())
            .filter(|l| l.len() == texts.len());
        let loaded: Vec<Option<Loaded>> = match (&self.disk, ahead) {
            (Some(d), Some(loaded)) => {
                d.found(loaded.iter().filter(|l| l.is_some()).count());
                loaded
            }
            (Some(d), None) if self.keeps_typed(reads) => d.get_typed_all(&texts, load),
            _ => texts.iter().map(|_| None).collect(),
        };
        let typed = match self.keeps_typed(reads) {
            true => typed_reads(),
            false => None,
        };
        let typed_hit: Vec<bool> = loaded.iter().map(Option::is_some).collect();
        let known = self.known(&texts, &typed_hit);
        // The typed engines make what is known typed while the selfhost
        // program is made (`Runtime::prepare`), the largest files first.
        let mut ahead: Vec<(usize, &Value)> = texts
            .iter()
            .zip(&known)
            .filter_map(|(t, k)| Some((t.len(), k.as_ref()?)))
            .collect();
        ahead.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
        let ahead: Vec<Value> = ahead.into_iter().map(|(_, v)| v.clone()).collect();
        let sh = selfhost();
        runtime(sh.project).adopt_ahead(sh.parser, "file_read", &ahead);
        drop(ahead);
        let mut sources = vec![];
        for (m, read) in p.modules.iter().zip(&known) {
            // A file loaded typed is given typed (below), its `read` left
            // out of the `Value`.
            let src = p.sources.get(m.file).text();
            let mut fields = vec![
                ("name", Value::text(m.rel.as_str())),
                ("short", Value::text(m.short.as_str())),
                ("file", Value::text(relative(&p.root, &m.path))),
                ("source", Value::text(src)),
            ];
            if let Some(r) = read {
                fields.push(("read", r.clone()));
            }
            sources.push(record(fields));
        }
        let unread = known
            .iter()
            .zip(&typed_hit)
            .filter(|(r, t)| r.is_none() && !**t)
            .count();
        let give = unread > 0 && (reads || self.keep || self.disk.is_some());
        let input = project_record(p, earlier, shown_root, vec![], files, self.typing);
        let items: Vec<(usize, Loaded)> = loaded
            .into_iter()
            .enumerate()
            .filter_map(|(i, l)| Some((i, l?)))
            .collect();
        let given = match typed {
            Some(k) if !items.is_empty() => Some(GivenTyped {
                input: "sources",
                field: "read",
                layouts: k.layouts.clone(),
                items,
            }),
            _ => None,
        };
        // What is read is kept typed: taken typed from the run. Else, in a
        // process about to end, the files as the checker had them are taken
        // typed and never let go of.
        let hold = self.exiting && !give && engine().takes_typed();
        let take = match (give && typed.is_some(), hold) {
            (true, _) => Some("reads"),
            (false, true) => Some("held"),
            _ => None,
        };
        let mut inputs = vec![
            ("project", input),
            ("sources", Value::list(sources)),
            ("give_reads", Value::Bool(give)),
            ("hold", Value::Bool(hold)),
        ];
        let (m, flow) = match show {
            Some(show) => {
                inputs.push(("files", show.files));
                inputs.push(("colour", Value::Bool(show.colour)));
                inputs.push(("json", Value::Bool(show.json)));
                let m = selfhost()
                    .output
                    .ok_or("the selfhost programs have no output.prom")?;
                (m, "check_shown")
            }
            // With `PROM_LOWER` set, the check also works out the types
            // lowering takes in prom, from the trees it has just read
            // (`lower.check_sources`, spec/typed.md §6.84).
            None => match (self.typing, selfhost().lower) {
                (true, Some(lower))
                    if self.lower_in_check
                        && crate::prom_types::lower_mode()
                            != crate::prom_types::LowerMode::Rust =>
                {
                    (lower, "check_sources")
                }
                _ => (selfhost().checker, "check_sources"),
            },
        };
        let lowering = Some(m) == selfhost().lower;
        if lowering {
            inputs.extend(crate::prom_types::lowering_inputs(p));
        }
        // How long the check took, with `PROM_TYPED_STATS` (not in the
        // browser, which has no clock to read here).
        #[cfg(not(target_arch = "wasm32"))]
        let started = std::time::Instant::now();
        let (out, taken) = match self.run_typed(m, flow, inputs, given, take) {
            Err(e) if lowering => {
                crate::prom_types::lower_failed(&format!("the check with lower.prom failed: {e}"))
            }
            out => out?,
        };
        #[cfg(not(target_arch = "wasm32"))]
        if self.typing && std::env::var_os("PROM_TYPED_STATS").is_some() {
            eprintln!(
                "typed: the check{} ran in {} us",
                if lowering { " with lower.prom" } else { "" },
                started.elapsed().as_micros()
            );
        }
        let taken = match hold {
            true => {
                // Left to the end of the process: what freeing them would
                // take is time the command need not spend.
                std::mem::forget(taken);
                None
            }
            false => taken,
        };
        let Value::Record(out) = out else {
            return Err("check_sources gives a record".into());
        };
        self.typed = match out.get("typing") {
            Some(Value::Missing) | None => None,
            Some(t) => Some(t.clone()),
        };
        let report = out.get("report").cloned().unwrap_or(Value::Missing);
        let printed = out.get("printed").cloned();
        let mut given = match out.get("reads") {
            Some(Value::List(l)) => l.iter().cloned().collect(),
            _ => vec![],
        }
        .into_iter();
        let mut all = vec![];
        // What is neither kept nor given back: let go on another thread.
        let mut spare = vec![];
        let mut to_write = vec![];
        // The files read by the run whose reads were taken typed, each with
        // its place among them.
        let mut to_write_taken = vec![];
        if give {
            for ((m, read), hit) in p.modules.iter().zip(known).zip(&typed_hit) {
                if *hit {
                    continue;
                }
                let read = match read {
                    Some(r) => {
                        // Kept as a `Value`, not typed yet: kept typed too.
                        if typed.is_some() {
                            to_write.push((p.sources.get(m.file).text(), r.clone()));
                        }
                        r
                    }
                    None => {
                        let src = p.sources.get(m.file).text();
                        if let Some(t) = &taken {
                            let k = to_write_taken.len();
                            t.get(k)
                                .ok_or("check_sources gave fewer reads than files read")?;
                            to_write_taken.push((src, k));
                            continue;
                        }
                        let r = given
                            .next()
                            .ok_or("check_sources gave fewer reads than files read")?;
                        if self.disk.is_some() {
                            to_write.push((src, r.clone()));
                        }
                        if self.keep {
                            self.read.insert(src.to_string(), r.clone());
                        }
                        r
                    }
                };
                if reads {
                    all.push(read);
                } else {
                    spare.push(read);
                }
            }
            // The run's reads are paired with the files it was to read by
            // their order: a read more than those files (a file the run
            // read again) would put a file's tokens and tree under another
            // file's text, in the cache and in the trees given back
            // (PROM-166, spec/typed.md §6.80). Never, but for a bug: then
            // nothing is kept.
            let more = match &taken {
                Some(t) => t.count() != to_write_taken.len(),
                None => given.len() != 0,
            };
            if more {
                return Err(
                    "check_sources gave more reads than files read: nothing of it is kept".into(),
                );
            }
        } else if reads {
            all = known.into_iter().flatten().collect();
        } else {
            if typed.is_some() {
                for (m, read) in p.modules.iter().zip(&known) {
                    if let Some(r) = read {
                        to_write.push((p.sources.get(m.file).text(), r.clone()));
                    }
                }
            }
            spare = known.into_iter().flatten().collect();
        }
        match (&self.disk, typed) {
            (Some(d), Some(k)) => {
                let entries: Vec<(&str, Write)> = to_write
                    .iter()
                    .map(|(s, v)| (*s, Write::Value(v)))
                    .chain(to_write_taken.iter().map(|(s, i)| (*s, Write::Taken(*i))))
                    .collect();
                d.put_typed_all(&entries, |w| match w {
                    Write::Value(v) => image::encode_value(&k.layouts, k.t, k.fp, v),
                    Write::Taken(i) => {
                        let t = taken.as_ref()?;
                        let fp = match Arc::ptr_eq(&t.layouts, &k.layouts) && t.ty == k.t {
                            true => k.fp,
                            false => image::fingerprint(&t.layouts, t.ty),
                        };
                        // SAFETY: a value of `t.ty` made with `t.layouts`,
                        // only read meanwhile.
                        unsafe { image::encode(&t.layouts, t.ty, fp, t.get(*i)?) }
                    }
                });
                // The project's entry, found by its target, when there was
                // none for these texts and every module's own entry was read
                // (spec/typed.md §6.53, §6.54): not in a check that writes
                // entries of its own, which would take longer, but in the
                // next one.
                if entries.is_empty()
                    && let Some((target, read)) = typed_read.as_ref().and_then(|a| a.for_project())
                    && read.len() == texts.len()
                    && read.iter().all(Option::is_some)
                {
                    d.put_typed_project(&target, &texts);
                }
            }
            (Some(d), None) => d.put_all(&to_write),
            _ => {}
        }
        // Let go here, not on another thread: what was taken may share
        // blocks of one thread (counted without atomics) with what the
        // program's crossings keep for the next run.
        drop(taken);
        let rest = (
            spare,
            to_write.into_iter().map(|(_, r)| r).collect::<Vec<_>>(),
            given,
            out,
        );
        match self.exiting && !reads {
            // Left to the end of the process, which is now (spec/typed.md
            // §6.51): no thread started to let go of them.
            true => std::mem::forget(rest),
            false => drop_later(rest),
        }
        Ok((report, all, printed))
    }
}

/// What is written to `.prom-cache/selfhost-typed/` for a file: a read
/// given back as a `Value`, or the one taken typed at this place.
#[cfg(not(target_arch = "wasm32"))]
enum Write<'a> {
    Value(&'a Value),
    Taken(usize),
}

/// What the typed engines load what `.prom-cache/selfhost-typed/` keeps
/// with, and write it with: the type of `parser.file_read`, the layouts of
/// the selfhost program and their fingerprint ([`image::fingerprint`]).
#[cfg(not(target_arch = "wasm32"))]
struct TypedReads {
    t: TypeId,
    fp: u64,
    layouts: Arc<Layouts>,
}

/// The [`TypedReads`] of the process, made once the selfhost programs are
/// ready (waiting for them when they are being made).
#[cfg(not(target_arch = "wasm32"))]
fn typed_reads() -> Option<&'static TypedReads> {
    static MADE: OnceLock<Option<TypedReads>> = OnceLock::new();
    MADE.get_or_init(TypedReads::new).as_ref()
}

#[cfg(not(target_arch = "wasm32"))]
impl TypedReads {
    /// Waits for the layouts of the selfhost program.
    fn new() -> Option<TypedReads> {
        let sh = selfhost();
        let rt = runtime(sh.project);
        let decl = sh.decl_of(sh.parser, DeclKind::Record, "file_read")?;
        let (t, layouts) = rt.typed_record_at(sh.parser, decl)?;
        Some(TypedReads {
            t,
            fp: rt.record_fingerprint(t),
            layouts: layouts.clone(),
        })
    }
}

/// Drop `v` on a thread of its own: the trees read from
/// `.prom-cache/selfhost/` are a million values, a few milliseconds to let
/// go that the command need not wait for (the process may end first).
#[cfg(not(target_arch = "wasm32"))]
fn drop_later<T: Send + 'static>(v: T) {
    // When no thread can be started, the closure, and `v`, are dropped here.
    let _ = std::thread::Builder::new()
        .name("prom-drop".into())
        .spawn(move || drop(v));
}

/// The project as the prom checker takes it, with `modules`, and `files`
/// when they were listed already ([`all_files`]).
fn project_record(
    p: &Project,
    earlier: &[Diagnostic],
    shown_root: &str,
    modules: Vec<Value>,
    files: Option<Vec<Value>>,
    typing: bool,
) -> Value {
    let documents = p
        .knowledge
        .iter()
        .map(|k| {
            record(vec![
                ("key", Value::text(k.key.as_str())),
                ("file", Value::text(k.rel.as_str())),
            ])
        })
        .collect();
    let entry = match p.entry {
        Some(i) => Value::text(p.modules[i].rel.as_str()),
        None => Value::Missing,
    };
    let models = p
        .config
        .models
        .keys()
        .map(|k| Value::text(k.as_str()))
        .collect();
    let earlier = earlier
        .iter()
        .map(|d| Value::from_json(&check_json::diagnostic_json(p, d)))
        .collect();
    record(vec![
        ("shown_root", Value::text(shown_root)),
        ("earlier", Value::list(earlier)),
        ("root", Value::text(p.root.display().to_string())),
        ("has_config", Value::Bool(p.has_config)),
        ("entry", entry),
        ("modules", Value::list(modules)),
        ("documents", Value::list(documents)),
        ("files", Value::list(files.unwrap_or_else(|| all_files(p)))),
        ("models", Value::list(models)),
        ("typing", Value::Bool(typing)),
        ("permissions", permissions_record(p)),
        ("browser", Value::Bool(p.browser)),
    ])
}

/// What the project may do outside itself, for the checker
/// (`checker.permissions`, spec/system.md §7.2): `missing` when it is
/// granted nothing beyond the defaults.
fn permissions_record(p: &Project) -> Value {
    let grants = &p.config.permissions;
    if grants.is_empty() {
        return Value::Missing;
    }
    let reads = grants.reads(&p.root).into_iter().map(Value::text).collect();
    let writes = grants
        .writes(&p.root)
        .into_iter()
        .map(Value::text)
        .collect();
    let home = crate::permissions::home()
        .map(|h| crate::permissions::slashed(&h))
        .unwrap_or_default();
    record(vec![
        ("reads", Value::list(reads)),
        ("writes", Value::list(writes)),
        (
            "environment",
            Value::list(
                grants
                    .environment
                    .iter()
                    .map(|n| Value::text(n.as_str()))
                    .collect(),
            ),
        ),
        (
            "programs",
            Value::list(grants.run.iter().map(|n| Value::text(n.as_str())).collect()),
        ),
        ("root", Value::text(crate::permissions::slashed(&p.root))),
        ("home", Value::text(home)),
        ("drive", Value::text(crate::permissions::drive(&p.root))),
        ("fold", Value::Bool(cfg!(windows))),
        ("tasks", Value::Bool(grants.tasks)),
        (
            "network",
            Value::list(
                grants
                    .network
                    .iter()
                    .map(|n| Value::text(n.trim()))
                    .collect(),
            ),
        ),
    ])
}

/// Load the project of `target` as `prom check` does, and check it with the
/// prom lexer, parser and checker, on a thread with a large stack. Gives the
/// project (its sources, to show the problems) and the document of
/// `prom check --json`. `shown_root` says how to show the project's folder.
#[cfg(not(target_arch = "wasm32"))]
pub fn check(
    target: &Path,
    shown_root: impl Fn(&Project) -> String,
) -> (Project, Result<Json, String>) {
    check_cached(target, shown_root, false)
}

/// [`check`]; with `use_cache`, what the prom parser gives for each file is
/// kept in `.prom-cache/` under the project root and taken from there when
/// the file has not changed (`crate::cache`). The native engines keep the
/// machine code of the selfhost programs in the user's cache either way
/// ([`cache::user_dir`]). The document is the same either way.
#[cfg(not(target_arch = "wasm32"))]
pub fn check_cached(
    target: &Path,
    shown_root: impl Fn(&Project) -> String,
    use_cache: bool,
) -> (Project, Result<Json, String>) {
    let then = |_: &Project, report: Value, _| Ok(((), report.to_json()));
    let (project, out) = front_end(target, shown_root, use_cache, false, |_| false, None, then);
    (project, out.map(|((_, doc), _, _)| doc))
}

/// [`check_cached`], and what `prom check` prints of the report
/// (`output.printed`, spec/typed.md §6.71), made in the run that checks the
/// project: its files' paths shown from `cwd`, in terminal colors with
/// `colour`; with `json`, the document of `prom check --json`.
#[cfg(not(target_arch = "wasm32"))]
pub fn check_printed(
    target: &Path,
    shown_root: impl Fn(&Project) -> String,
    use_cache: bool,
    cwd: &Path,
    colour: bool,
    json: bool,
) -> (Project, Result<crate::output::Printed, String>) {
    let show = Some((cwd.to_path_buf(), colour, json));
    let then = |_: &Project, _, printed: Option<Value>| {
        let printed = printed.ok_or("output.check_shown gave nothing to print")?;
        Ok((crate::output::printed_of(&printed), Json::Null))
    };
    let (project, out) = front_end(target, shown_root, use_cache, false, |_| false, show, then);
    (project, out.map(|((printed, _), _, _)| printed))
}

/// Load the project of `target` with the front end written in prom, for
/// `prom run`, `prom test`, `prom serve`, `prom replay` and `prom build`
/// (spec/typed.md §6.55): the prom lexer and parser
/// read every file, the prom checker checks the project, and the tree of
/// every module is the prom parser's, read back into the Rust tree
/// ([`crate::ast_read`]), which the runtime runs. Gives the project and
/// the document of `prom check --json`; the trees are there when the
/// document has no errors.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_cached(
    target: &Path,
    shown_root: impl Fn(&Project) -> String,
    use_cache: bool,
) -> (Project, Result<Json, String>) {
    load_cached_then(target, shown_root, use_cache, |_| {})
}

/// [`load_cached`], calling `loaded` with the project as soon as it is
/// loaded, before it is checked (on this thread): `prom run` starts
/// reading the project's typed program from its cache then (spec/typed.md
/// §6.36).
#[cfg(not(target_arch = "wasm32"))]
pub fn load_cached_then(
    target: &Path,
    shown_root: impl Fn(&Project) -> String,
    use_cache: bool,
    loaded: impl FnOnce(&Project),
) -> (Project, Result<Json, String>) {
    load_typed_then(target, shown_root, use_cache, |p| {
        loaded(p);
        true
    })
}

/// [`load_cached_then`], where `loaded` also says whether the check is to
/// give the types lowering takes (spec/typed.md §6.56): not when the run
/// will read its typed program from the project's cache and lower nothing.
/// When it gives none and a flow is lowered all the same, the prom checker
/// works them out then.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_typed_then(
    target: &Path,
    shown_root: impl Fn(&Project) -> String,
    use_cache: bool,
    loaded: impl FnOnce(&Project) -> bool,
) -> (Project, Result<Json, String>) {
    let (project, out) =
        load_typed_showing(target, shown_root, use_cache, loaded, |_, _| None::<()>);
    (project, out.map(|(doc, _)| doc))
}

/// [`load_typed_then`], with what `shown` makes of the project and the
/// checker's report when it has errors, on the thread that checked it:
/// what `prom run` prints then ([`crate::output`]).
#[cfg(not(target_arch = "wasm32"))]
pub fn load_typed_showing<T: Send + 'static>(
    target: &Path,
    shown_root: impl Fn(&Project) -> String,
    use_cache: bool,
    loaded: impl FnOnce(&Project) -> bool,
    shown: impl FnOnce(&Project, Value) -> Option<T> + Send + 'static,
) -> (Project, Result<(Json, Option<T>), String>) {
    let then = |p: &Project, report: Value, _| {
        let doc = report.to_json();
        let made = match doc["errors"].as_u64().unwrap_or(0) {
            0 => None,
            _ => shown(p, report),
        };
        Ok((made, doc))
    };
    let (mut project, out) = front_end(target, shown_root, use_cache, true, loaded, None, then);
    let doc = out.and_then(|((made, doc), trees, typing)| {
        let errors = doc["errors"].as_u64().unwrap_or(0);
        for (m, tree) in project.modules.iter_mut().zip(trees) {
            match tree {
                Ok(tree) => m.ast = std::sync::Arc::new(tree).into(),
                // A file with syntax errors may have a tree that cannot be
                // read back; it is never run.
                Err(_) if errors > 0 => {}
                Err(e) => {
                    return Err(format!("cannot read the tree of {}: {e}", m.path.display()));
                }
            }
        }
        // The types lowering takes are the prom checker's, on the new
        // trees (spec/typed.md §6.56): what the check gave of them, read
        // when a flow is first lowered; when it gave none, worked out by
        // the prom checker then.
        project.shapes.clear_types();
        project.shapes.type_with(prom_types);
        if errors == 0
            && let Some(typing) = typing
        {
            project.shapes.give_typing(typing);
        }
        project.lower_reported(&doc);
        Ok((doc, made))
    });
    (project, doc)
}

/// The types lowering takes for `p`, a project read by the front end
/// written in prom (spec/typed.md §6.56): what its check gave of them
/// ([`Session::typing`]), read on the project's trees; or, when it gave
/// none, the prom checker's again ([`types_again`]).
fn prom_types(p: &Project) -> crate::types::Types {
    let Some(typing) = p.shapes.take_typing() else {
        return types_again(p);
    };
    // No clock in WebAssembly without a host.
    #[cfg(not(target_arch = "wasm32"))]
    let started = std::time::Instant::now();
    #[cfg(not(target_arch = "wasm32"))]
    let types = crate::prom_types::types_lowering(p, &typing);
    #[cfg(target_arch = "wasm32")]
    let types = crate::prom_types::types(p, &typing);
    #[cfg(not(target_arch = "wasm32"))]
    if std::env::var_os("PROM_TYPED_STATS").is_some() {
        eprintln!(
            "typed: the prom checker's types read in {} us",
            started.elapsed().as_micros()
        );
    }
    // Kept for the flows lowered with every value `dyn` (spec/typed.md
    // §6.93): only a count is taken. Not in the playground, which lowers
    // in Rust.
    #[cfg(not(target_arch = "wasm32"))]
    p.shapes.keep_typing(typing);
    match types {
        Ok(types) => types,
        Err(e) => {
            no_types(&e);
            types_again(p)
        }
    }
}

/// The types lowering takes for `p`, a project read by the front end
/// written in prom, when its check gave none: the prom checker run again on
/// it, asked for them (spec/typed.md §6.56). Each file is read by the prom
/// parser again, or taken from the project's cache.
#[cfg(not(target_arch = "wasm32"))]
fn types_again(p: &Project) -> crate::types::Types {
    let out = on_large_stack(|| {
        let mut s = match p.in_memory {
            false => Session::with_cache(SelfhostCache::new(&p.root, sources_hash())),
            true => Session::once(),
        }
        .typing(true);
        s.check(p, &[], "")?;
        let typing = s.take_typing().ok_or("the prom checker gave no types")?;
        let types = crate::prom_types::types_lowering(p, &typing);
        p.shapes.keep_typing(typing);
        types
    });
    match out {
        Ok(types) => types,
        Err(e) => panic!("the types of the checker written in prom: {e}"),
    }
}

/// The document `prom check --json` prints for `p`, a project loaded some
/// other way than by a command (a library's caller, a test), from the
/// checker written in prom, keeping nothing; its folder shown as `.`.
#[cfg(not(target_arch = "wasm32"))]
pub fn check_project(p: &Project) -> Result<Json, String> {
    on_large_stack(|| Session::once().check(p, &[], "."))
}

/// The problems the checker written in prom finds in `p` (its syntax errors
/// included), in the order `prom check` shows them ([`check_project`]); a
/// check that fails is one problem in no file.
#[cfg(not(target_arch = "wasm32"))]
pub fn problems_of(p: &Project) -> Vec<Diagnostic> {
    match check_project(p) {
        Ok(doc) => diagnostics(p, &doc),
        Err(e) => vec![Diagnostic::error(
            "E0000",
            Span::new(FileId(u32::MAX), 0, 0),
            format!("the checker written in prom failed: {e}"),
        )],
    }
}

/// The types lowering takes for `p`, a project read some other way than
/// by a command's front end (a library's caller, a test): the prom
/// checker run on it, asked for them, keeping nothing (spec/typed.md
/// §6.60). What [`Runtime::checked_types`] takes when nothing else was
/// said. A project it cannot type (never, but for a bug) stops the process.
#[cfg(not(target_arch = "wasm32"))]
pub fn types_of_project(p: &Project) -> crate::types::Types {
    let out = on_large_stack(|| {
        let mut s = Session::once().typing(true);
        s.check(p, &[], "")?;
        let typing = s.take_typing().ok_or("the prom checker gave no types")?;
        let types = crate::prom_types::types_lowering(p, &typing);
        p.shapes.keep_typing(typing);
        types
    });
    match out {
        Ok(types) => types,
        Err(e) => panic!("the types of the checker written in prom: {e}"),
    }
}

/// What the checker written in prom gives of the types of `p`'s values
/// (`checked.typing`, spec/typed.md §6.56), as it gives it: what `prom fmt`
/// tells a list from text with (§6.58, §6.65), on the trees of the prom
/// parser, which it reads itself. `None` when the check gives none. What
/// the prom parser reads of each file is kept in the project's cache, as
/// for `prom check`, and taken from there when the file has not changed.
#[cfg(not(target_arch = "wasm32"))]
pub fn typing_of(p: &Project) -> Option<Value> {
    on_large_stack(|| {
        let mut s = match p.in_memory {
            false => Session::with_cache(SelfhostCache::new(&p.root, sources_hash())),
            true => Session::once(),
        }
        .typing(true);
        s.check(p, &[], "").ok()?;
        s.take_typing()
    })
}

/// Runs the flow `flow` of `selfhost/fmt.prom` once (`prom fmt`,
/// spec/typed.md §6.65), keeping nothing, on a thread with a large stack
/// where there are threads.
pub fn fmt_run(flow: &str, inputs: Vec<(&str, Value)>) -> Result<Value, String> {
    let m = selfhost()
        .fmt
        .ok_or("the selfhost programs have no fmt.prom")?;
    #[cfg(target_arch = "wasm32")]
    return run_once(m, flow, inputs);
    #[cfg(not(target_arch = "wasm32"))]
    on_large_stack(|| Session::once().run(m, flow, inputs))
}

/// Runs the flow `flow` of `selfhost/lsp.prom` (`prom lsp`, spec/typed.md
/// §6.68), on this thread when it has a large stack. What it is given is
/// kept among the crossings of the selfhost programs' runs: each request is
/// given the project as it was last checked, which is then made typed once.
#[cfg(not(target_arch = "wasm32"))]
pub fn lsp_run(flow: &str, inputs: Vec<(&str, Value)>) -> Result<Value, String> {
    let m = selfhost()
        .lsp
        .ok_or("the selfhost programs have no lsp.prom")?;
    let run = || Session::once().keeping_given().run(m, flow, inputs);
    match on_large_stack_now() {
        true => run(),
        false => on_large_stack(run),
    }
}

/// Runs the flow `flow` of `selfhost/output.prom` (what `prom check`
/// prints, spec/typed.md §6.71), keeping nothing: on this thread when it
/// has a large stack (the check's own, `prom check`), else on one of its
/// own where there are threads.
pub fn output_run(flow: &str, inputs: Vec<(&str, Value)>) -> Result<Value, String> {
    let m = selfhost()
        .output
        .ok_or("the selfhost programs have no output.prom")?;
    #[cfg(target_arch = "wasm32")]
    return run_once(m, flow, inputs);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let run = || Session::once().run(m, flow, inputs);
        match on_large_stack_now() {
            true => run(),
            false => on_large_stack(run),
        }
    }
}

/// Runs the flow `flow` of `selfhost/lower.prom` (lowering's types,
/// spec/typed.md §6.82) once, keeping nothing: on this thread when it has
/// a large stack, else on one of its own.
#[cfg(not(target_arch = "wasm32"))]
pub fn lower_run(flow: &str, inputs: Vec<(&str, Value)>) -> Result<Value, String> {
    let m = selfhost()
        .lower
        .ok_or("the selfhost programs have no lower.prom")?;
    // Not counted as the program's native code (`PROM_NATIVE_STATS`): the
    // store runs beside it.
    let run = || crate::runtime::uncounted(|| Session::once().run(m, flow, inputs));
    match on_large_stack_now() {
        true => run(),
        false => on_large_stack(run),
    }
}

/// Runs the flow `flow` of `selfhost/dump.prom` (what `prom tokens` and
/// `prom ast` print, spec/typed.md §6.73) once, keeping nothing, on a
/// thread with a large stack.
#[cfg(not(target_arch = "wasm32"))]
pub fn dump_run(flow: &str, inputs: Vec<(&str, Value)>) -> Result<Value, String> {
    let m = selfhost()
        .dump
        .ok_or("the selfhost programs have no dump.prom")?;
    on_large_stack(|| Session::once().run(m, flow, inputs))
}

/// Runs the flow `flow` of `selfhost/store.prom` (the store, spec/system.md
/// §15) once, keeping nothing, on a thread with a large stack. An error
/// when the selfhost programs have no store (a seed made before it, while
/// prom is built).
#[cfg(not(target_arch = "wasm32"))]
pub fn store_run(flow: &str, inputs: Vec<(&str, Value)>) -> Result<Value, String> {
    let m = selfhost()
        .store
        .ok_or("the selfhost programs have no store.prom")?;
    // Not counted as the program's native code (`PROM_NATIVE_STATS`): the
    // store runs beside it.
    let run = || crate::runtime::uncounted(|| Session::once().run(m, flow, inputs));
    match on_large_stack_now() {
        true => run(),
        false => on_large_stack(run),
    }
}

/// Runs the flow `flow` of `selfhost/serve.prom` (`prom serve`, spec/
/// system.md §13) on a thread with a large stack: `serve` runs until the
/// process is stopped, unless it cannot listen. An error when the
/// selfhost programs have no server (a seed made before it).
#[cfg(not(target_arch = "wasm32"))]
pub fn serve_run(flow: &str, inputs: Vec<(&str, Value)>) -> Result<Value, String> {
    let m = selfhost()
        .serve
        .ok_or("the selfhost programs have no serve.prom")?;
    on_large_stack(|| Session::once().run(m, flow, inputs))
}

/// Grants the selfhost programs the store's folder, and only it, to
/// write (`[permissions]` in `selfhost/prom.toml` names a folder to stand
/// for it, since the store's is known only when prom runs), and makes it
/// the folder their system operations start from: `store.prom` writes
/// there and nowhere else (spec/system.md §15).
#[cfg(not(target_arch = "wasm32"))]
fn grant_store(p: &mut Project) {
    p.config.permissions.write.clear();
    if let Some(dir) = cache::store::dir() {
        p.config
            .permissions
            .write
            .push(crate::runtime::system::prom_path(dir));
        p.folder = Some(dir.to_path_buf());
    }
}

/// The prom checker's types could not be read (never, but for a bug): a
/// debug build says so and stops; a release build runs the prom checker
/// again ([`types_again`]).
fn no_types(e: &str) {
    if cfg!(debug_assertions) || std::env::var_os("PROM_TYPES_STRICT").is_some() {
        panic!("the types of the checker written in prom: {e}");
    }
}

/// The tree of each module of a project, in order.
#[cfg(not(target_arch = "wasm32"))]
type Trees = Vec<Result<crate::ast::File, String>>;

/// What a check is to print (`output.check_shown`, spec/typed.md §6.71):
/// the files of the project (`output.shown_file`), in terminal colors or
/// not, and whether the document of `prom check --json`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Show {
    pub files: Value,
    pub colour: bool,
    pub json: bool,
}

/// What `prom check` asks [`front_end`] to print: the folder paths are
/// shown from, colors, and whether the `--json` document.
#[cfg(not(target_arch = "wasm32"))]
type Shown = (std::path::PathBuf, bool, bool);

/// What [`front_end`] gives of a project: what its caller made of the
/// checker's report and the document of `prom check --json` (`Json::Null`
/// when it was not made), the trees of its modules, and what the check
/// gave of the types lowering takes, when it was asked for them.
#[cfg(not(target_arch = "wasm32"))]
type Checked<T> = ((T, Json), Trees, Option<Value>);

/// What the thread that loads the project hands to the one that checks
/// it ([`front_end`]): the project, the problems found loading it, how its
/// folder is shown, what it read for the check, and whether the check is
/// to give back what the prom parser read of each file (the trees of the
/// project were wanted and not found in its cache, [`KeptTrees`]), and
/// whether it is to give the types lowering takes (spec/typed.md §6.56).
#[cfg(not(target_arch = "wasm32"))]
type Given = (Project, Vec<Diagnostic>, String, ReadAhead, bool, bool);

/// The trees the prom parser gives for the files of a project, read back
/// into Rust trees ([`tree_of`]), kept in the project's cache in one entry
/// for exactly these texts in this order (`.prom-cache/<build>/prom-asts/`,
/// spec/typed.md §6.55): a run whose files did not change takes its trees
/// from there, encoded as the parse cache encodes trees
/// ([`cache::ast_codec`]), and the prom checker checks the project as for
/// `prom check`, from what the cache keeps typed, giving nothing back but
/// its report. The key has the hash of the selfhost sources, so a tree is
/// only ever the prom parser's.
#[cfg(not(target_arch = "wasm32"))]
struct KeptTrees {
    path: std::path::PathBuf,
    key: String,
    all: String,
}

#[cfg(not(target_arch = "wasm32"))]
impl KeptTrees {
    fn new(p: &Project) -> Self {
        let mut all = String::new();
        for m in &p.modules {
            let t = &p.sources.get(m.file).text();
            all.push_str(&t.len().to_string());
            all.push('\n');
            all.push_str(t);
        }
        let key = format!("{} prom trees {:016x}", cache::build_key(), sources_hash());
        cache::gc::used_by(&p.root);
        let path = cache::entry_path("prom-asts", &key, &all);
        KeptTrees { path, key, all }
    }

    /// The entry's payload, if there is one for these texts.
    fn read(&self) -> Option<cache::Payload> {
        cache::read_entry(&self.path, &self.key, &self.all)
    }

    /// The trees of the modules whose files are `files`, in order, from
    /// `payload` ([`KeptTrees::read`]): how many, then each tree after its
    /// length. `None` unless whole.
    fn decode(files: &[FileId], payload: &[u8]) -> Option<Trees> {
        let mut r = cache::bytes::Reader::new(payload);
        if r.len()? != files.len() {
            return None;
        }
        let mut out = Vec::with_capacity(files.len());
        for &f in files {
            let n = r.len()?;
            let (tree, _) = cache::ast_codec::decode(f, r.bytes(n)?)?;
            out.push(Ok(tree));
        }
        r.at_end().then_some(out)
    }

    /// Keeps `trees`, the trees of `p`'s modules, when every one was read.
    fn write(&self, p: &Project, trees: &Trees) {
        let mut w = cache::bytes::Writer::default();
        w.len(trees.len());
        for (m, tree) in p.modules.iter().zip(trees) {
            let Ok(tree) = tree else { return };
            let Some(payload) = cache::ast_codec::encode(m.file, tree, &[]) else {
                return;
            };
            w.len(payload.len());
            w.buf.extend_from_slice(&payload);
        }
        cache::write_entry(&self.path, &self.key, &self.all, &w.buf);
    }
}

/// How many bytes of source a project has at least for lowering in prom
/// to run beside the reading of its trees ([`front_end`], spec/typed.md
/// §6.91).
#[cfg(not(target_arch = "wasm32"))]
const LOWER_ASIDE_BYTES: usize = 64 << 10;

/// Load the project of `target` (listing its files, not reading them), and
/// check it with the prom lexer, parser and checker,
/// on a thread with a large stack; with `trees`, also the prom parser's
/// tree of every module as the Rust tree: from the project's cache when
/// it keeps them for these texts ([`KeptTrees`], decoded on this thread
/// while the project is checked), else read back from what the check
/// gives ([`tree_of`]), and then kept there. `loaded` is called with the
/// project once it is loaded, on this thread.
#[cfg(not(target_arch = "wasm32"))]
fn front_end<T: Send + 'static>(
    target: &Path,
    shown_root: impl Fn(&Project) -> String,
    use_cache: bool,
    trees: bool,
    loaded: impl FnOnce(&Project) -> bool,
    show: Option<Shown>,
    then: impl FnOnce(&Project, Value, Option<Value>) -> Result<(T, Json), String> + Send + 'static,
) -> (Project, Result<Checked<T>, String>) {
    // The selfhost programs are read on threads of their own from now on
    // (spec/typed.md §6.51); they are loaded and made ready for the engine
    // (`Runtime::prepare`) on the thread with a large stack that then runs
    // them, while this one loads the project and hands it over.
    read_ahead();
    let project_given = Arc::new(crate::handoff::Handoff::default());
    let given = project_given.clone();
    // What the cache keeps typed of the project's files, for a check that
    // loads them (`Session::keeps_typed`): told each file's text as it is
    // read, then read and loaded on this thread and the checker's
    // (`EntriesAhead`, spec/typed.md §6.53). With `trees`, used when the
    // trees are kept too ([`KeptTrees`]).
    let typed = use_cache && engine().takes_typed();
    let ahead = typed.then(|| Arc::new(EntriesAhead::default()));
    let guess = ahead.clone();
    let run = crate::handoff::spawn("prom-selfhost", Some(STACK_BYTES), move || {
        LARGE_STACK.set(true);
        // The project's entry, read while the project is read, and its
        // modules loaded once the selfhost program is ready (spec/typed.md
        // §6.54).
        if let Some(a) = &guess {
            a.guess();
        }
        let sh = selfhost();
        match engine() {
            // Its machine code put in place: what the run needs first.
            Engine::Native => runtime(sh.project).prepare(),
            // The typed virtual machine makes what each flow runs on
            // threads and waits for them: meanwhile, while the run starts
            // (it waits for what it needs that is not made yet). Not
            // waited for: the process may end first.
            _ => {
                let _ = std::thread::Builder::new()
                    .name("prom-prepare".into())
                    .stack_size(64 << 20)
                    .spawn(move || runtime(sh.project).prepare());
            }
        }
        if let Some(a) = &guess {
            a.work();
        }
        let (project, earlier, root, read, reads, typing): Given = given.take();
        // With `PROM_LOWER` set, lowering's types and TIR are worked out in
        // prom from the trees the check gives back, on a thread of their
        // own while this one reads the trees into Rust's (spec/typed.md
        // §6.91); in the check itself when it gives none back, or for a
        // small project, where starting that thread takes longer than
        // lowering it.
        let aside = reads
            && typing
            && crate::prom_types::lower_mode() != crate::prom_types::LowerMode::Rust
            && project
                .modules
                .iter()
                .map(|m| project.sources.get(m.file).text().len())
                .sum::<usize>()
                >= LOWER_ASIDE_BYTES;
        let mut s = match use_cache {
            true => Session::with_cache(SelfhostCache::new(&project.root, sources_hash())),
            false => Session::once(),
        }
        .exiting()
        .with_read(read)
        .typing(typing);
        if aside {
            s = s.lowering_aside();
        }
        let show = show.map(|(cwd, colour, json)| Show {
            files: crate::output::shown_files(&project, &cwd),
            colour,
            json,
        });
        let out = s
            .check_showing(&project, &earlier, &root, reads, show)
            .and_then(|(report, reads, printed)| {
                let typing = s.take_typing();
                if aside && let Some(typing) = &typing {
                    crate::prom_types::lower_aside(&project, &reads, typing);
                }
                let read: Trees = project
                    .modules
                    .iter()
                    .zip(&reads)
                    .map(|(m, r)| tree_of(project.sources.get(m.file), m.file, r))
                    .collect();
                let made = then(&project, report, printed)?;
                Ok((made, read, typing))
            });
        (project, out)
    })
    .expect("cannot start a thread for the prom checker");
    let tell = ahead.as_deref().map(|a| a as project::Told);
    let (project, earlier, all) = project::load_apart_listing(target, &ParseCache::unread(), tell);
    let root = shown_root(&project);
    let files = all.iter().map(|f| file_value(&project.root, f)).collect();
    // The trees kept for these texts, when they are wanted: the check then
    // gives back nothing but its report.
    let kept = (trees && typed && !project.in_memory).then(|| KeptTrees::new(&project));
    let found = kept.as_ref().and_then(KeptTrees::read);
    let reads = trees && found.is_none();
    let ids: Vec<FileId> = project.modules.iter().map(|m| m.file).collect();
    let typing = loaded(&project);
    project_given.give((
        project,
        earlier,
        root,
        ReadAhead {
            typed: ahead.clone(),
            files,
        },
        reads,
        typing,
    ));
    if let Some(a) = &ahead {
        a.all_told();
        a.work();
    }
    let decoded = found.map(|payload| KeptTrees::decode(&ids, &payload));
    let (project, out) = match run.take() {
        Ok(out) => out,
        Err(e) => std::panic::resume_unwind(e),
    };
    let out = out.and_then(|(doc, read, typing)| {
        let read = match decoded {
            // Not given back by the check: kept.
            Some(Some(trees)) => trees,
            // Kept, but not whole (never, but for a damaged cache): read
            // again, and kept again.
            Some(None) => {
                let trees = read_trees(&project)?;
                if let Some(k) = &kept {
                    k.write(&project, &trees);
                }
                trees
            }
            // Given back by the check (or no trees wanted): kept.
            None => {
                if let Some(k) = &kept {
                    k.write(&project, &read);
                }
                read
            }
        };
        Ok((doc, read, typing))
    });
    (project, out)
}

/// The prom parser's tree of every module of `p`, read again, without a
/// cache: when the trees kept for its texts were found damaged.
#[cfg(not(target_arch = "wasm32"))]
fn read_trees(p: &Project) -> Result<Trees, String> {
    on_large_stack(|| {
        let mut s = Session::once();
        p.modules
            .iter()
            .map(|m| {
                let source = p.sources.get(m.file);
                let read = s.read(source.text())?;
                Ok(tree_of(source, m.file, &read))
            })
            .collect()
    })
}

/// What the lexer written in prom gives for `source` (`lexer.lexed_of`):
/// its `tokens` and its errors (`problems`), run alone when `prom tokens`
/// cannot run `dump.tokens_shown` (spec/typed.md §6.73).
pub fn lexed(source: &str) -> Result<Value, String> {
    let inputs = vec![("source", Value::text(source))];
    #[cfg(target_arch = "wasm32")]
    return run_once(selfhost().lexer, "lexed_of", inputs);
    #[cfg(not(target_arch = "wasm32"))]
    on_large_stack(|| Session::once().run(selfhost().lexer, "lexed_of", inputs))
}

/// What the parser written in prom gives for `source` (`parser.read_of`),
/// read once, kept nowhere: its `tokens`, its `tree` and its syntax errors
/// (`problems`), run alone when `prom ast` cannot run `dump.ast_shown`
/// (spec/typed.md §6.73).
pub fn read_once(source: &str) -> Result<Value, String> {
    #[cfg(target_arch = "wasm32")]
    return run_once(
        selfhost().parser,
        "read_of",
        vec![("source", Value::text(source))],
    );
    #[cfg(not(target_arch = "wasm32"))]
    on_large_stack(|| Session::once().read(source))
}

/// What the parser written in prom gives for `source` read leniently
/// (`parser.lenient_read_of`): a `run` inside a larger value is read
/// without an error (E0117), as before prom 0.16, so that `prom fmt` can
/// move it to a line of its own (spec/typed.md §6.61). Read once, kept
/// nowhere.
pub fn lenient_read_once(source: &str) -> Result<Value, String> {
    let inputs = vec![("source", Value::text(source))];
    #[cfg(target_arch = "wasm32")]
    return run_once(selfhost().parser, "lenient_read_of", inputs);
    #[cfg(not(target_arch = "wasm32"))]
    on_large_stack(|| Session::once().run(selfhost().parser, "lenient_read_of", inputs))
}

/// What `prom fmt` took of `text`, the file `id`, from the lexer and
/// parser written in prom until it was written in prom itself
/// (spec/typed.md §6.61, §6.65), which `tests/fmt.rs` still compares with
/// what the Rust lexer and parser read: its tokens as Rust
/// [`crate::token::Token`]s ([`crate::ast_read::tokens`]), its tree, and its errors, the
/// lexer's and the parser's. With `lenient`, read as
/// [`lenient_read_once`] reads it. A text the parser cannot read, or
/// whose tokens cannot be read back (never, but for a bug), has no tokens
/// and no tree, and one error.
pub fn fmt_read(
    id: FileId,
    text: &str,
    lenient: bool,
) -> (Vec<crate::token::Token>, crate::ast::File, Vec<Diagnostic>) {
    let read = match lenient {
        true => lenient_read_once(text),
        false => read_once(text),
    };
    let source = SourceFile::new(std::path::PathBuf::new(), text.to_string());
    let failed = |e: String| {
        let d = Diagnostic::error(
            "E0000",
            Span::new(id, 0, 0),
            format!("the parser written in prom failed: {e}"),
        );
        (vec![], crate::ast::File::default(), vec![d])
    };
    let read = match read {
        Ok(read) => read,
        Err(e) => return failed(e),
    };
    let field = |name: &str| match &read {
        Value::Record(r) => r.get(name).cloned().unwrap_or(Value::Missing),
        _ => Value::Missing,
    };
    let (tokens, tree) =
        match crate::ast_read::read_with_tokens(&source, id, &field("tokens"), &field("tree")) {
            Ok(both) => both,
            Err(e) => return failed(e),
        };
    // As [`parse`]: a tree that cannot be read back is empty, its syntax
    // errors still given.
    let tree = tree.unwrap_or_default();
    (tokens, tree, problems(&source, id, &read))
}

/// The tree and syntax errors of `text`, the file `id`, as the lexer and
/// parser written in prom read it, without a cache: what
/// [`cache::parse`] gives (spec/typed.md §6.60). A file whose tree cannot
/// be read back has an empty one, its syntax errors still given.
pub fn parse(id: FileId, text: &str) -> (crate::ast::File, Vec<Diagnostic>) {
    let source = SourceFile::new(std::path::PathBuf::new(), text.to_string());
    match read_once(text) {
        Ok(read) => {
            let diags = problems(&source, id, &read);
            let tree = tree_of(&source, id, &read).unwrap_or_default();
            (tree, diags)
        }
        Err(e) => (
            crate::ast::File::default(),
            vec![Diagnostic::error(
                "E0000",
                Span::new(id, 0, 0),
                format!("the parser written in prom failed: {e}"),
            )],
        ),
    }
}

/// The errors in what `lexer.lexed_of` or `parser.read_of` gave for
/// `source` (its `problems`, `problem` records of `selfhost/lexer.prom`),
/// as diagnostics in the file `id`, in the order they were found.
pub fn problems(source: &SourceFile, id: FileId, read: &Value) -> Vec<Diagnostic> {
    let doc = match read {
        Value::Record(r) => r.get("problems").map(Value::to_json).unwrap_or_default(),
        _ => Json::Null,
    };
    let number = |d: &Json, k: &str| d[k].as_u64().unwrap_or(1) as usize;
    doc.as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            let start = source.offset(number(d, "line"), number(d, "col"));
            let end = source.offset(number(d, "end_line"), number(d, "end_col"));
            let code = d["code"].as_str().unwrap_or_default();
            Diagnostic {
                // The syntax warnings (W0120, an old call) are the codes
                // that start with `W`, as everywhere.
                severity: match code.starts_with('W') {
                    true => Severity::Warning,
                    false => Severity::Error,
                },
                code: crate::diag::static_code(code),
                message: d["message"].as_str().unwrap_or_default().to_string(),
                span: Span::new(id, start, end.max(start)),
                label: d["label"]
                    .as_str()
                    .filter(|l| !l.is_empty())
                    .map(String::from),
                notes: d["notes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|n| n.as_str().map(String::from))
                    .collect(),
            }
        })
        .collect()
}

/// The tree of a file from what `parser.read_of` gives for it, as the Rust
/// tree, with its spans in the file `id`.
pub fn tree_of(source: &SourceFile, id: FileId, read: &Value) -> Result<crate::ast::File, String> {
    let field = |name: &str| match read {
        Value::Record(r) => r.get(name).cloned().unwrap_or(Value::Missing),
        _ => Value::Missing,
    };
    crate::ast_read::read(source, id, &field("tokens"), &field("tree"))
}

/// The diagnostics of a document, turned back into [`Diagnostic`]s with
/// spans in the project's files, to be shown the way `prom check` shows
/// them, in its order ([`check_json::sort`]). A diagnostic in no file (or
/// in a file the project does not have) gets the span of no file.
pub fn diagnostics(p: &Project, doc: &Json) -> Vec<Diagnostic> {
    let files: HashMap<String, FileId> = p
        .sources
        .files()
        .map(|(id, f)| (relative(&p.root, &f.path), id))
        .collect();
    let text = |d: &Json, k: &str| d[k].as_str().unwrap_or_default().to_string();
    let number = |d: &Json, k: &str| d[k].as_u64().unwrap_or(1) as usize;
    let mut out: Vec<Diagnostic> = doc["diagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            let span = match d["file"].as_str().and_then(|f| files.get(f)) {
                Some(&id) => {
                    let f = p.sources.get(id);
                    let start = f.offset(number(d, "line"), number(d, "col"));
                    let end = f.offset(number(d, "end_line"), number(d, "end_col"));
                    Span::new(id, start, end.max(start))
                }
                None => Span::new(FileId(u32::MAX), 0, 0),
            };
            Diagnostic {
                severity: if d["severity"] == "warning" {
                    Severity::Warning
                } else {
                    Severity::Error
                },
                code: crate::diag::static_code(&text(d, "code")),
                message: text(d, "message"),
                span,
                label: d["label"].as_str().map(String::from),
                notes: d["notes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|n| n.as_str().map(String::from))
                    .collect(),
            }
        })
        .collect();
    check_json::sort(&mut out);
    out
}

pub(crate) fn record(fields: Vec<(&str, Value)>) -> Value {
    Value::record(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<BTreeMap<_, _>>(),
    )
}

/// A path relative to the project's root, with `/` between its parts.
pub(crate) fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Every file under the project's root, relative to it, for `knowledge`
/// lines.
/// Hidden entries (`.prom-cache`, `.git`) are never project files
/// (`project::files_under`).
fn all_files(p: &Project) -> Vec<Value> {
    let mut out = vec![];
    project::files_under(&p.root, &mut out);
    out.iter().map(|f| file_value(&p.root, f)).collect()
}

/// A file of the project as the prom checker takes it: its path relative
/// to the root.
fn file_value(root: &Path, path: &Path) -> Value {
    Value::text(relative(root, path))
}

/// Every diagnostic of a document, one line each: the fields of
/// spec/diagnostics.md §2.1.
#[cfg(not(target_arch = "wasm32"))]
fn diagnostics_of(doc: &Json) -> Vec<String> {
    let line_of = |d: &Json| {
        let get = |k: &str| match &d[k] {
            Json::Null => "null".to_string(),
            v => v.to_string(),
        };
        [
            "severity", "code", "file", "line", "col", "end_line", "end_col", "message", "label",
            "notes",
        ]
        .iter()
        .map(|k| format!("{k}={}", get(k)))
        .collect::<Vec<_>>()
        .join(" ")
    };
    doc["diagnostics"]
        .as_array()
        .map(|d| d.iter().map(line_of).collect())
        .unwrap_or_default()
}

/// What `build.rs` makes of the selfhost programs when prom is built,
/// through `prom-stage0` (these sources, built for the machine that builds
/// prom): spec/typed.md §6.50, §6.57. Not for anything else.
///
/// The selfhost programs are compiled by themselves: `build.rs` gives
/// [`linking::build`] the seed (`stage0/seed/selfhost.seed`), the trees and
/// the prom checker's types of the selfhost sources as some earlier build
/// read them ([`linking::Seed`]). The seed's program is lowered with those
/// types and run on the typed VM over the selfhost sources as they are now;
/// what it reads (their trees, and the types the prom checker gives for
/// them) is lowered into the program linked into prom, and is the seed the
/// next build may start from.
#[doc(hidden)]
pub mod linking {
    use super::*;
    use crate::ast::File;

    /// What a seed starts with.
    const SEED_MAGIC: &str = "prom selfhost seed";

    /// The version of the seed's format ([`write_seed`]): 2 holds what
    /// `selfhost/lower.prom` made of the selfhost programs (their types and
    /// TIR, spec/typed.md §6.96) where 1 held what the checker gave of
    /// their types. A change to the format, or to the encodings it holds
    /// (`ast_codec`, the flow types and TIR of spec/tir-codec.md), that
    /// makes the seed in the repository unreadable needs the seed refreshed
    /// in two steps (§6.57).
    pub const SEED_FORMAT: u64 = 2;

    /// A seed, read and checked ([`Seed::read`]): the files of the
    /// selfhost project it was made from, each with its text and the bytes
    /// of its tree (`ast_codec`, empty for a file that is not a `.prom`
    /// one), and what it is lowered with ([`Lowering`]).
    pub struct Seed {
        files: Vec<(String, String, Vec<u8>)>,
        lowering: Lowering,
    }

    /// What a seed's selfhost programs are lowered with.
    enum Lowering {
        /// Format 1: what the prom checker gave of the types lowering
        /// takes (`checked.typing`, spec/typed.md §6.56), lowered in Rust.
        Typing(Value),
        /// Format 2: what `selfhost/lower.prom` made of the project, the
        /// types lowering takes and the TIR of every flow (the flow types
        /// of spec/tir-codec.md §9, §6.96).
        Lowered(Vec<u8>),
    }

    /// What `lower.check_sources` worked out of the project it checked, in
    /// `lowered` of the `typing` it gives (spec/typed.md §6.91): the types
    /// lowering takes and the TIR of every flow. An error when it gave
    /// none.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn lowered_of(typing: &Value) -> Result<&[u8], String> {
        match typing {
            Value::Record(r) => match r.get("lowered") {
                Some(Value::Bytes(b)) => Ok(b.as_slice()),
                _ => Err("lower.prom did not lower the selfhost programs".into()),
            },
            _ => Err("the prom checker gave no types".into()),
        }
    }

    /// The seed of `p`, the selfhost project read by the front end written
    /// in prom ([`read_sources`]), and `lowered`, what `selfhost/lower.prom`
    /// made of it (spec/typed.md §6.57, §6.96): the magic text and the
    /// format, the files of [`sources`] in order, each as its path, its
    /// text and its tree (`ast_codec`, its spans without their file), the
    /// flow types and TIR as lower.prom wrote them (spec/tir-codec.md §9),
    /// and a checksum of everything before it ([`cache::bytes::sum`], eight
    /// bytes, least significant first). Numbers are LEB128 and texts UTF-8,
    /// so the seed is the same bytes on every machine.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn write_seed(p: &Project, lowered: &[u8]) -> Result<Vec<u8>, String> {
        let mut w = cache::bytes::Writer::default();
        w.str(SEED_MAGIC);
        w.uint(SEED_FORMAT);
        w.len(sources().len());
        for (at, (path, text)) in sources().iter().enumerate() {
            w.str(path);
            w.str(text);
            let tree = match path.ends_with(".prom") {
                true => {
                    let m = module_of(p, sources(), at)?;
                    cache::ast_codec::encode(m.file, &m.ast, &[])
                        .ok_or_else(|| format!("the tree of {path} cannot be encoded"))?
                }
                false => vec![],
            };
            w.len(tree.len());
            w.buf.extend_from_slice(&tree);
        }
        w.len(lowered.len());
        w.buf.extend_from_slice(lowered);
        let sum = cache::bytes::sum(&w.buf);
        w.buf.extend_from_slice(&sum.to_le_bytes());
        Ok(w.buf)
    }

    /// The module of `p` whose file is the `at`th of [`sources`]: the
    /// selfhost project numbers its files so.
    #[cfg(not(target_arch = "wasm32"))]
    fn module_of<'p>(
        p: &'p Project,
        files: &[(&str, &str)],
        at: usize,
    ) -> Result<&'p project::Module, String> {
        p.modules
            .iter()
            .find(|m| m.file.0 as usize == at)
            .filter(|m| p.sources.get(m.file).text() == files[at].1)
            .ok_or_else(|| format!("no module of the selfhost project is {}", files[at].0))
    }

    impl Seed {
        /// The seed `bytes` hold ([`write_seed`]); an error saying why when
        /// they are not one this build reads.
        pub fn read(bytes: &[u8]) -> Result<Seed, String> {
            let bad = || "not a whole seed".to_string();
            let (body, sum) = bytes
                .split_last_chunk::<8>()
                .ok_or("not a seed of the selfhost programs")?;
            let mut r = cache::bytes::Reader::new(body);
            if r.str() != Some(SEED_MAGIC) {
                return Err("not a seed of the selfhost programs".into());
            }
            // Format 1 is still read, so that the seed in the repository
            // could be refreshed into format 2 (spec/typed.md §6.96).
            let format = match r.uint().ok_or_else(bad)? {
                n @ (1 | SEED_FORMAT) => n,
                n => return Err(format!("a seed of format {n}, not {SEED_FORMAT}")),
            };
            let n = r.len().ok_or_else(bad)?;
            let mut files = Vec::with_capacity(n.min(64));
            for _ in 0..n {
                let path = r.string().ok_or_else(bad)?;
                let text = r.string().ok_or_else(bad)?;
                let len = r.len().ok_or_else(bad)?;
                let tree = r.bytes(len).ok_or_else(bad)?.to_vec();
                files.push((path, text, tree));
            }
            let len = r.len().ok_or_else(bad)?;
            let lowering = r.bytes(len).ok_or_else(bad)?;
            if !r.at_end() || u64::from_le_bytes(*sum) != cache::bytes::sum(body) {
                return Err("the seed is damaged (its checksum is not its bytes')".into());
            }
            let lowering = match format {
                1 => Lowering::Typing(
                    cache::value_codec::decode(lowering).ok_or("the seed's types are damaged")?,
                ),
                _ => Lowering::Lowered(lowering.to_vec()),
            };
            Ok(Seed { files, lowering })
        }

        /// The selfhost project the seed was made from, with every tree and
        /// what it is lowered with ([`Lowering`]): the types and TIR
        /// `selfhost/lower.prom` made of it (spec/typed.md §6.96), so that
        /// no flow is lowered in Rust; or, in a seed of format 1, the prom
        /// checker's types (§6.56), lowered in Rust. Kept for the rest of
        /// the process: what the selfhost programs run on while prom is
        /// built.
        fn project(&self) -> Result<&'static Project, String> {
            let files: Vec<(&'static str, &'static str)> = self
                .files
                .iter()
                .map(|(p, t, _)| -> (&'static str, &'static str) {
                    (Box::leak(p.clone().into()), Box::leak(t.clone().into()))
                })
                .collect();
            let files: &'static [(&'static str, &'static str)] = Box::leak(files.into());
            let failed = std::sync::Mutex::new(None);
            let trees = |path: &str, id: FileId| {
                let (_, _, bytes) = self.files.iter().find(|(p, _, _)| p == path)?;
                match cache::ast_codec::decode(id, bytes) {
                    Some((tree, diags)) => Some((Arc::new(tree).into(), diags)),
                    None => {
                        *failed.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(format!("the seed's tree of {path} is damaged"));
                        Some((Arc::new(File { decls: vec![] }).into(), vec![]))
                    }
                }
            };
            let config = files
                .first()
                .filter(|(p, _)| *p == project::CONFIG_FILE)
                .map(|(_, t)| project::config_of(t));
            let (p, problems) = project::from_memory_trees(files, &trees, config);
            if let Some(e) = failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
                return Err(e);
            }
            if !problems.is_empty() {
                return Err(format!("the seed's project has problems: {problems:?}"));
            }
            let types = match &self.lowering {
                Lowering::Typing(typing) => crate::prom_types::types(&p, typing),
                Lowering::Lowered(bytes) => crate::prom_types::decode(&p, bytes),
            }
            .map_err(|e| format!("the seed's types: {e}"))?;
            #[cfg(not(target_arch = "wasm32"))]
            if let Lowering::Lowered(_) = self.lowering {
                left_to_rust(&p, &types)?;
            }
            p.shapes.set_checked(types);
            Ok(Box::leak(Box::new(p)))
        }

        /// The selfhost programs of the seed ([`Seed::project`]): those that
        /// run while prom is built, and in the browser playground when no
        /// typed program is linked into it (spec/typed.md §6.59, §6.63).
        pub(crate) fn selfhost(&self) -> Result<Selfhost, String> {
            let project = self.project()?;
            let at = |rel: &str| {
                project
                    .modules
                    .iter()
                    .position(|m| m.rel == rel)
                    .ok_or_else(|| format!("the seed's project has no module {rel}"))
            };
            Ok(Selfhost {
                project,
                lexer: at("/lexer")?,
                parser: at("/parser")?,
                checker: at("/checker")?,
                fmt: at("/fmt").ok(),
                lsp: at("/lsp").ok(),
                estimate: at("/estimate").ok(),
                output: at("/output").ok(),
                dump: at("/dump").ok(),
                lower: at("/lower").ok(),
                store: at("/store").ok(),
                serve: at("/serve").ok(),
                names: None,
                problems: vec![],
            })
        }
    }

    /// The selfhost programs the selfhost project's sources ([`sources`])
    /// are read by while prom is built: those of a seed ([`Seed::project`]).
    #[cfg(not(target_arch = "wasm32"))]
    static SEEDED: std::sync::Mutex<Option<&'static Selfhost>> = std::sync::Mutex::new(None);

    /// The selfhost programs [`run_seed`] made the ones that run, if any.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn seeded() -> Option<&'static Selfhost> {
        *SEEDED.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Makes the selfhost programs of `seed` the ones that run from now on.
    #[cfg(not(target_arch = "wasm32"))]
    fn run_seed(seed: &Seed) -> Result<(), String> {
        let sh = seed.selfhost()?;
        *SEEDED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::leak(Box::new(sh)));
        Ok(())
    }

    /// The selfhost project of [`sources`] read and checked by the front
    /// end written in prom that runs now (the one linked into prom, or a
    /// seed's while prom is built), its trees the prom parser's, and what
    /// the prom checker gives of the types lowering takes for it
    /// (`checked.typing`). An error with the problems found when it has
    /// any.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn read_sources() -> Result<(Project, Value), String> {
        read_sources_of(sources())
    }

    /// [`read_sources`] of the files `files` (paths and texts, in the order
    /// of [`sources`]).
    #[cfg(not(target_arch = "wasm32"))]
    fn read_sources_of(files: &[(&str, &str)]) -> Result<(Project, Value), String> {
        let (mut p, problems) =
            project::from_memory_cached(files, &ParseCache::unread(), Path::new(""));
        let (doc, reads, typing) = on_large_stack(|| -> Result<_, String> {
            let mut s = Session::once().typing(true);
            let (report, reads) = s.check_reading(&p, &problems, "", true)?;
            Ok((report.to_json(), reads, s.take_typing()))
        })?;
        if doc["errors"].as_u64() != Some(0) {
            return Err(format!(
                "the selfhost programs have problems:\n{}",
                diagnostics_of(&doc).join("\n")
            ));
        }
        let typing = typing.ok_or("the prom checker gave no types")?;
        if reads.len() != p.modules.len() {
            return Err("the prom parser read fewer files than the project has".into());
        }
        let sources = &p.sources;
        for (m, read) in p.modules.iter_mut().zip(&reads) {
            let tree = tree_of(sources.get(m.file), m.file, read)?;
            m.ast = Arc::new(tree).into();
        }
        Ok((p, typing))
    }

    /// The target prom is being built for, as cargo tells `build.rs`.
    #[cfg(not(target_arch = "wasm32"))]
    pub struct Target<'a> {
        pub triple: &'a str,
        /// `CARGO_CFG_TARGET_FEATURE`, split.
        pub features: Vec<&'a str>,
        /// Whether its native engine is built (`cfg(prom_native)` there).
        pub native: bool,
        pub pointer_width: &'a str,
        pub endian: &'a str,
        /// Whether it is built with debug assertions: the machine code
        /// generated differs with them.
        pub debug_assertions: bool,
        /// The flows the binary runs the selfhost programs from, by module
        /// and name ([`PLAYGROUND_ROOTS`]): only they and the flows they
        /// run are linked (spec/typed.md §6.66). `None`: every flow, those
        /// only the tools run ([`TOOLS`]) in parts read when first needed
        /// (§6.70).
        pub roots: Option<&'a [(&'a str, &'a str)]>,
    }

    /// The flows of the selfhost programs the browser playground runs, by
    /// module and name: `lexer.tokens_of`, which colors a file
    /// ([`tokens`]), `checker.check_sources`, which reads and checks one
    /// ([`load_memory`]), and `output.check_text`, which prints what the
    /// check found ([`crate::output::check_text`]). Its image keeps these
    /// and the flows they run, and no other (spec/typed.md §6.66), so a
    /// flow or a file of the selfhost programs it never runs adds nothing
    /// to it; running another flow there is an error ([`run_once`]).
    pub const PLAYGROUND_ROOTS: &[(&str, &str)] = &[
        ("/lexer", "tokens_of"),
        ("/checker", "check_sources"),
        ("/output", "check_text"),
    ];

    /// The selfhost files the browser playground leaves out of the project
    /// it runs in: the tools written in prom, `prom fmt`, `prom lsp`'s
    /// answers, `--estimate`, what `prom tokens` and `prom ast` print,
    /// lowering's types (`PROM_LOWER`), the store and `prom serve`, which
    /// it never runs, and which none
    /// of its flows uses (its project is checked without them when prom is
    /// built). So their declarations, types and paths are not in its module
    /// either (spec/typed.md §6.68, §6.69, §6.73, §6.82); `Selfhost::fmt`,
    /// `Selfhost::lsp`, `Selfhost::estimate`, `Selfhost::dump` and
    /// `Selfhost::lower` are `None` there.
    pub const PLAYGROUND_LEFT_OUT: &[&str] = &[
        "dump.prom",
        "estimate.prom",
        "fmt.prom",
        "lower.prom",
        "lsp.prom",
        "serve.prom",
        "store.prom",
    ];

    /// The selfhost files that are tools written in prom (`prom fmt`, `prom
    /// lsp`'s answers, `--estimate`, what `prom check`, `prom tokens` and
    /// `prom ast` print, lowering's types with `PROM_LOWER`, the store,
    /// `prom serve`), not the front
    /// end: a native `prom` links the flows only they run in parts of their
    /// own, read the first time one of their flows is needed, so that
    /// a command pays nothing at its start for a tool it does not run
    /// (spec/typed.md §6.70). `prom check` reads `output.prom`'s part each
    /// time, `run` and `test` only to show a project's errors (§6.71).
    pub const TOOLS: &[&str] = &[
        "dump.prom",
        "estimate.prom",
        "fmt.prom",
        "lower.prom",
        "lsp.prom",
        "output.prom",
        "serve.prom",
        "store.prom",
    ];

    /// Each of `roots` (module and flow name) as its module's number and
    /// its declaration's in `p`; an error naming the first that is not a
    /// flow of `p`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn roots_in(
        p: &Project,
        roots: &[(&str, &str)],
    ) -> Result<Vec<(usize, usize)>, String> {
        roots
            .iter()
            .map(|&(rel, flow)| {
                let m = p.modules.iter().position(|m| m.rel == rel);
                m.and_then(|m| {
                    let d =
                        p.modules[m].decls().decls.iter().position(
                            |d| matches!(d, crate::decls::Decl::Flow(f) if f.name == flow),
                        );
                    Some((m, d?))
                })
                .ok_or_else(|| format!("the selfhost programs have no flow {flow} in {rel}"))
            })
            .collect()
    }

    /// What is linked into prom: the trees of the selfhost programs
    /// (`selfhost.ast`), the image ([`IMAGE`]), and the machine code with
    /// the alignment it needs, when there is code; with why there is no
    /// code (or no image) when there is not. And the seed of the selfhost
    /// sources as they are now ([`write_seed`]), which the next build may
    /// start from (`scripts/refresh-seed.sh`). When the image has every
    /// flow typed, the path and text of each file of [`sources`]
    /// ([`write_files`]): all the browser playground needs besides the
    /// image (spec/typed.md §6.63); else nothing.
    #[cfg(not(target_arch = "wasm32"))]
    pub struct Built {
        pub trees: Vec<u8>,
        /// The path and text of each selfhost source ([`write_texts`]).
        pub texts: Vec<u8>,
        pub image: Vec<u8>,
        pub code: Option<(Vec<u8>, u64)>,
        pub seed: Vec<u8>,
        pub files: Vec<u8>,
        pub notes: Vec<String>,
    }

    /// What [`write_files`] starts with.
    const FILES_MAGIC: &str = "prom selfhost files";

    /// What [`write_texts`] starts with.
    #[cfg(not(target_arch = "wasm32"))]
    const TEXTS_MAGIC: &str = "prom selfhost texts";

    /// The path and text of each file of [`sources`], in order, as
    /// [`write_files`] writes them but with every text: what `build.rs`
    /// packs into a native `prom` (`selfhost.text`, spec/typed.md §6.67),
    /// which unpacks it only when a text is asked for ([`sources`]).
    #[cfg(not(target_arch = "wasm32"))]
    fn write_texts() -> Vec<u8> {
        let mut w = cache::bytes::Writer::default();
        w.str(TEXTS_MAGIC);
        w.len(sources().len());
        for (path, text) in sources() {
            w.str(path);
            w.str(text);
        }
        w.buf
    }

    /// The files [`write_texts`] wrote, where they are in `bytes`; `None`
    /// when they are not such.
    #[cfg(all(not(prom_stage0), not(target_arch = "wasm32")))]
    pub(crate) fn read_texts(bytes: &'static [u8]) -> Option<Vec<(&'static str, &'static str)>> {
        let mut r = cache::bytes::Reader::new(bytes);
        if r.str()? != TEXTS_MAGIC {
            return None;
        }
        let n = r.len()?;
        let mut files = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            files.push((r.str()?, r.str()?));
        }
        r.at_end().then_some(files)
    }

    /// The path and text of each file of [`sources`], in order: the magic
    /// text, how many, then each path and text (LEB128 lengths, UTF-8), so
    /// the same bytes on every machine. With the image, what the browser
    /// playground makes the selfhost project of, rather than the seed's
    /// trees and types, which it then never needs (spec/typed.md §6.63).
    /// The text of a `.prom` file is left out (empty): the image has its
    /// declarations, and the program the bodies of its flows, so the
    /// playground never reads it (§6.66).
    #[cfg(not(target_arch = "wasm32"))]
    fn write_files(files: &[(&str, &str)]) -> Vec<u8> {
        let mut w = cache::bytes::Writer::default();
        w.str(FILES_MAGIC);
        w.len(files.len());
        for (path, text) in files {
            w.str(path);
            w.str(if path.ends_with(".prom") { "" } else { text });
        }
        w.buf
    }

    /// The files [`write_files`] wrote, where they are in `bytes`; `None`
    /// when they are not such (empty: no image was linked).
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn read_files(bytes: &'static [u8]) -> Option<Vec<(&'static str, &'static str)>> {
        let mut r = cache::bytes::Reader::new(bytes);
        if r.str()? != FILES_MAGIC {
            return None;
        }
        let n = r.len()?;
        let mut files = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            files.push((r.str()?, r.str()?));
        }
        r.at_end().then_some(files)
    }

    /// The declarations of a file as the typed engines need them when
    /// they run the program linked into prom (`decls::codec`, spec/typed.md
    /// §6.79): lowered from a copy of its tree with the flows' names and
    /// the names of their inputs, the records and choices without what
    /// their fields and options are for. What the program says instead
    /// (the flows' bodies and types) is left out. Empty if they cannot be
    /// kept (never), and the file is then read when prom runs.
    ///
    /// At run time they are decoded the first time the module's
    /// declarations are read ([`crate::project::Module::decls`]); the
    /// project has no tree.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn declarations(file: FileId, tree: &File) -> Vec<u8> {
        // A copy of the tree, through its bytes.
        let Some((mut tree, _)) = cache::ast_codec::encode(file, tree, &[])
            .and_then(|bytes| cache::ast_codec::decode(file, &bytes))
        else {
            return vec![];
        };
        for d in &mut tree.decls {
            match d {
                crate::ast::Decl::Flow(f) => {
                    f.body.clear();
                    f.gives = None;
                    for i in &mut f.inputs {
                        i.ty = None;
                    }
                }
                // What fields and options are for is said to the AI, which
                // the selfhost programs never ask (spec/typed.md §6.51).
                crate::ast::Decl::Record(r) => r.fields.iter_mut().for_each(|f| f.desc = None),
                crate::ast::Decl::Choice(c) => {
                    for o in &mut c.options {
                        o.desc = None;
                        o.fields.iter_mut().flatten().for_each(|f| f.desc = None);
                    }
                }
                _ => {}
            }
        }
        crate::decls::codec::encode(&crate::runtime::tir::lower_decls(&tree))
    }

    /// The flows and records of `tree`, in the order of its declarations:
    /// how many, then for each its kind ([`DeclKind`]), its place among the
    /// declarations and its name ([`Selfhost::decl_of`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn names(tree: &File) -> Vec<u8> {
        let named: Vec<(DeclKind, usize, &str)> = tree
            .decls
            .iter()
            .enumerate()
            .filter_map(|(k, d)| match d {
                crate::ast::Decl::Flow(f) => Some((DeclKind::Flow, k, f.name.name.as_str())),
                crate::ast::Decl::Record(r) => Some((DeclKind::Record, k, r.name.name.as_str())),
                _ => None,
            })
            .collect();
        let mut w = cache::bytes::Writer::default();
        w.len(named.len());
        for (kind, at, name) in named {
            w.u8(kind as u8);
            w.len(at);
            w.str(name);
        }
        w.buf
    }

    /// The trees of the `.prom` files of `p` (the selfhost project, read by
    /// the prom parser), in the format of [`ParseCache::prebuilt`]: for
    /// each file, a hash of its text (`cache::hash128`) and the bytes of its
    /// tree in parts of about 16 KB (`ast_codec::encode_parts`), decoded on
    /// threads; then what `selfhost/lower.prom` made of the project, its
    /// types and TIR ([`prebuilt_lowered`]).
    #[cfg(not(target_arch = "wasm32"))]
    fn trees(p: &Project, lowered: &[u8]) -> Vec<u8> {
        let mut entries = vec![];
        for (at, (path, text)) in sources().iter().enumerate() {
            if !path.ends_with(".prom") {
                continue;
            }
            // A file without a module (never) is left out, and read at run
            // time.
            let Ok(m) = module_of(p, sources(), at) else {
                continue;
            };
            if let Some(parts) = cache::ast_codec::encode_parts(m.file, &m.ast, &[], 16 << 10) {
                entries.push((*text, parts));
            }
        }
        let mut w = cache::bytes::Writer::default();
        w.len(entries.len());
        for (text, parts) in &entries {
            let hash = cache::hash128(&[text.as_bytes()]).to_le_bytes();
            w.len(hash.len());
            w.buf.extend_from_slice(&hash);
            w.len(parts.len());
            for part in parts {
                w.len(part.len());
                w.buf.extend_from_slice(part);
            }
        }
        // Then what `selfhost/lower.prom` made of them (spec/typed.md
        // §6.96): what [`whole`] is lowered with.
        w.len(lowered.len());
        w.buf.extend_from_slice(lowered);
        w.buf
    }

    /// An error naming the first flow of `p` that `selfhost/lower.prom` left
    /// to the lowering in Rust, or did not lower, in `types`: prom's own
    /// programs are lowered by lower.prom alone (spec/typed.md §6.96).
    #[cfg(not(target_arch = "wasm32"))]
    fn left_to_rust(p: &Project, types: &crate::types::Types) -> Result<(), String> {
        for m in &p.modules {
            for d in &m.ast.decls {
                let crate::ast::Decl::Flow(f) = d else {
                    continue;
                };
                match types.prom_tir(f) {
                    Some(Ok(_)) => {}
                    Some(Err(why)) => {
                        return Err(format!(
                            "lower.prom did not lower flow `{}` of {}: {why}",
                            f.name.name, m.rel
                        ));
                    }
                    None => {
                        return Err(format!(
                            "lower.prom did not lower flow `{}` of {}",
                            f.name.name, m.rel
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Where two seeds first differ, for a fixed point not reached.
    #[cfg(not(target_arch = "wasm32"))]
    fn first_difference(a: &[u8], b: &[u8]) -> String {
        let at = a
            .iter()
            .zip(b)
            .position(|(x, y)| x != y)
            .unwrap_or(a.len().min(b.len()));
        format!(
            "{} and {} bytes, first differing at byte {at}",
            a.len(),
            b.len()
        )
    }

    /// Everything linked into prom for `target`, the selfhost programs
    /// compiled by the selfhost programs of `seed` (spec/typed.md §6.57):
    /// the seed's are run on the typed VM to read the selfhost sources
    /// ([`read_sources`]) and lower them (`lower.check_sources`, §6.96),
    /// and what they made is linked. With
    /// `fixed_point`, what is read is made a seed and run again on the same
    /// sources, and must read them the same, byte for byte (stage 1 and 2
    /// the same). An error (the build stops) when the seed cannot be read
    /// or cannot read the selfhost sources.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn build(target: &Target, seed: &[u8], fixed_point: bool) -> Result<Built, String> {
        let started = std::time::Instant::now();
        let mut notes = vec![];
        // The seed's selfhost programs run on the typed VM, on any building
        // machine (spec/typed.md §6.57, §6.74): one that is not 64-bit
        // little-endian ran them on the dynamic VM, removed after prom 0.17;
        // none builds prom.
        Engine::set_default(Engine::Vm);
        let seed = Seed::read(seed)?;
        run_seed(&seed)?;
        drop(seed);
        let (whole, typing) = read_sources()?;
        let lowered = lowered_of(&typing)?.to_vec();
        drop(typing);
        let next = write_seed(&whole, &lowered)?;
        if std::env::var_os("PROM_SEED_STATS").is_some() {
            notes.push(format!(
                "stage 1 read the selfhost sources in {} ms",
                started.elapsed().as_millis()
            ));
        }
        if fixed_point {
            let started = std::time::Instant::now();
            run_seed(&Seed::read(&next)?)?;
            let (again, typing) = read_sources()?;
            let stage2 = write_seed(&again, lowered_of(&typing)?)?;
            if stage2 != next {
                return Err(format!(
                    "no fixed point: the selfhost programs compiled from the seed read their \
                     sources otherwise than those compiled from what they read ({})",
                    first_difference(&next, &stage2)
                ));
            }
            notes.push(format!(
                "fixed point: stage 2 read the selfhost sources as stage 1 did, the same {} bytes \
                 ({} ms)",
                next.len(),
                started.elapsed().as_millis()
            ));
        }
        if std::env::var_os("PROM_SEED_STATS").is_some() {
            notes.push(format!(
                "the seed has {} bytes, {} of them lower.prom's types and TIR",
                next.len(),
                lowered.len()
            ));
        }
        let all_trees = trees(&whole, &lowered);
        // Lowered by `selfhost/lower.prom` (the seed's), not in Rust
        // (spec/typed.md §6.96).
        let types = crate::prom_types::decode(&whole, &lowered)
            .map_err(|e| format!("the selfhost programs' types: {e}"))?;
        left_to_rust(&whole, &types)?;
        drop(lowered);
        whole.shapes.set_checked(types);
        let none = |trees: Vec<u8>, seed: Vec<u8>, notes: Vec<String>| Built {
            trees,
            texts: write_texts(),
            image: vec![],
            code: None,
            seed,
            files: vec![],
            notes,
        };
        // The typed program says where values are in frames as the
        // machine that made it lays them out: in 8-byte words on every
        // target, a `dyn` value as large as `Value` is. So the same on
        // every 64-bit little-endian machine, and in 32-bit WebAssembly
        // (the browser playground, spec/typed.md §6.63), where pointers
        // are written into whole words and `Value` is 32 bytes too
        // (asserted in `src/value.rs`).
        let here = cfg!(target_pointer_width = "64") && cfg!(target_endian = "little");
        let fits = target.endian == "little"
            && (target.pointer_width == "64"
                || (target.pointer_width == "32" && target.triple.starts_with("wasm32")));
        if !here || !fits {
            notes.push(format!(
                "nothing linked for {}: not a 64-bit little-endian target or WebAssembly, or not \
                 built on a 64-bit little-endian machine; the selfhost programs are made when \
                 they first run",
                target.triple
            ));
            return Ok(none(all_trees, next, notes));
        }
        let native = match target.native {
            false => None,
            true if target.debug_assertions != cfg!(debug_assertions) => {
                notes.push(
                    "no machine code linked: prom is built with debug assertions set otherwise \
                     than the build script (set `debug-assertions` alike in \
                     `[profile.*.build-override]`)"
                        .to_string(),
                );
                None
            }
            true => Some((target.triple, target.features.as_slice())),
        };
        // The browser playground's project leaves out the selfhost files
        // whose flows it never runs ([`PLAYGROUND_LEFT_OUT`]): checked again
        // without them, it must have no problems (none of its flows uses
        // them), and they add nothing to its module.
        let files: Vec<(&str, &str)> = match target.roots {
            Some(_) => sources()
                .iter()
                .filter(|(path, _)| !PLAYGROUND_LEFT_OUT.contains(path))
                .copied()
                .collect(),
            None => sources().to_vec(),
        };
        let whole = match target.roots {
            Some(_) => {
                let (p, typing) = read_sources_of(&files)?;
                let types = crate::prom_types::decode(&p, lowered_of(&typing)?)
                    .map_err(|e| format!("the playground's selfhost programs' types: {e}"))?;
                left_to_rust(&p, &types)?;
                p.shapes.set_checked(types);
                p
            }
            None => whole,
        };
        let roots = target.roots.map(|r| roots_in(&whole, r)).transpose()?;
        // A native `prom` links every flow, those of the tools written in
        // prom in parts of their own, read when first needed (spec/typed.md
        // §6.70).
        let tools: Vec<usize> = whole
            .modules
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                TOOLS
                    .iter()
                    .any(|t| m.rel.strip_prefix('/') == t.strip_suffix(".prom"))
            })
            .map(|(k, _)| k)
            .collect();
        let linking = match &roots {
            Some(roots) => crate::runtime::Linking::Roots(roots),
            None => crate::runtime::Linking::Tools(&tools),
        };
        let Some(built) = crate::runtime::build_linked(&whole, native, linking) else {
            notes.push("the selfhost programs' typed program is not one to link".into());
            return Ok(none(all_trees, next, notes));
        };
        let crate::runtime::LinkedBuilt {
            program,
            all_typed,
            native,
            no_code,
            flows: (kept, of),
            parts,
        } = built;
        if std::env::var_os("PROM_SEED_STATS").is_some() {
            notes.push(format!(
                "the typed program has {kept} of the {of} flows, {} bytes, in parts of {parts:?} \
                 flows",
                program.len()
            ));
        }
        if target.native
            && let Some(why) = no_code
        {
            notes.push(format!(
                "no machine code linked for {}: {why}",
                target.triple
            ));
        }
        let mut w = cache::bytes::Writer::default();
        w.uint(IMAGE_FORMAT);
        // The declarations, without what only the flows' bodies say, when
        // the program never needs the bodies.
        for (at, (path, _)) in files.iter().enumerate() {
            let (tree, names) = match (all_typed && path.ends_with(".prom"))
                .then(|| module_of(&whole, &files, at))
            {
                Some(Ok(m)) => (declarations(m.file, &m.ast), names(&m.ast)),
                _ => (vec![], vec![]),
            };
            for part in [tree, names] {
                w.len(part.len());
                w.buf.extend_from_slice(&part);
            }
        }
        let (section, code) = match native {
            Some((section, code, align)) => (section, Some((code, align))),
            None => (vec![], None),
        };
        // The program at a multiple of 8 from the start of the image (which
        // is at one in the binary, [`IMAGE`]): parts of it are used there.
        crate::runtime::pad_linked(&mut w, program.len(), 8);
        for part in [&program, &section] {
            w.len(part.len());
            w.buf.extend_from_slice(part);
        }
        w.bool(all_typed);
        Ok(Built {
            trees: all_trees,
            texts: write_texts(),
            image: w.buf,
            code,
            seed: next,
            files: if all_typed {
                write_files(&files)
            } else {
                vec![]
            },
            notes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `.prom` file of the selfhost project has its tree built into
    /// prom, and it is the tree the parser written in prom gives for it now
    /// (`cache::parse`).
    #[test]
    fn the_prebuilt_trees_are_the_parsers() {
        let cache = ParseCache::prebuilt(prebuilt());
        let (project, problems) = project::from_memory_cached(sources(), &cache, Path::new(""));
        assert!(problems.is_empty(), "{problems:?}");
        let files = sources()
            .iter()
            .filter(|(p, _)| p.ends_with(".prom"))
            .count();
        assert_eq!(cache.stats(), (files, 0), "a file was read again");
        for m in &project.modules {
            let text = &project.sources.get(m.file).text();
            let (tree, diags) = cache::parse(m.file, text);
            assert!(diags.is_empty());
            assert!(cache::same_tree(m.file, &tree, &m.ast), "{}", m.rel);
            // Its parts, most files have several, decoded one after the
            // other give the same tree.
            let parts = cache.prebuilt_parts(text).expect("built into prom");
            assert!(parts.len() > 1 || text.len() < 20_000, "{}", m.rel);
            let (one, _) = cache.parse(Path::new(""), m.file, text);
            assert!(cache::same_tree(m.file, &tree, &one), "{}", m.rel);
        }
        assert_eq!(cache.stats(), (2 * files, 0), "a file was read again");
    }

    /// The declarations linked into prom have no syntax errors (they are
    /// decoded when first read, so they would go unsaid, spec/typed.md
    /// §6.52), and the flows and records linked by name are those of the
    /// declarations, at their places (§6.53).
    #[test]
    fn the_declarations_linked_have_no_problems() {
        let Some(i) = linked_image() else {
            return;
        };
        for (at, bytes) in i.decls.iter().enumerate() {
            if bytes.is_empty() {
                assert!(i.names[at].is_empty() || !i.all_typed);
                continue;
            }
            let decls = crate::decls::codec::decode(bytes).expect("whole");
            let mut r = cache::bytes::Reader::new(i.names[at]);
            let mut named = vec![];
            for _ in 0..r.len().expect("a count") {
                let (k, decl, n) = (r.u8(), r.uint().map(|d| d as usize), r.str());
                named.push((
                    k.expect("a kind"),
                    decl.expect("a place"),
                    n.expect("a name"),
                ));
            }
            assert!(r.at_end());
            let want: Vec<(u8, usize, &str)> = decls
                .decls
                .iter()
                .enumerate()
                .filter_map(|(k, d)| match d {
                    crate::decls::Decl::Flow(f) => Some((DeclKind::Flow as u8, k, f.name.as_str())),
                    crate::decls::Decl::Record(r) => {
                        Some((DeclKind::Record as u8, k, r.name.as_str()))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(named, want, "{}", sources()[at].0);
        }
        let sh = selfhost();
        assert!(sh.problems.is_empty());
        for (m, kind, name) in [
            (sh.checker, DeclKind::Flow, "check_sources"),
            (sh.parser, DeclKind::Flow, "read_of"),
            (sh.parser, DeclKind::Record, "file_read"),
        ] {
            let at = sh.decl_of(m, kind, name).expect("declared");
            let same = match (&sh.project.modules[m].decls().decls[at], kind) {
                (crate::decls::Decl::Flow(f), DeclKind::Flow) => f.name == name,
                (crate::decls::Decl::Record(r), DeclKind::Record) => r.name == name,
                _ => false,
            };
            assert!(same, "{name}");
        }
    }

    /// The fixed point (spec/typed.md §6.57): the selfhost programs linked
    /// into prom, compiled from what the seed's read, read the selfhost
    /// sources as the seed's did while prom was built, byte for byte (stage
    /// 2 the same as stage 1, here on the machine code linked for the
    /// target); and that seed is one the next build reads.
    #[test]
    fn the_seed_is_a_fixed_point() {
        let built: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/selfhost.seed"));
        if built.is_empty() {
            // `prom-stage0`, which makes seeds rather than links one.
            return;
        }
        let (p, typing) = linking::read_sources().expect("the selfhost sources read");
        let lowered = linking::lowered_of(&typing).expect("lowered by lower.prom");
        let again = linking::write_seed(&p, lowered).expect("a seed");
        assert!(
            again == built,
            "stage 2 read the selfhost sources otherwise"
        );
        linking::Seed::read(built).expect("a seed the next build reads");
        // A damaged seed is refused, not read.
        let mut bad = built.to_vec();
        bad[built.len() / 2] ^= 1;
        assert!(linking::Seed::read(&bad).is_err());
        assert!(linking::Seed::read(&built[..built.len() - 1]).is_err());
    }

    /// The hash `build.rs` worked out is the hash of [`sources`].
    #[test]
    fn the_sources_hash_is_the_sources() {
        let parts: Vec<&[u8]> = sources()
            .iter()
            .flat_map(|(path, text)| [path.as_bytes(), text.as_bytes()])
            .collect();
        assert_eq!(sources_hash(), cache::hash128(&parts) as u64);
    }

    /// A text the trees were not read from has none: only the selfhost
    /// programs are read from trees built into prom, and no parser is run
    /// for another text (spec/typed.md §6.60).
    #[test]
    #[should_panic(expected = "a text without a tree built into prom")]
    fn another_text_has_no_tree() {
        let cache = ParseCache::prebuilt(prebuilt());
        let _ = cache.parse(Path::new(""), FileId(3), "flow main\n  finish 1\n");
    }

    /// The selfhost project with every tree is lowered with the types and
    /// TIR built into prom with its trees: what `lower.prom` gives for the
    /// project now, byte for byte, whose types are the prom checker's
    /// (spec/typed.md §6.60, §6.96).
    #[test]
    fn the_prebuilt_types_are_lower_prom_s() {
        let built = prebuilt_lowered(prebuilt()).expect("the types built into prom");
        let p = whole();
        let typing = typing_of(p).expect("the checker's types");
        let now = crate::prom_types::prom_bytes(p, &typing).expect("lower.prom runs");
        assert!(
            built == now.as_slice(),
            "lower.prom lowers the selfhost programs otherwise now"
        );
        let types = crate::prom_types::decode(p, built).expect("lower.prom's bytes");
        let rust = crate::prom_types::types(p, &typing).expect("types for the trees");
        if let Err(d) = crate::prom_types::same_types(p, &rust, &types) {
            panic!("{d}");
        }
    }

    /// Lowering's types worked out by `lower.prom` (spec/typed.md §6.82)
    /// for the selfhost project, `lower.prom` included, are Rust's; a type
    /// changed is found and said where it is; bytes cut short or changed
    /// are refused, never read into a panic.
    #[test]
    fn lowering_s_types_from_prom_are_rusts() {
        let p = whole();
        let typing = typing_of(p).expect("the checker's types");
        let rust = crate::prom_types::types(p, &typing).expect("types for the trees");
        let bytes = crate::prom_types::prom_bytes(p, &typing).expect("lower.prom runs");
        let mut prom = crate::prom_types::decode(p, &bytes).expect("lower.prom's bytes");
        if let Err(d) = crate::prom_types::same_types(p, &rust, &prom) {
            panic!("{d}");
        }
        // The first value typed `integer` typed `text` instead.
        let int = prom.find(&crate::types::Type::Integer).expect("integer");
        let text = prom.find(&crate::types::Type::Text).expect("text");
        let (flow, e) = p
            .modules
            .iter()
            .flat_map(|m| &m.ast.decls)
            .filter_map(|d| match d {
                crate::ast::Decl::Flow(f) => Some(f),
                _ => None,
            })
            .find_map(|f| {
                let mut found = None;
                crate::runtime::tir::walk_stmts(&f.body, &mut |_| {}, &mut |e| {
                    if found.is_none() && prom.expr(e) == Some(int) {
                        found = Some(e);
                    }
                });
                found.map(|e| (f.name.name.clone(), e))
            })
            .expect("a value typed integer");
        prom.set_expr(e, text);
        let d = crate::prom_types::same_types(p, &rust, &prom).expect_err("a difference");
        assert!(d.contains(&format!("`{flow}`")), "{d}");
        for cut in [0, 1, bytes.len() / 3, bytes.len() / 2, bytes.len() - 1] {
            assert!(
                crate::prom_types::decode(p, &bytes[..cut]).is_err(),
                "{cut}"
            );
        }
        let mut more = bytes.clone();
        more.push(0);
        assert!(crate::prom_types::decode(p, &more).is_err());
        for at in (0..bytes.len()).step_by(bytes.len() / 97 + 1) {
            let mut changed = bytes.clone();
            changed[at] ^= 0x5a;
            // Read or refused: never a panic.
            let _ = crate::prom_types::decode(p, &changed);
        }
    }
}
