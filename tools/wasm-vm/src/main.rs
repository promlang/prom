//! Runs prom programs on one engine and prints what they give, one line
//! each, so that the output of a WebAssembly build (`wasm32-wasip1`, run by
//! `scripts/wasm-vm.sh` with Node's WASI) can be compared with that of a
//! native build, line by line. The browser playground runs the typed VM in
//! 32-bit WebAssembly: a value laid out for 64-bit pointers somewhere shows
//! up here as a line that differs (PROM-143).
//!
//! ```text
//! prom-wasm-vm [--engine vm] tests <file or folder>...
//! prom-wasm-vm [--engine vm] run (<file> <flow> <inputs as JSON>)...
//! prom-wasm-vm [--engine vm] selfhost <selfhost folder> <file>...
//! ```
//!
//! - `tests`: the offline tests of each project, as `prom test --offline`
//!   (a folder of modules once, however many of its files are named).
//! - `run`: each flow, with the inputs given; prints what it gives.
//! - `selfhost`: the selfhost lexer and parser (`selfhost/`, loaded as any
//!   other project) over each file: a large program that uses every kind of
//!   value. Prints a hash of what they give (`--full` prints it all).

use prom::project::{self, Project};
use prom::runtime::{Ai, Answer, AskRequest, Engine, Halt, Runtime};
use prom::testing::{self, Outcome};
use prom::value::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Says on stderr what runs next, so that when a run dies (a crash of
/// the WebAssembly host) the last line says where (`scripts/wasm-vm.sh`
/// shows it).
fn step(what: std::fmt::Arguments) {
    eprintln!("running: {what}");
}

struct NoAi;

impl Ai for NoAi {
    fn ask(&self, _: &AskRequest) -> Result<Answer, Halt> {
        Err(Halt::NeedsAi("no AI here".into()))
    }
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut engine = Engine::Vm;
    let mut full = false;
    loop {
        match args.first().map(String::as_str) {
            Some("--engine") if args.len() > 1 => {
                let Some(e) = Engine::named(&args[1]) else {
                    eprintln!(
                        "unknown engine {}: the engines are {}",
                        args[1],
                        Engine::NAMES
                    );
                    return ExitCode::from(2);
                };
                engine = e;
                args.drain(..2);
            }
            Some("--full") => {
                full = true;
                args.remove(0);
            }
            _ => break,
        }
    }
    Engine::set_default(engine);
    let ok = match args.first().map(String::as_str) {
        // Every one runs, whether those before it failed or not.
        Some("tests") => {
            let mut seen = HashSet::new();
            let failed = args[1..]
                .iter()
                .filter(|p| !tests(Path::new(p), &mut seen))
                .count();
            failed == 0
        }
        Some("run") if args.len() > 1 && (args.len() - 1).is_multiple_of(3) => {
            let failed = args[1..]
                .chunks(3)
                .filter(|r| !run(&r[0], &r[1], &r[2]))
                .count();
            failed == 0
        }
        Some("selfhost") if args.len() >= 2 => selfhost(&args[1], &args[2..], full),
        _ => {
            eprintln!("usage: prom-wasm-vm [--engine E] [--full] tests|run|selfhost ...");
            return ExitCode::from(2);
        }
    };
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// The project at `path`, read and checked by the front end written in
/// prom, as `prom` and the playground read it; `None` when it has errors.
/// Natively it is loaded from disk; in WebAssembly (one thread, as in the
/// playground, spec/typed.md §6.59), its files are read into memory and
/// checked as the playground checks them ([`prom::selfhost::load_memory`]).
fn load(path: &Path) -> Option<Project> {
    load_leaving(path, &[])
}

/// [`load`], the files of the project named in `left_out` left out in
/// WebAssembly, as the playground leaves them out of its project
/// (`selfhost/`: the tools it never runs, among them `store.prom`, which
/// writes files and which the playground's check refuses, E0421).
fn load_leaving(path: &Path, left_out: &[&str]) -> Option<Project> {
    #[cfg(not(target_arch = "wasm32"))]
    let (p, doc) = {
        let _ = left_out;
        prom::selfhost::load_cached(path, |_| ".".to_string(), false)
    };
    #[cfg(target_arch = "wasm32")]
    let (p, doc) = {
        let (root, files) = project_files(path);
        let mut files: Vec<(&str, &str)> = files
            .iter()
            .filter(|(n, _)| !left_out.contains(&n.as_str()))
            .map(|(n, t)| (n.as_str(), t.as_str()))
            .collect();
        // The file given is the entry, first, as the playground gives its
        // own: what is reported on and run is what `prom` gives for it.
        if let Ok(rel) = path.strip_prefix(&root)
            && let Some(k) = files.iter().position(|(n, _)| Path::new(n) == rel)
        {
            let entry = files.remove(k);
            files.insert(0, entry);
        }
        prom::selfhost::load_memory(&files)
    };
    let doc = match doc {
        Ok(doc) => doc,
        Err(e) => {
            println!("{}: the front end failed: {e}", path.display());
            return None;
        }
    };
    let errors = doc["errors"].as_u64().unwrap_or(0);
    if errors == 0 {
        return Some(p);
    }
    // Which problems are shown depends on how the files were given (from
    // disk, or in memory as the playground gives them, its entry first):
    // only that there are some is compared.
    println!("{}: has errors", path.display());
    None
}

/// The folder of the project at `path` and its files, as `prom` finds
/// them (`project::load`): the nearest folder up with a `prom.toml`, else
/// the folder (with its subfolders) or the file's folder (without them);
/// its `.prom`, `.md` and `.txt` files and `prom.toml`, named from the
/// project's folder, with `/`.
fn project_files(path: &Path) -> (PathBuf, Vec<(String, String)>) {
    let start = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent().unwrap_or(Path::new(".")).to_path_buf()
    };
    let config = start
        .ancestors()
        .find(|d| d.join(project::CONFIG_FILE).is_file())
        .map(Path::to_path_buf);
    let recursive = config.is_some() || path.is_dir();
    let root = config.unwrap_or(start);
    // `[scan] exclude` of `prom.toml`: folders left out.
    let exclude: Vec<PathBuf> = std::fs::read_to_string(root.join(project::CONFIG_FILE))
        .ok()
        .and_then(|t| t.parse::<toml::Table>().ok())
        .and_then(|t| t.get("scan")?.get("exclude")?.as_array().cloned())
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_str().map(PathBuf::from))
        .collect();
    let mut found = vec![];
    collect(&root, &root, recursive, &exclude, &mut found);
    found.sort();
    (root, found)
}

