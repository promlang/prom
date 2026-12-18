//! Timings of the prom lexer, parser and checker (`selfhost/lexer.prom`,
//! `selfhost/parser.prom`, `selfhost/checker.prom`) running on the
//! interpreter. Ignored by default; run it in a release build:
//!
//! ```sh
//! cargo test --release --test selfhost_bench -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Each input is read a few times and the best time is printed (processor
//! time, where the platform gives it). The token count is checked against
//! the Rust lexer, so a faster but wrong interpreter does not go unnoticed.
//!
//! They run on the default engine (typed native code where it is built in);
//! `PROM_ENGINE` picks another (`vm`, `vm-dyn`, `native-dyn`, `tree`). On
//! the native engines flows are compiled before the best time is taken, so
//! it leaves compiling out; each test then prints how long compiling took.
//! `PROM_BENCH_NATIVE_CACHE=<folder>` keeps the compiled code in the cache of
//! native code under that folder, so a second run loads it instead.

use prom::lexer;
use prom::project::{self, Project};
use prom::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use prom::span::FileId;
use prom::value::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

mod common;
use common::TempDir;

struct NoAi;

impl Ai for NoAi {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        panic!("the prom lexer asked the AI ({})", req.key.step)
    }
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn load_lexer() -> Project {
    let (p, diags) = project::load(&root().join("selfhost/lexer.prom"));
    assert!(diags.is_empty(), "{diags:?}");
    p
}

fn prom_token_count(p: &Project, src: &str) -> usize {
    let mut rt = Runtime::new(p, &NoAi);
    let m = p.entry.expect("the lexer is the entry module");
    let flow = rt.flow(m, "tokens_of").expect("flow tokens_of");
    let inputs = HashMap::from([("source".to_string(), Value::from(src))]);
    match rt.run(m, flow, inputs) {
        Ok(Value::List(items)) => items.len(),
        other => panic!("tokens_of failed: {other:?}"),
    }
}

/// A file of a few very long lines: names, numbers, symbols, brackets and
/// long text literals with escapes, all on one line each.
fn long_lines() -> String {
    let mut out = String::new();
    for line in 0..4 {
        out.push_str(&format!("set value_{line} to ["));
        for i in 0..600 {
            out.push_str(&format!(
                "{{ name: \"item {i} with a longer text \\\"quoted\\\" and \\u{{e9}}\", size: {i}_000.5 }}, total_{i} * 2 >= 3, "
            ));
        }
        out.push_str("0]\n");
        out.push_str("set long_text to \"");
        for i in 0..2000 {
            out.push_str(&format!("word{i} "));
        }
        out.push_str("\"\n");
    }
    out
}

fn best_of(runs: usize, mut f: impl FnMut() -> usize) -> (Duration, usize) {
    let mut best = Duration::MAX;
    let mut count = 0;
    for _ in 0..runs {
        let started = Clock::now();
        count = f();
        best = best.min(started.elapsed());
    }
    (best, count)
}

/// The processor time this process has used, where the platform tells it
/// (on a busy machine it varies far less than the time on the wall), and
/// the time on the wall otherwise.
struct Clock {
    wall: Instant,
    cpu: Option<Duration>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn cpu_time() -> Option<Duration> {
    #[repr(C)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }
    unsafe extern "C" {
        fn clock_gettime(clock: i32, tp: *mut Timespec) -> i32;
    }
    #[cfg(target_os = "macos")]
    const CLOCK_PROCESS_CPUTIME_ID: i32 = 12;
    #[cfg(target_os = "linux")]
    const CLOCK_PROCESS_CPUTIME_ID: i32 = 2;
    let mut t = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `t` is a valid `struct timespec` for the call to fill in.
    let ok = unsafe { clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &mut t) } == 0;
    ok.then(|| Duration::new(t.tv_sec as u64, t.tv_nsec as u32))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn cpu_time() -> Option<Duration> {
    None
}

impl Clock {
    fn now() -> Clock {
        Clock {
            wall: Instant::now(),
            cpu: cpu_time(),
        }
    }