fn collect(
    root: &Path,
    dir: &Path,
    recursive: bool,
    exclude: &[PathBuf],
    out: &mut Vec<(String, String)>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let rel = path.strip_prefix(root).unwrap_or(&path);
        if name.starts_with('.') || exclude.iter().any(|e| rel.starts_with(e)) {
            continue;
        }
        if path.is_dir() {
            if recursive {
                collect(root, &path, recursive, exclude, out);
            }
            continue;
        }
        let wanted = name == project::CONFIG_FILE
            || matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("prom" | "md" | "txt")
            );
        if let (true, Ok(text)) = (wanted, std::fs::read_to_string(&path)) {
            let rel = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel, text));
        }
    }
}

/// The offline tests of the project at `path`, unless a project of the
/// same folder ran them already (`seen`: a file of a folder of modules
/// loads the whole folder, and runs the tests of every module when it
/// lowers them all; when other files of the folder have errors it runs
/// only its own and those of the modules it uses, spec/typed.md §6.64, and
/// each file of the folder is run).
fn tests(path: &Path, seen: &mut HashSet<std::path::PathBuf>) -> bool {
    step(format_args!("the tests of {}", path.display()));
    let root = project_files(path).0;
    if seen.contains(&root) {
        return true;
    }
    let Some(p) = load(path) else { return false };
    if p.lowers.is_none() {
        seen.insert(root);
    }
    for r in testing::run_tests(&p, None) {
        let outcome = match &r.outcome {
            Outcome::Pass => "pass".to_string(),
            Outcome::Fail(why) => format!("FAIL {why}"),
            Outcome::Skipped(why) => format!("skip {why}"),
        };
        println!("{} {} {}: {outcome}", path.display(), r.module, r.name);
    }
    true
}

fn run(file: &str, flow: &str, inputs: &str) -> bool {
    step(format_args!("{file} {flow} {inputs}"));
    let Some(p) = load(Path::new(file)) else {
        return false;
    };
    let given: HashMap<String, Value> = match serde_json::from_str(inputs) {
        Ok(serde_json::Value::Object(m)) => m
            .iter()
            .map(|(k, v)| (k.clone(), Value::from_json(v)))
            .collect(),
        _ => {
            eprintln!("the inputs are not a JSON object: {inputs}");
            return false;
        }
    };
    // The module of the file: a file of a folder of modules loads them all.
    let name = Path::new(file).file_name();
    let m = p
        .modules
        .iter()
        .position(|m| m.path.file_name() == name)
        .unwrap_or(0);
    let ai = NoAi;
    let mut rt = Runtime::new(&p, &ai);
    let Some(f) = rt.flow(m, flow) else {
        eprintln!("{file} has no flow {flow}");
        return false;
    };
    match rt.run(m, f, given) {
        Ok(v) => println!("{file} {flow}: {}", v.to_json()),
        Err(h) => println!("{file} {flow}: halted {h:?}"),
    }
    true
}

/// FNV-1a, 64 bits: the same on every target.
fn hash(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn selfhost(dir: &str, files: &[String], full: bool) -> bool {
    step(format_args!("the project {dir}, read and checked"));
    let Some(p) = load_leaving(Path::new(dir), prom::selfhost::linking::PLAYGROUND_LEFT_OUT) else {
        return false;
    };
    let module = |name: &str| p.modules.iter().position(|m| m.short == name);
    let (Some(lexer), Some(parser)) = (module("lexer"), module("parser")) else {
        eprintln!("{dir} has no lexer and parser modules");
        return false;
    };
    let ai = NoAi;
    for file in files {
        let source = match std::fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                println!("{file}: cannot read: {e}");
                continue;
            }
        };
        for (m, flow) in [(lexer, "lexed_of"), (parser, "read_of")] {
            step(format_args!("{file} {flow}"));
            let mut rt = Runtime::new(&p, &ai);
            let Some(f) = rt.flow(m, flow) else {
                eprintln!("{dir} has no flow {flow}");
                return false;
            };
            let given = HashMap::from([("source".to_string(), Value::text(source.as_str()))]);
            let out = match rt.run(m, f, given) {
                Ok(v) => v.to_json().to_string(),
                Err(h) => format!("halted {h:?}"),
            };
            if full {
                println!("{file} {flow}: {out}");
            } else {
                println!("{file} {flow}: {} bytes, {:016x}", out.len(), hash(&out));
            }
        }
    }
    true
}