    fn elapsed(&self) -> Duration {
        match (self.cpu, cpu_time()) {
            (Some(a), Some(b)) => b.saturating_sub(a),
            _ => self.wall.elapsed(),
        }
    }
}

#[test]
#[ignore = "a benchmark; run it with --release -- --ignored --nocapture"]
fn lexer_timings() {
    native_cache();
    let lexer = load_lexer();
    let own = std::fs::read_to_string(root().join("selfhost/lexer.prom")).unwrap();
    let inputs = [
        ("selfhost/lexer.prom", own.clone()),
        ("selfhost/lexer.prom x16", own.repeat(16)),
        ("long lines", long_lines()),
    ];
    for (name, src) in &inputs {
        let (want, _) = lexer::lex(FileId(0), src);
        let (time, got) = best_of(3, || prom_token_count(&lexer, src));
        assert_eq!(got, want.len(), "{name}: token count differs");
        eprintln!(
            "{:>9.3} s  {:>6} tokens  {:>8} bytes  {name}",
            time.as_secs_f64(),
            got,
            src.len()
        );
    }
}

/// The prom parser (`selfhost/parser.prom`) reading itself, lexing included,
/// and a flow that is given the same long list of tokens again and again: a
/// value that already has the input's type is not checked again.
#[test]
#[ignore = "a benchmark; run it with --release -- --ignored --nocapture"]
fn parser_timings() {
    native_cache();
    let (p, diags) = project::load(&root().join("selfhost/parser.prom"));
    assert!(diags.is_empty(), "{diags:?}");
    let own = std::fs::read_to_string(root().join("selfhost/parser.prom")).unwrap();
    let m = p.entry.expect("the parser is the entry module");
    let (time, declarations) = best_of(3, || {
        let mut rt = Runtime::new(&p, &NoAi);
        let flow = rt.flow(m, "tree_of").expect("flow tree_of");
        let inputs = HashMap::from([("source".to_string(), Value::from(own.as_str()))]);
        match rt.run(m, flow, inputs) {
            Ok(Value::Record(file)) => match &file["declarations"] {
                Value::List(d) => d.len(),
                other => panic!("declarations: {other:?}"),
            },
            other => panic!("tree_of failed: {other:?}"),
        }
    });
    eprintln!(
        "{:>9.3} s  {:>6} declarations  {:>8} bytes  selfhost/parser.prom parsing itself",
        time.as_secs_f64(),
        declarations,
        own.len()
    );

    // 1,000 runs of a flow given the 3,200 tokens of lexer.prom.
    let dir = TempDir::new("prom-bench");
    std::fs::copy(root().join("selfhost/lexer.prom"), dir.join("lexer.prom")).unwrap();
    std::fs::write(dir.join("prom.toml"), "").unwrap();
    std::fs::write(
        dir.join("passing.prom"),
        "flow pass_around source as text, gives integer:\n    set tokens to run lexer.tokens_of\n    set total to 0\n    for each i from 1 to 1000:\n        set size_of to run size_of with tokens: tokens\n        set total to total + size_of\n    finish with total\n\nflow size_of tokens as list of lexer.token, gives integer:\n    finish with count of tokens\n",
    )
    .unwrap();
    let (p, diags) = project::load(&dir.join("passing.prom"));
    assert!(diags.is_empty(), "{diags:?}");
    let lexer_src = std::fs::read_to_string(root().join("selfhost/lexer.prom")).unwrap();
    let m = p.entry.expect("passing.prom is the entry module");
    let (time, total) = best_of(3, || {
        let mut rt = Runtime::new(&p, &NoAi);
        let flow = rt.flow(m, "pass_around").expect("flow pass_around");
        let inputs = HashMap::from([("source".to_string(), Value::from(lexer_src.as_str()))]);
        match rt.run(m, flow, inputs) {
            Ok(Value::Int(n)) => n as usize,
            other => panic!("pass_around failed: {other:?}"),
        }
    });
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!(
        "{:>9.3} s  {:>6} tokens  1,000 runs of a flow given the tokens of lexer.prom",
        time.as_secs_f64(),
        total / 1000
    );
}

fn record(fields: Vec<(&str, Value)>) -> Value {
    Value::record(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<std::collections::BTreeMap<_, _>>(),
    )
}

/// A path relative to `root`, with `/` between its parts.
fn relative(root: &std::path::Path, path: &std::path::Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn all_files(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<Value>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            all_files(root, &path, out);
        } else {
            out.push(Value::text(relative(root, &path)));
        }
    }
}

/// Runs `flow` of module `m` with `inputs` on a fresh runtime.
fn run_flow(p: &Project, m: usize, flow: &str, inputs: Vec<(&str, Value)>) -> Value {
    let mut rt = Runtime::new(p, &NoAi);
    let f = rt.flow(m, flow).unwrap_or_else(|| panic!("no flow {flow}"));
    let inputs = inputs
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect::<HashMap<_, _>>();
    rt.run(m, f, inputs)
        .unwrap_or_else(|h| panic!("{flow} failed: {h:?}"))
}

/// The prom lexer, parser and checker on the selfhost project, as
/// `tests/selfhost_checker.rs` runs them, and the prom lexer and parser
/// alone on `selfhost/parser.prom`, in processor time.
///
/// `PROM_BENCH_RUNS` sets how many times each is run (the best time is
/// printed), and `PROM_BENCH_ONLY=check` leaves out the lexer and the
/// parser alone, so a profiler can be pointed at a long run of the checker
/// (with `PROM_BENCH_READ_ONCE=1`, the files are not read again for each
/// run).
#[test]
#[ignore = "a benchmark; run it with --release -- --ignored --nocapture"]
fn checker_timings() {
    native_cache();
    let runs: usize = std::env::var("PROM_BENCH_RUNS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);
    let only_check = std::env::var("PROM_BENCH_ONLY").is_ok_and(|s| s == "check");
    let (p, diags) = project::load(&root().join("selfhost"));
    assert!(diags.is_empty(), "{diags:?}");
    let at = |rel: &str| p.modules.iter().position(|m| m.rel == rel).unwrap();
    let (lexer_m, parser_m, checker_m) = (at("/lexer"), at("/parser"), at("/checker"));
    let source = |src: &str| vec![("source", Value::text(src))];

    if !only_check {
        // The lexer, and the lexer and parser, alone on parser.prom.
        let parser_src = std::fs::read_to_string(root().join("selfhost/parser.prom")).unwrap();
        let (time, tokens) = best_of(runs, || {
            match run_flow(&p, lexer_m, "tokens_of", source(&parser_src)) {
                Value::List(items) => items.len(),
                other => panic!("tokens_of: {other:?}"),
            }
        });
        let (want, _) = lexer::lex(FileId(0), &parser_src);
        assert_eq!(tokens, want.len(), "token count differs");
        eprintln!(
            "{:>9.3} s  lexer on selfhost/parser.prom ({tokens} tokens)",
            time.as_secs_f64()
        );
        let (time, decls) = best_of(runs, || {
            match run_flow(&p, parser_m, "tree_of", source(&parser_src)) {
                Value::Record(file) => match &file["declarations"] {
                    Value::List(d) => d.len(),
                    other => panic!("declarations: {other:?}"),
                },
                other => panic!("tree_of: {other:?}"),
            }
        });
        eprintln!(
            "{:>9.3} s  lexer + parser on selfhost/parser.prom ({decls} declarations)",
            time.as_secs_f64()
        );
    }

    // The lexer and the parser on every module of the selfhost project.
    let read_all = || {
        let mut modules = vec![];
        for m in &p.modules {
            let src = &p.sources.get(m.file).text;
            let Value::Record(read) = run_flow(&p, parser_m, "read_of", source(src)) else {
                panic!("read_of gives a record");
            };
            modules.push(record(vec![
                ("name", Value::text(m.rel.as_str())),
                ("short", Value::text(m.short.as_str())),
                ("file", Value::text(relative(&p.root, &m.path))),
                ("source", Value::text(src.as_ref())),
                ("tree", read["tree"].clone()),
                ("tokens", read["tokens"].clone()),
                ("problems", read["problems"].clone()),
            ]));
        }
        modules
    };
    if !only_check {
        let (time, _) = best_of(runs, || read_all().len());
        eprintln!(
            "{:>9.3} s  lexer + parser on the {} modules of selfhost/",
            time.as_secs_f64(),
            p.modules.len()
        );
    }

    // The checker on all of them, given what the lexer and the parser gave
    // afresh each time: values given to flows remember the types they were
    // checked against, and a real `prom check` reads the files once.
    let input = |modules: Vec<Value>| {
        let mut files = vec![];
        all_files(&p.root, &p.root, &mut files);
        let entry = match p.entry {
            Some(i) => Value::text(p.modules[i].rel.as_str()),
            None => Value::Missing,
        };
        record(vec![
            ("shown_root", Value::text(".")),
            // The project loads clean: no problems found before checking.
            ("earlier", Value::list(vec![])),
            ("root", Value::text(p.root.display().to_string())),
            ("has_config", Value::Bool(p.has_config)),
            ("entry", entry),
            ("modules", Value::list(modules)),
            ("documents", Value::list(vec![])),
            ("files", Value::list(files)),
            ("models", Value::list(vec![])),
        ])
    };
    let mut time = Duration::MAX;
    let mut found = 0;
    // `PROM_BENCH_READ_ONCE=1`: the files are read once and the checker is
    // given the same values every time, so that a profiler sees the checker
    // alone.
    let once = std::env::var("PROM_BENCH_READ_ONCE")
        .is_ok_and(|s| s == "1")
        .then(&read_all);
    for _ in 0..runs {
        let project = input(once.clone().unwrap_or_else(&read_all));
        let started = Clock::now();
        found = match run_flow(&p, checker_m, "check", vec![("project", project)]) {
            Value::Record(report) => match &report["diagnostics"] {
                Value::List(d) => d.len(),
                other => panic!("diagnostics: {other:?}"),
            },
            other => panic!("check: {other:?}"),
        };
        time = time.min(started.elapsed());
    }
    assert_eq!(found, 0, "the selfhost project checks clean");
    let lines: usize = p
        .modules
        .iter()
        .map(|m| p.sources.get(m.file).text.lines().count())
        .sum();
    eprintln!(
        "{:>9.3} s  checker on selfhost/ ({lines} lines)",
        time.as_secs_f64()
    );
    compiling();
}

/// What `prom check --selfhost` spends in each step on a project: the prom
/// lexer (`lexer.lexed_of`), the prom parser (`parser.read_of`, which lexes
/// too, less the lexer's time), and the prom checker (`checker.check`), in
/// processor time, each the best of `PROM_BENCH_RUNS` runs (5 by default).
/// It is run on `selfhost/` and on every example of `examples/` (summed),
/// through the same code as `prom check --selfhost --no-cache`
/// (`prom::selfhost::Session`): `in-process` is the three in one session.
/// The last column is the whole command, run as a process (time on the
/// wall, best run), loading the project included. Each is followed by the
/// same steps with the Rust front end ([`rust_phase_times`]), which
/// scripts/bench.py reads too.
///
/// ```sh
/// cargo test --release --test selfhost_bench phases -- --ignored --nocapture
/// ```
#[test]
#[ignore = "a benchmark; run it with --release -- --ignored --nocapture"]
fn phases() {
    native_cache();
    let runs: usize = std::env::var("PROM_BENCH_RUNS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);
    let mut examples: Vec<PathBuf> = std::fs::read_dir(root().join("examples"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    examples.sort();
    eprintln!(
        "{:>10} {:>10} {:>10} {:>10} {:>10}  project",
        "lexer", "parser", "checker", "in-process", "command"
    );
    for (name, targets) in [
        ("selfhost/", vec![root().join("selfhost")]),
        ("examples/", examples),
    ] {
        for (front, times) in [
            (
                "",
                phase_times as fn(&std::path::Path, usize) -> [Duration; 5],
            ),
            (", Rust front end", rust_phase_times),
        ] {
            let mut sum = [Duration::ZERO; 5];
            for target in &targets {
                for (i, t) in times(target, runs).into_iter().enumerate() {
                    sum[i] += t;
                }
            }
            let [lex, read, check, whole, command] = sum;
            let ms = |d: Duration| format!("{:.1} ms", d.as_secs_f64() * 1000.0);
            eprintln!(
                "{:>10} {:>10} {:>10} {:>10} {:>10}  {name} ({} project{}{front})",
                ms(lex),
                ms(read.saturating_sub(lex)),
                ms(check),
                ms(whole),
                ms(command),
                targets.len(),
                if targets.len() == 1 { "" } else { "s" }
            );
        }
    }
}

/// The same steps as [`phase_times`] with the Rust front end, which the
/// prom one is measured against (scripts/bench.py): `lexer::lex`, then
/// `parser::parse` (lexing included, as `read_of`), `check::check` of the
/// loaded project, loading and checking in one go, and `prom check
/// --no-cache` as a process.
fn rust_phase_times(target: &std::path::Path, runs: usize) -> [Duration; 5] {
    let (p, _, _) = project::load_apart_cached(target, &prom::cache::ParseCache::off());
    let sources: Vec<String> = p
        .modules
        .iter()
        .map(|m| p.sources.get(m.file).text.to_string())
        .collect();
    let best = |f: &mut dyn FnMut() -> Duration| (0..runs).map(|_| f()).min().unwrap();
    let lex = best(&mut || {
        let started = Clock::now();
        for src in &sources {
            std::hint::black_box(lexer::lex(FileId(0), src));
        }
        started.elapsed()
    });
    let read = best(&mut || {
        let started = Clock::now();
        for src in &sources {
            let (tokens, _) = lexer::lex(FileId(0), src);
            std::hint::black_box(prom::parser::parse(tokens));
        }
        started.elapsed()
    });
    let check = best(&mut || {
        let started = Clock::now();
        std::hint::black_box(prom::check::check(&p));
        started.elapsed()
    });
    let whole = best(&mut || {
        let started = Clock::now();
        let (p, _, _) = project::load_apart_cached(target, &prom::cache::ParseCache::off());
        std::hint::black_box(prom::check::check(&p));
        started.elapsed()
    });
    let command = best(&mut || {
        let started = Instant::now();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_prom"))
            .args(["check", "--no-cache"])
            .arg(target)
            .output()
            .expect("prom runs");
        let elapsed = started.elapsed();
        assert!(out.status.success(), "prom check failed: {out:?}");
        elapsed
    });
    [lex, read, check, whole, command]
}

/// For one project: the best times of the lexer, of the lexer and parser,
/// of the checker, of the three in one session, and of the whole command.
fn phase_times(target: &std::path::Path, runs: usize) -> [Duration; 5] {
    use prom::selfhost::{Session, selfhost};
    let (p, earlier, _) = project::load_apart_cached(target, &prom::cache::ParseCache::off());
    let sh = selfhost();
    let sources: Vec<String> = p
        .modules
        .iter()
        .map(|m| p.sources.get(m.file).text.to_string())
        .collect();
    let best = |f: &mut dyn FnMut() -> Duration| (0..runs).map(|_| f()).min().unwrap();
    let lex = best(&mut || {
        let session = Session::new();
        let started = Clock::now();
        for src in &sources {
            let source = vec![("source", Value::text(src.as_str()))];
            session.run(sh.lexer, "lexed_of", source).expect("lexed_of");
        }
        started.elapsed()
    });
    let read = best(&mut || {
        let mut session = Session::new();
        let started = Clock::now();
        for src in &sources {
            session.read(src).expect("read_of");
        }
        started.elapsed()
    });
    let check = best(&mut || {
        let mut session = Session::new();
        for src in &sources {
            session.read(src).expect("read_of");
        }
        let started = Clock::now();
        session.check(&p, &earlier, ".").expect("check");
        started.elapsed()
    });
    let whole = best(&mut || {
        let started = Clock::now();
        Session::once().check(&p, &earlier, ".").expect("check");
        started.elapsed()
    });
    let command = best(&mut || {
        let started = Instant::now();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_prom"))
            .args(["check", "--selfhost", "--no-cache"])
            .arg(target)
            .output()
            .expect("prom runs");
        let elapsed = started.elapsed();
        assert!(
            out.status.success(),
            "prom check --selfhost failed: {out:?}"
        );
        elapsed
    });
    [lex, read, check, whole, command]
}

/// With `PROM_BENCH_NATIVE_CACHE=<folder>`, the native engine keeps compiled
/// code in `<folder>/.prom-cache/native/` and loads it from there on the
/// next run.
fn native_cache() {
    if let Some(dir) = std::env::var_os("PROM_BENCH_NATIVE_CACHE") {
        prom::runtime::set_native_cache(Some(std::path::Path::new(&dir)));
    }
}

/// How long the native engine took to compile (or to load from the cache),
/// so far, when it runs.
fn compiling() {
    if prom::runtime::Engine::default_engine().is_native() {
        let s = prom::runtime::native_stats();
        eprintln!(
            "{:>9.3} s  compiling {} flows to native code ({} from the cache; so far in this process)",
            s.compile_time.as_secs_f64(),
            s.native_flows,
            s.cached_flows
        );
    }
}

/// The check of `PROM_BENCH_TARGET` (`selfhost/` by default) run
/// `PROM_BENCH_RUNS` times in one process (`Session::once`, as `prom check
/// --selfhost --no-cache`), for a sampling profiler; with
/// `PROM_BENCH_READ=1`, only the lexer and parser (`read_of` of each file);
/// with `PROM_BENCH_LEX=1`, only the lexer (`lexed_of` of each file);
/// with `PROM_BENCH_CHECK=1`, only the checker, as the `phases` test times
/// it (each file read first in a [`Session::new`], then its `check`, the
/// only part timed). `PROM_PERF_MAP=1` names the flows' machine code for the profiler (and
/// `PROM_NATIVE_DUMP=<folder>` writes it out, for a disassembler).
///
/// ```sh
/// PROM_PERF_MAP=1 samply record target/release/deps/selfhost_bench-<hash> loop_check --ignored
/// ```
#[test]
#[ignore = "a benchmark; run it with --release -- --ignored --nocapture"]
fn loop_check() {
    use prom::selfhost::{Session, selfhost};
    native_cache();
    let runs: usize = std::env::var("PROM_BENCH_RUNS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(200);
    let target = std::env::var_os("PROM_BENCH_TARGET")
        .map_or_else(|| root().join("selfhost"), PathBuf::from);
    let (p, earlier, _) = project::load_apart_cached(&target, &prom::cache::ParseCache::off());
    let sh = selfhost();
    let sources: Vec<String> = p
        .modules
        .iter()
        .map(|m| p.sources.get(m.file).text.to_string())
        .collect();
    let only_read = std::env::var_os("PROM_BENCH_READ").is_some();
    let only_lex = std::env::var_os("PROM_BENCH_LEX").is_some();
    let only_check = std::env::var_os("PROM_BENCH_CHECK").is_some();
    let mut best = Duration::MAX;
    for _ in 0..runs {
        if only_check {
            let mut session = Session::new();
            for src in &sources {
                session.read(src).expect("read_of");
            }
            let started = Instant::now();
            session.check(&p, &earlier, ".").expect("check");
            best = best.min(started.elapsed());
            continue;
        }
        let started = Instant::now();
        if only_lex {
            let session = Session::new();
            for src in &sources {
                let source = vec![("source", Value::text(src.as_str()))];
                session.run(sh.lexer, "lexed_of", source).expect("lexed_of");
            }
        } else if only_read {
            let session = Session::new();
            for src in &sources {
                let source = vec![("source", Value::text(src.as_str()))];
                session.run(sh.parser, "read_of", source).expect("read_of");
            }
        } else {
            Session::once().check(&p, &earlier, ".").expect("check");
        }
        best = best.min(started.elapsed());
    }
    eprintln!("best of {runs}: {:.2} ms", best.as_secs_f64() * 1000.0);
}
