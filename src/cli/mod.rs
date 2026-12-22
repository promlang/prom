//! The `prom` command line: each command, and the run of a flow that an
//! executable made by `prom build` shares ([`built`]). The `prom` binary
//! (`src/main.rs`) only calls [`main`].

use crate::ast_dump;
use crate::cache::ParseCache;
use crate::cache::answers::{self, AnswerCache};
use crate::check::FlowSummary;
use crate::check_json;
use crate::diag::{self, Diagnostic, Severity, Style};
use crate::estimate::{self, AskEstimate, Prices};
use crate::project::Project;
use crate::provider::Providers;
use crate::runtime::{Ai, Halt, Runtime};
use crate::span::{FileId, SourceMap};
use crate::testing::{self, Outcome};
use crate::tokens;
use crate::value::Value;
use std::collections::HashMap;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

mod build;
pub mod built;
mod fmt_cli;
mod serve;
mod trace_cli;

const USAGE: &str = "\
prom: structure is code, content is intent

Usage:
  prom run <file.prom> [text]           Run the flow in a file. A flow with one input
                                        takes it as plain text: prom run reply.prom \"Hi\"
  prom run <file.prom> --input <json>   Give inputs as a JSON object
           [--flow <name>]              Pick the flow when a file has several
           [--no-trace]                 Do not save the trace in .prom-traces/
           [--no-cache]                 Do not use or update .prom-cache/
           [--estimate]                 Print the questions the run could ask, their
                                        tokens and a price range, without calling
                                        any AI (an estimate: characters / 4)
           [--reuse-answers]            Development only: answer a request that is
                                        exactly the same as an earlier one from
                                        .prom-cache/answers/ instead of the AI
           [--answers-older-than <age>] With --reuse-answers: ignore answers saved
                                        longer ago than <age> (30m, 12h, 7d)
  prom cache size [folder]              Show what .prom-cache/ holds, by kind, and the
                                        size limit (PROM_CACHE_LIMIT: 100MB by default,
                                        e.g. 500MB, 2GB or none)
  prom cache clear [folder]             Delete .prom-cache/ but the reused answers
           [--all]                      The reused answers too (also --answers)
  prom cache clear-answers [folder]     Delete the reused answers (.prom-cache/answers/)
  prom trace <trace.json>               Show a saved trace: what each question saw,
                                        its answer, tokens and time
  prom replay <trace.json>              Run again with the answers in the trace,
                                        without calling the AI, and compare
           [--to-test]                  Print a `test` that pins those answers
           [--rust-frontend]            As for `prom run` (below)
  prom serve <file-or-folder>           Serve the flows over HTTP (spec/serve.md):
                                        GET / lists them, POST /flows/<flow> runs one
           [--port 8080] [--host 127.0.0.1]
           [--workers N] [--max-body 1MB] [--timeout 300] [--no-trace]
                                        PROM_SERVE_TOKEN, if set, is required as
                                        `Authorization: Bearer <token>`
           [--unsafe-reuse-answers]     Reuse answers like `prom run --reuse-answers`.
                                        Unsafe in production: every caller gets the
                                        answers saved for the same request
  prom build <file-or-folder>           Experimental: make an executable that runs one
           [-o <out>] [--flow <name>]   flow as `prom run` does (needs a C compiler and
                                        libprom_rt.a; spec/core.md section 10)
  prom test [file-or-folder] [--offline] [--no-cache]
           [--estimate] [--reuse-answers] [--answers-older-than <age>]
                                        Run tests. --offline never calls the AI
  prom check [file-or-folder]           Check a project (default: the current folder)
           [--json]                     Print the problems and the summary as one
                                        JSON document (format: spec/diagnostics.md)
           [--rust-frontend]            Check with the Rust checker instead of the
                                        one written in prom (kept for one release)
           [--selfhost=compare]         Run both checkers and print any difference
           [--no-cache]                 Read every file again: do not use or update
                                        the parse cache in .prom-cache/ (which is
                                        always safe to delete)
  prom tokens <file.prom>               Print the tokens of one file as JSON Lines
                                        (format: spec/tokens.md)
  prom ast <file.prom>                  Print the parse tree of one file as JSON
                                        (format: spec/ast.md)
           [--rust-frontend]            With the Rust lexer and parser (`tokens`
                                        and `ast`; kept for one release)
  prom fmt [file-or-folder] [--check]   Rewrite what prom 0.16 retired: built-ins
                                        called as `count(x)` become phrases
                                        (`count of x`), and a `run` inside a value
                                        moves to a `set` line of its own; fields,
                                        items, lists and comparisons are written
                                        in words (`total of o`, `item 1 of l`,
                                        `a is more than b`). --check
                                        only lists the files it would rewrite;
                                        `prom fmt -` reads stdin, writes stdout
           [--rust-frontend]            Tell lists from text with the Rust checker
                                        instead of the one written in prom
  prom lsp                              Start the language server on stdin/stdout
                                        (for editors; see editors/README.md)
           [--rust-frontend]            Read and check with the Rust front end
  prom --version                        Print the version

Flows run on typed native code (Cranelift) where this build has it, else on
the typed virtual machine. PROM_ENGINE picks another engine: vm, native,
vm-dyn or native-dyn (the dynamic engines, kept for one release) or tree.
`run`, `test`, `check`, `replay` and `serve` take --native, as
PROM_ENGINE=native does.

`check`, `run`, `test`, `replay`, `serve`, `build`, `lsp`, `tokens` and
`ast` read (and check) the program with the lexer, parser and checker
written in prom (selfhost/, built into prom) and run (or build) the prom
parser's trees; `fmt` takes its types from the checker written in prom,
and an executable made by `build` carries what it found, so it reads and
checks nothing at start. They take --rust-frontend, as PROM_FRONTEND=rust
does: the Rust lexer, parser and checker, with the same output, kept for
one release as a fallback and removed after it (`build` reads with the
prom front end all the same). The prom front end runs on its machine code,
linked into prom, whatever engine runs the program; in a build without it
(no `native` feature), on the typed virtual machine. --selfhost=compare
reads the program with both front ends first and reports any difference
(on stderr, but for `check`); --selfhost, the default, is still taken.

The AI key is read from ANTHROPIC_API_KEY (or the variable named in prom.toml).
";

/// The `prom` command, with the arguments of the process.
pub fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // `--native`, for any command that runs flows: the native engine
    // (spec/core.md §10), as `PROM_ENGINE=native` does. It is the default
    // where it is built in; the flag says to warn where it is not.
    if matches!(
        args.first().map(String::as_str),
        Some("run" | "test" | "check" | "replay" | "serve")
    ) && let Some(at) = args.iter().position(|a| a == "--native")
    {
        args.remove(at);
        crate::runtime::Engine::set_default(crate::runtime::Engine::Native);
    }
    if crate::runtime::Engine::default_engine().is_native()
        && !crate::runtime::Engine::native_available()
    {
        eprintln!(
            "prom: this build has no native engine (the `native` feature); flows run on the virtual machine"
        );
    }
    let code = command(&args);
    // The selfhost programs' machine code, when it is being compiled, is
    // finished and kept for the next command.
    crate::selfhost::wait_for_native_code();
    print_native_stats();
    // A sweep of the caches this command wrote to, when one is due.
    #[cfg(not(target_arch = "wasm32"))]
    crate::cache::gc::finish();
    code
}

/// What the native engine had done once the front end written in prom had
/// read and checked the program: `PROM_NATIVE_STATS` leaves it out, so
/// that it says what it says with the Rust front end (spec/typed.md §6.55).
static FRONT_END_STATS: std::sync::OnceLock<crate::runtime::NativeStats> =
    std::sync::OnceLock::new();

/// Once the front end has read and checked the program: what the native
/// engine did until then is the front end's ([`FRONT_END_STATS`]).
fn front_end_done() {
    if std::env::var_os("PROM_NATIVE_STATS").is_some() {
        let _ = FRONT_END_STATS.set(crate::runtime::native_stats());
    }
}

/// With `PROM_NATIVE_STATS` set: what the native engine did, for the
/// program (not for the front end that read it).
fn print_native_stats() {
    if std::env::var_os("PROM_NATIVE_STATS").is_none() {
        return;
    }
    let mut s = crate::runtime::native_stats();
    if let Some(front) = FRONT_END_STATS.get() {
        s = s.since(front);
    }
    let vm: Vec<String> = s
        .vm_flows
        .iter()
        .map(|(why, n)| format!("{n} ({why})"))
        .collect();
    eprintln!(
        "native: {} flow(s) compiled ({} from the cache), {} on the virtual machine{}; {} instruction(s) inline, {} through the kernel; compiling took {:.1} ms",
        s.native_flows,
        s.cached_flows,
        s.vm_flow_count(),
        if vm.is_empty() {
            String::new()
        } else {
            format!(": {}", vm.join(", "))
        },
        s.inline_instructions,
        s.kernel_instructions,
        s.compile_time.as_secs_f64() * 1000.0
    );
}

fn command(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("check") => cmd_check(&args[1..]),
        Some("run") => cmd_run(&args[1..]),
        Some("build") => build::cmd_build(&args[1..]),
        Some("test") => cmd_test(&args[1..]),
        Some("tokens") => cmd_tokens(&args[1..]),
        Some("ast") => cmd_ast(&args[1..]),
        Some("fmt") => fmt_cli::cmd_fmt(&args[1..]),
        Some("lsp") => cmd_lsp(&args[1..]),
        Some("trace") => trace_cli::cmd_trace(&args[1..]),
        Some("replay") => trace_cli::cmd_replay(&args[1..]),
        Some("cache") => cmd_cache(&args[1..]),
        #[cfg(not(target_arch = "wasm32"))]
        Some("serve") => serve::cmd_serve(&args[1..]),
        Some("--version" | "-V") => {
            println!("prom {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("help" | "--help" | "-h") | None => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("prom: unknown command `{other}`\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// `prom lsp [--rust-frontend | --selfhost]`. Other arguments are left
/// alone: editors pass some of their own (`--stdio`).
fn cmd_lsp(args: &[String]) -> ExitCode {
    // The front end a flag names; else the client's setting, else the
    // default (`crate::lsp::run`).
    let flag = args.iter().rev().find_map(|a| match a.as_str() {
        "--rust-frontend" => Some(false),
        "--selfhost" | "--selfhost=compare" => Some(true),
        _ => None,
    });
    match crate::lsp::run(flag, Front::standard() != Front::Rust) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("prom lsp: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Which front end reads and checks the program: on `prom check`, which
/// checker runs; on `prom run`, `test` and `serve`, also which parser's
/// trees are run.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Front {
    /// The Rust lexer, parser and checker (`src/check.rs`): kept for one
    /// release as a fallback and to compare with, `--rust-frontend` or
    /// `PROM_FRONTEND=rust` (spec/typed.md §6.55).
    Rust,
    /// The lexer, parser and checker written in prom (`selfhost/`), the
    /// default; `--selfhost` still names it.
    Prom,
    /// Both, compared, `--selfhost=compare`.
    Compare,
}

impl Front {
    /// The front end a flag asks for: `--rust-frontend`, `--selfhost` (the
    /// default since spec/typed.md §6.55, still taken) or
    /// `--selfhost=compare`.
    pub(crate) fn from_flag(flag: &str) -> Option<Front> {
        match flag {
            "--rust-frontend" => Some(Front::Rust),
            "--selfhost" => Some(Front::Prom),
            "--selfhost=compare" => Some(Front::Compare),
            _ => None,
        }
    }

    /// The front end a command uses when no flag names one (spec/typed.md
    /// §6.55): the one `PROM_FRONTEND` names (`prom` or `rust`), else the
    /// one written in prom: on its machine code where this binary has it
    /// linked, whatever engine runs the program, else on the typed virtual
    /// machine (no `native` feature, another target than the machine's,
    /// spec/typed.md §6.60); the Rust one on WebAssembly (where there is no
    /// thread with a large stack to run the prom one on).
    pub(crate) fn standard() -> Front {
        if cfg!(target_arch = "wasm32") {
            return Front::Rust;
        }
        match std::env::var("PROM_FRONTEND").as_deref() {
            Ok("rust") => return Front::Rust,
            Ok("prom" | "selfhost") => return Front::Prom,
            Ok("") | Err(_) => {}
            Ok(other) => {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    eprintln!(
                        "prom: PROM_FRONTEND={other} is not a front end (`prom` or `rust`); the default is used"
                    )
                });
            }
        }
        Front::Prom
    }
}

fn cmd_check(args: &[String]) -> ExitCode {
    let mut json = false;
    let mut checker = Front::standard();
    let mut target = None;
    let mut use_cache = true;
    for a in args {
        match a.as_str() {
            "--json" => json = true,
            "--no-cache" => use_cache = false,
            _ if let Some(f) = Front::from_flag(a) => checker = f,
            "--help" | "-h" => {
                print!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            _ if a.starts_with("--") => {
                eprintln!("prom check: unknown option `{a}`");
                return ExitCode::from(2);
            }
            _ if target.is_none() => target = Some(a.as_str()),
            _ => {
                eprintln!("prom check: unexpected `{a}`");
                return ExitCode::from(2);
            }
        }
    }
    let target = target.unwrap_or(".");
    let path = Path::new(target);
    if !path.exists() {
        eprintln!("prom check: {target} does not exist");
        return ExitCode::from(2);
    }
    let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let cwd = std::env::current_dir().unwrap_or_default();
    match checker {
        Front::Rust => {}
        #[cfg(not(target_arch = "wasm32"))]
        Front::Prom => return check_selfhost(path, json, color, &cwd, use_cache),
        #[cfg(not(target_arch = "wasm32"))]
        Front::Compare => return compare_checkers(path, &cwd, use_cache),
        #[cfg(target_arch = "wasm32")]
        _ => {
            eprintln!("prom check: --selfhost is not available here");
            return ExitCode::from(2);
        }
    }

    let report = check_json::run_cached(path, &parse_cache(use_cache));
    let errors = report.errors();
    if json {
        let doc = check_json::json(&report, &shown_root(&report.project, &cwd));
        return print_document(&doc, errors);
    }
    let modules = summary_rows(&report);
    print_check(&report.project, &report.diagnostics, &modules, &cwd, color)
}

/// The parse cache of `prom check`, `run` and `test` with the Rust front
/// end (`--rust-frontend`): on disk, in `.prom-cache/`, unless `--no-cache`
/// is given; the Rust lexer and parser read the files.
fn parse_cache(use_cache: bool) -> ParseCache {
    if use_cache {
        ParseCache::disk().rust()
    } else {
        ParseCache::off().rust()
    }
}

/// Print a `prom check --json` document; the exit code says whether it has
/// errors.
fn print_document(doc: &str, errors: usize) -> ExitCode {
    let mut out = std::io::stdout().lock();
    if out
        .write_all(doc.as_bytes())
        .and_then(|()| out.flush())
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    if errors == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// `prom check` (the default front end, spec/typed.md §6.55): the same
/// output as `prom check --rust-frontend`, from the lexer, parser and
/// checker written in prom.
#[cfg(not(target_arch = "wasm32"))]
fn check_selfhost(path: &Path, json: bool, color: bool, cwd: &Path, use_cache: bool) -> ExitCode {
    let (project, doc) = crate::selfhost::check_cached(path, |p| shown_root(p, cwd), use_cache);
    let doc = match doc {
        Ok(doc) => doc,
        Err(e) => {
            eprintln!("prom check: the checker written in prom failed: {e}");
            return ExitCode::from(2);
        }
    };
    let errors = doc["errors"].as_u64().unwrap_or(0) as usize;
    if json {
        return print_document(&check_json::write_document(&doc), errors);
    }
    let diagnostics = crate::selfhost::diagnostics(&project, &doc);
    let modules: Vec<SummaryRow> = doc["modules"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| SummaryRow {
            module: m["name"].as_str().unwrap_or_default().to_string(),
            flows: m["flows"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|f| FlowRow {
                    name: f["name"].as_str().unwrap_or_default().to_string(),
                    uses_ai: f["uses_ai"].as_bool().unwrap_or(false),
                    steps: f["steps"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|s| s.as_str().map(String::from))
                        .collect(),
                    tests: f["tests"].as_u64().unwrap_or(0) as usize,
                    offline_tests: f["offline_tests"].as_u64().unwrap_or(0) as usize,
                })
                .collect(),
        })
        .collect();
    print_check(&project, &diagnostics, &modules, cwd, color)
}

/// `prom check --selfhost=compare`: run the Rust checker and the checker
/// written in prom on the same project and compare their documents. Exits
/// with 0 when they are the same, 1 when they differ.
#[cfg(not(target_arch = "wasm32"))]
fn compare_checkers(path: &Path, cwd: &Path, use_cache: bool) -> ExitCode {
    let started = std::time::Instant::now();
    let report = check_json::run_cached(path, &parse_cache(use_cache));
    let root = shown_root(&report.project, cwd);
    let rust_doc = check_json::json(&report, &root);
    let rust_took = started.elapsed();
    let rust: serde_json::Value =
        serde_json::from_str(&rust_doc).expect("prom check --json gives JSON");

    let started = std::time::Instant::now();
    let (_, prom_doc) = crate::selfhost::check_cached(path, |_| root.clone(), use_cache);
    let prom_took = started.elapsed();
    let prom = match prom_doc {
        Ok(doc) => doc,
        Err(e) => {
            println!("differ: the checker written in prom failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let timings = format!(
        "Rust checker {:.3} s, prom checker {:.3} s",
        rust_took.as_secs_f64(),
        prom_took.as_secs_f64()
    );
    let differences = crate::selfhost::differences(&rust, &prom).or_else(|| {
        // The same values, written differently: compare the bytes too.
        (check_json::write_document(&prom) != rust_doc)
            .then(|| "    the two documents are written differently".to_string())
    });
    match differences {
        None => {
            let modules = rust["modules"].as_array().map_or(0, Vec::len);
            println!(
                "same: both checkers give the same document for {} ({}, {}, {}; {timings})",
                path.display(),
                plural(rust["errors"].as_u64().unwrap_or(0) as usize, "error"),
                plural(rust["warnings"].as_u64().unwrap_or(0) as usize, "warning"),
                plural(modules, "module"),
            );
            ExitCode::SUCCESS
        }
        Some(d) => {
            println!(
                "differ: the Rust checker and the checker written in prom disagree on {}\n{d}",
                path.display()
            );
            println!("({timings})");
            ExitCode::FAILURE
        }
    }
}

fn plural(n: usize, w: &str) -> String {
    format!("{n} {w}{}", if n == 1 { "" } else { "s" })
}

/// A module of the summary `prom check` prints, with its flows.
struct SummaryRow {
    module: String,
    flows: Vec<FlowRow>,
}

struct FlowRow {
    name: String,
    uses_ai: bool,
    steps: Vec<String>,
    tests: usize,
    offline_tests: usize,
}

/// The modules reported on, and their flows, from the Rust checker.
fn summary_rows(report: &check_json::Report) -> Vec<SummaryRow> {
    let p = &report.project;
    p.modules
        .iter()
        .enumerate()
        .filter(|(i, _)| report.focus.as_ref().is_none_or(|f| f.contains(i)))
        .map(|(_, m)| SummaryRow {
            module: m.rel.clone(),
            flows: report
                .result
                .flows
                .iter()
                .filter(|f| f.module == m.rel)
                .map(|f: &FlowSummary| FlowRow {
                    name: f.name.clone(),
                    uses_ai: f.uses_ai,
                    steps: f.steps.clone(),
                    tests: f.tests,
                    offline_tests: f.offline_tests,
                })
                .collect(),
        })
        .collect()
}

/// What `prom check` prints: each problem, the summary of the modules, and
/// the counts. The exit code says whether there are errors.
fn print_check(
    project: &Project,
    diags: &[Diagnostic],
    modules: &[SummaryRow],
    cwd: &Path,
    color: bool,
) -> ExitCode {
    let style = Style {
        color,
        root: cwd.to_path_buf(),
    };
    let (mut errors, mut warnings) = (0, 0);
    for d in diags {
        eprintln!("{}", render(d, &project.sources, &style));
        match d.severity {
            Severity::Error => errors += 1,
            Severity::Warning => warnings += 1,
        }
    }
    print_summary(project, modules, cwd, color);

    let paint = |code: &str, s: &str| {
        if color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    };
    let (label, code) = if errors == 0 {
        (paint("1;32", "ok:"), ExitCode::SUCCESS)
    } else {
        (paint("1;31", "failed:"), ExitCode::FAILURE)
    };
    println!(
        "{label} {}, {}",
        plural(errors, "error"),
        plural(warnings, "warning")
    );
    code
}

fn render(d: &Diagnostic, sources: &SourceMap, style: &Style) -> String {
    if d.span.file.0 == u32::MAX {
        return format!("error[{}]: {}\n", d.code, d.message);
    }
    diag::render(d, sources, style)
}

/// The project's folder as `prom check` shows it: relative to the current
/// folder when it is inside it, `.` when it is the current folder.
fn shown_root(p: &Project, cwd: &Path) -> String {
    let root = p
        .root
        .strip_prefix(cwd)
        .map(|r| r.display().to_string())
        .unwrap_or_else(|_| p.root.display().to_string());
    if root.is_empty() {
        ".".to_string()
    } else {
        root
    }
}

fn print_summary(p: &Project, modules: &[SummaryRow], cwd: &Path, color: bool) {
    let dim = |s: &str| {
        if color {
            format!("\x1b[2m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    };
    let root = shown_root(p, cwd);
    let config = if p.has_config {
        "prom.toml"
    } else {
        "no prom.toml, built-in models"
    };
    // Written out once: standard output writes each line as it ends, and
    // a large project has hundreds.
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "{}", dim(&format!("project {root} ({config})")));
    for m in modules {
        let _ = writeln!(out, "{}", m.module);
        for f in &m.flows {
            let kind = if f.uses_ai { "ai" } else { "fixed" };
            let _ = write!(out, "  flow {:<12} {:<6}", f.name, kind);
            if !f.steps.is_empty() {
                let _ = write!(out, " asks: {}", f.steps.join(", "));
            }
            if f.tests > 0 {
                let _ = write!(out, "  tests: {} ({} offline)", f.tests, f.offline_tests);
            }
            out.push('\n');
        }
    }
    print!("{out}");
}

fn paint(color: bool, code: &str, s: &str) -> String {
    if color {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

/// For each flow (module, name), the flows it runs or hands over to, in
/// the order they are written: what `--estimate` follows from a flow.
pub(crate) type Calls = HashMap<(usize, String), Vec<(usize, String)>>;

/// Load and check a project with the front end `front`; print problems.
/// `None` if it has errors (or, with `--selfhost=compare`, if the two front
/// ends differ).
pub(crate) fn load_checked(path: &Path, use_cache: bool, front: Front) -> Option<Project> {
    load_checked_with(path, use_cache, front, false, Lowers::Always).map(|(p, _)| p)
}

/// Whether a command may run the project's flows, so lower them, and need
/// the checker's types (spec/typed.md §6.56): the front end written in prom
/// has its checker give them only then.
#[derive(Clone, Copy)]
pub(crate) enum Lowers {
    /// `prom run`, `serve`, `replay`, `build`.
    Always,
    /// `prom test`: when the project has a test.
    IfTests,
    /// `--estimate`: nothing runs.
    Never,
    /// `prom build`: always, even when the typed program is in the
    /// project's cache, because the executable carries the types
    /// (spec/typed.md §6.58).
    Carried,
}

/// Whether a file of `p` declares a test: a line that starts with `test `
/// (a declaration is never indented). A text that holds such a line only
/// makes the checker give types that are not needed.
fn has_tests(p: &Project) -> bool {
    p.modules.iter().any(|m| {
        let text = &p.sources.get(m.file).text;
        text.starts_with("test ") || text.contains("\ntest ")
    })
}

/// [`load_checked`]; with `want_calls`, also the flows each flow runs, as
/// the checker of `front` found them (`--estimate`). With
/// `--selfhost=compare`, the two checkers' calls are compared too.
pub(crate) fn load_checked_with(
    path: &Path,
    use_cache: bool,
    front: Front,
    want_calls: bool,
    lowers: Lowers,
) -> Option<(Project, Calls)> {
    let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let cwd = std::env::current_dir().unwrap_or_default();
    // The typed program kept in the project's cache is read on a thread of
    // its own while the project is checked (spec/typed.md §6.36).
    let keeps = |p: &Project| use_cache && !p.in_memory;
    let mut ahead = None;
    // Gives whether the command may lower the project's flows, so needs
    // the checker's types: not when it will read its typed program from the
    // project's cache, nor when it runs no flow (spec/typed.md §6.56).
    let mut read_ahead = |p: &Project| -> bool {
        let carried = matches!(lowers, Lowers::Carried);
        let lowers = match lowers {
            Lowers::Always | Lowers::Carried => true,
            Lowers::IfTests => has_tests(p),
            Lowers::Never => false,
        };
        if keeps(p) && crate::runtime::Engine::default_engine().takes_typed() {
            let key = project_program_key(p);
            let there = crate::runtime::kept_program_there(&p.root, &key);
            let read = crate::runtime::KeptAhead::start(p.root.clone(), key.clone());
            ahead = Some((key, read));
            return lowers && (!there || carried);
        }
        lowers
    };
    let (project, diagnostics, calls) = match front {
        Front::Rust => {
            let report = check_json::run_cached_then(path, &parse_cache(use_cache), |p| {
                read_ahead(p);
            });
            // Lowered with the Rust checker's types, as before.
            report.project.shapes.type_with(crate::check::types);
            (report.project, report.diagnostics, report.result.calls)
        }
        Front::Prom => prom_front(path, use_cache, &cwd, want_calls, read_ahead)?,
        Front::Compare => compare_fronts(path, use_cache, &cwd, want_calls)?,
    };
    front_end_done();
    let style = Style { color, root: cwd };
    let errors = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    if errors > 0 {
        for d in &diagnostics {
            eprintln!("{}", render(d, &project.sources, &style));
        }
        eprintln!(
            "{} {errors} error(s); fix them first (`prom check` shows the same list)",
            paint(color, "1;31", "cannot run:")
        );
        return None;
    }
    crate::runtime::set_native_cache(use_cache.then_some(project.root.as_path()));
    // The typed program (its type table and every flow's TIR) is kept in
    // the project's cache too, as the selfhost programs keep theirs
    // (spec/typed.md §6.10, §6.25): a run that finds it does not lower,
    // own and verify every flow again.
    if keeps(&project) {
        let (key, read) = ahead.unwrap_or_else(|| (project_program_key(&project), None));
        project.shapes.keep_program_in(project.root.clone(), key);
        if let Some(read) = read {
            project.shapes.read_program_ahead(read);
        }
    }
    Some((project, calls))
}

/// The key of a project's typed program in its cache: the build of prom,
/// how it was compiled (the layouts depend on it), the settings of the
/// project and every source file, by path, in the order the project has
/// them (which gives the modules their numbers).
fn project_program_key(project: &Project) -> String {
    let config = format!("{:?}", project.config);
    let mut parts: Vec<&[u8]> = vec![config.as_bytes()];
    for (_, f) in project.sources.files() {
        parts.push(f.path.as_os_str().as_encoded_bytes());
        parts.push(f.text.as_bytes());
    }
    format!(
        "{} typed program {} project {:032x}",
        crate::cache::build_key(),
        env!("PROM_NATIVE_BUILD"),
        crate::cache::hash128(&parts)
    )
}

/// The flows each flow of `project` runs or hands over to, as the checker
/// written in prom finds them (`calls_of` in `selfhost/checker.prom`).
fn prom_calls(project: &Project, use_cache: bool) -> Result<Calls, String> {
    use crate::selfhost::{self, Session};
    let root = project.root.display().to_string();
    let out = selfhost::on_large_stack(|| {
        let mut s = match use_cache {
            true => Session::with_cache(crate::cache::SelfhostCache::new(
                &project.root,
                selfhost::sources_hash(),
            )),
            false => Session::new(),
        };
        let input = s.project_value(project, &[], &root)?;
        s.run(
            selfhost::selfhost().checker,
            "calls_of",
            vec![("project", input)],
        )
    })?;
    let module = |rel: &str| project.modules.iter().position(|m| m.rel == rel);
    let flow = |key: &str| -> Result<(usize, String), String> {
        key.split_once(' ')
            .and_then(|(rel, name)| Some((module(rel)?, name.to_string())))
            .ok_or_else(|| format!("the prom checker named an unknown flow `{key}`"))
    };
    let mut calls = Calls::new();
    let json = out.to_json();
    for (key, callees) in json.as_object().into_iter().flatten() {
        let callees = callees
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| flow(c.as_str().unwrap_or_default()))
            .collect::<Result<Vec<_>, _>>()?;
        calls.insert(flow(key)?, callees);
    }
    Ok(calls)
}

/// The calls of every flow, one line each, sorted: how `--selfhost=compare`
/// shows them.
fn calls_lines(project: &Project, calls: &Calls) -> Vec<String> {
    let name = |(m, f): &(usize, String)| format!("{}.{f}", project.modules[*m].rel);
    let mut lines: Vec<String> = calls
        .iter()
        .map(|(k, v)| {
            let to: Vec<String> = v.iter().map(name).collect();
            format!("{} -> [{}]", name(k), to.join(", "))
        })
        .collect();
    lines.sort();
    lines
}

/// `prom run`, `test`, `replay`, `serve` and `build` with the default
/// front end: the project read by the lexer and parser written in prom,
/// with their trees,
/// and the problems the checker written in prom finds, in the order
/// `prom check` shows them; with `want_calls`, the flows each flow runs,
/// from that checker too.
fn prom_front(
    path: &Path,
    use_cache: bool,
    cwd: &Path,
    want_calls: bool,
    loaded: impl FnOnce(&Project) -> bool,
) -> Option<(Project, Vec<Diagnostic>, Calls)> {
    let (project, doc) =
        crate::selfhost::load_typed_then(path, |p| shown_root(p, cwd), use_cache, loaded);
    let out = doc.and_then(|doc| {
        let calls = match want_calls && doc["errors"] == 0 {
            true => prom_calls(&project, use_cache)?,
            false => Calls::new(),
        };
        Ok((crate::selfhost::diagnostics(&project, &doc), calls))
    });
    match out {
        Ok((diagnostics, calls)) => Some((project, diagnostics, calls)),
        Err(e) => {
            eprintln!("prom: the front end written in prom failed: {e}");
            None
        }
    }
}

/// `--selfhost=compare` on `prom run`, `test`, `replay`, `serve` and
/// `build`: read and check the project with both front ends, and compare
/// the documents of the two checkers and the tree of every module, span for
/// span; with `want_calls`, the flows each flow runs too. Says on stderr
/// whether they are the same; when they are, gives the project of the
/// front end written in prom.
fn compare_fronts(
    path: &Path,
    use_cache: bool,
    cwd: &Path,
    want_calls: bool,
) -> Option<(Project, Vec<Diagnostic>, Calls)> {
    let started = std::time::Instant::now();
    let report = check_json::run_cached(path, &parse_cache(use_cache));
    let root = shown_root(&report.project, cwd);
    let rust_doc = check_json::json(&report, &root);
    let rust_took = started.elapsed();
    let rust: serde_json::Value =
        serde_json::from_str(&rust_doc).expect("prom check --json gives JSON");

    let started = std::time::Instant::now();
    let (mut project, prom_doc) = crate::selfhost::load_cached(path, |_| root.clone(), use_cache);
    let mut prom_took = started.elapsed();
    let prom = match prom_doc {
        Ok(doc) => doc,
        Err(e) => {
            eprintln!("differ: the front end written in prom failed: {e}");
            return None;
        }
    };
    let mut differences = vec![];
    let document = crate::selfhost::differences(&rust, &prom).or_else(|| {
        (check_json::write_document(&prom) != rust_doc)
            .then(|| "    the two documents are written differently".to_string())
    });
    if let Some(d) = document {
        differences.push(format!("  the checkers' documents:\n{d}"));
    }
    let (want, got) = (&report.project.modules, &project.modules);
    if want.len() != got.len() {
        differences.push(format!(
            "  the projects: {} modules from Rust, {} from prom",
            want.len(),
            got.len()
        ));
    }
    for (a, b) in want.iter().zip(got) {
        let d = if a.rel != b.rel || a.file != b.file {
            Some(format!("    {} from Rust, {} from prom", a.rel, b.rel))
        } else {
            crate::selfhost::tree_differences(a.file, &a.ast, &b.ast)
        };
        if let Some(d) = d {
            differences.push(format!("  the trees of {}:\n{d}", a.rel));
        }
    }
    // The types lowering takes, and what it makes with them, from each
    // checker (spec/typed.md §6.56).
    let mut typed = String::new();
    if report.errors() == 0 && differences.is_empty() {
        let started = std::time::Instant::now();
        let (d, summary) = crate::prom_types::compare(&mut project);
        differences.extend(d);
        typed = format!(
            ", and lowering the same types and code ({summary}; {:.3} s)",
            started.elapsed().as_secs_f64()
        );
    }
    let mut calls = Calls::new();
    if want_calls && report.errors() == 0 {
        let started = std::time::Instant::now();
        calls = match prom_calls(&project, use_cache) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("differ: the front end written in prom failed: {e}");
                return None;
            }
        };
        prom_took += started.elapsed();
        let (want, got) = (
            calls_lines(&report.project, &report.result.calls),
            calls_lines(&project, &calls),
        );
        if want != got {
            let missing = want.iter().filter(|w| !got.contains(w));
            let extra = got.iter().filter(|g| !want.contains(g));
            let lines: Vec<String> = missing
                .map(|w| format!("    missing:  {w}"))
                .chain(extra.map(|g| format!("    extra:    {g}")))
                .collect();
            differences.push(format!("  the flows each flow runs:\n{}", lines.join("\n")));
        }
    }
    let timings = format!(
        "Rust front end {:.3} s, prom front end {:.3} s",
        rust_took.as_secs_f64(),
        prom_took.as_secs_f64()
    );
    if !differences.is_empty() {
        eprintln!(
            "differ: the Rust front end and the front end written in prom disagree on {}\n{}\n({timings})",
            path.display(),
            differences.join("\n")
        );
        return None;
    }
    eprintln!(
        "same: both front ends give the same trees{} and document{typed} for {} ({}, {}, {}; {timings})",
        if want_calls { ", calls" } else { "" },
        path.display(),
        plural(project.modules.len(), "module"),
        plural(report.errors(), "error"),
        plural(report.warnings(), "warning"),
    );
    let diagnostics = crate::selfhost::diagnostics(&project, &prom);
    Some((project, diagnostics, calls))
}

fn cmd_run(args: &[String]) -> ExitCode {
    run_flow("prom run", args, None)
}

/// `prom run`, or an executable made by `prom build` (`cmd` names it in
/// messages): `built` is then its project and flow, and `args` has neither
/// a file nor `--flow`.
pub(crate) fn run_flow(
    cmd: &str,
    args: &[String],
    built: Option<(Project, String, Calls)>,
) -> ExitCode {
    let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let (mut file, mut flow_name, mut input_json, mut text) = (None, None, None, None);
    let is_built = built.is_some();
    let mut no_trace = false;
    let mut use_cache = true;
    let mut front = Front::standard();
    let mut dev = DevOptions::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match dev.take("run", a, &mut it) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(code) => return code,
        }
        match a.as_str() {
            "--no-trace" => no_trace = true,
            "--no-cache" => use_cache = false,
            _ if !is_built && let Some(f) = Front::from_flag(a) => front = f,
            "--flow" if !is_built => flow_name = it.next().cloned(),
            "--input" => input_json = it.next().cloned(),
            _ if file.is_none() && !is_built => file = Some(a.clone()),
            _ if text.is_none() => text = Some(a.clone()),
            _ => {
                eprintln!("{cmd}: unexpected `{a}`");
                return ExitCode::from(2);
            }
        }
    }
    if let Err(code) = dev.check("run") {
        return code;
    }
    // The flows each flow runs, for `--estimate`: from the checker that
    // checked the program (an executable made by `prom build` carries what
    // the prom checker found when it was built, spec/typed.md §6.58).
    let calls;
    let (project, file) = match built {
        Some((project, flow, found)) => {
            flow_name = Some(flow);
            calls = found;
            (project, cmd.to_string())
        }
        None => {
            let Some(file) = file else {
                eprintln!("{cmd}: give a .prom file, e.g. `prom run reply.prom \"Hello\"`");
                return ExitCode::from(2);
            };
            let lowers = match dev.estimate {
                true => Lowers::Never,
                false => Lowers::Always,
            };
            let Some((project, found)) =
                load_checked_with(Path::new(&file), use_cache, front, dev.estimate, lowers)
            else {
                return ExitCode::FAILURE;
            };
            calls = found;
            (project, file)
        }
    };
    let Some(m) = project.entry else {
        eprintln!("{cmd}: {file} is not a .prom file in this project");
        return ExitCode::from(2);
    };

    let providers = dev.providers(&project, color);
    let mut rt = Runtime::new(&project, &providers);
    let flows = rt.flows(m);
    let flow = match (&flow_name, flows.as_slice()) {
        (Some(n), _) => rt.flow(m, n),
        (None, [one]) => Some(*one),
        _ => None,
    };
    let Some(flow) = flow else {
        let names = flows
            .iter()
            .map(|f| f.name.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        eprintln!("{cmd}: say which flow to run with --flow (flows: {names})");
        return ExitCode::from(2);
    };

    let mut inputs: HashMap<String, Value> = HashMap::new();
    if let Some(j) = &input_json {
        match serde_json::from_str::<serde_json::Value>(j) {
            Ok(serde_json::Value::Object(o)) => {
                for (k, v) in o {
                    inputs.insert(k, Value::from_json(&v));
                }
            }
            _ => {
                eprintln!("{cmd}: --input must be a JSON object, like '{{\"message\": \"Hi\"}}'");
                return ExitCode::from(2);
            }
        }
    }
    if let Some(t) = text {
        match flow.inputs.as_slice() {
            [one] => {
                inputs.insert(one.name.name.clone(), Value::text(t));
            }
            _ => {
                eprintln!(
                    "{cmd}: `{}` has {} inputs; give them with --input '{{...}}'",
                    flow.name.name,
                    flow.inputs.len()
                );
                return ExitCode::from(2);
            }
        }
    }

    if dev.estimate {
        let asks = estimate::asks(&project, &calls, m, flow, &inputs, &|_| false);
        let title = format!(
            "flow {} in {}",
            flow.name.name,
            project.modules[m].rel.trim_start_matches('/')
        );
        print_estimate(&project, m, &[(title, asks)], &providers);
        return ExitCode::SUCCESS;
    }

    rt.record = !no_trace;
    rt.read_ahead();
    let clock = trace_cli::Clock::start();
    let result = rt.run(m, flow, inputs.clone());
    // A typed program made by this run is written to the project's cache
    // (once; nothing when it was read from there).
    rt.keep_program();
    for t in &rt.trace {
        let tokens = t
            .usage
            .as_ref()
            .filter(|_| !t.from_cache)
            .map(|u| {
                format!(
                    "{} in / {} out{}",
                    u.input_tokens,
                    u.output_tokens,
                    if u.cache_read_tokens > 0 {
                        format!(", {} cached", u.cache_read_tokens)
                    } else {
                        String::new()
                    }
                )
            })
            .unwrap_or_else(|| {
                if t.from_cache {
                    "from the answer cache".to_string()
                } else {
                    String::new()
                }
            });
        let answer = match &t.error {
            Some(_) => "no answer".to_string(),
            None => t.answer.to_string(),
        };
        let answer = if answer.chars().count() > 60 {
            format!("{}…", answer.chars().take(60).collect::<String>())
        } else {
            answer
        };
        eprintln!(
            "{} {} -> {}  {}",
            paint(color, "2", "ask"),
            t.key.step,
            answer,
            paint(
                color,
                "2",
                &format!("{}  {tokens}  {} ms", t.model, t.millis)
            )
        );
    }
    report_reuse(&providers, color);
    if !no_trace {
        let provider = |p: &str| providers.chosen(p).unwrap_or_else(|| p.to_string());
        let how = trace_cli::Save {
            source: "ai",
            provider: &provider,
            replay_of: None,
        };
        let entries = &rt.trace;
        trace_cli::save(
            &project, m, flow, &inputs, &result, entries, clock, how, color,
        );
    }
    let code = match result {
        Ok(Value::Missing) => ExitCode::SUCCESS,
        Ok(Value::Text(s)) => {
            println!("{s}");
            ExitCode::SUCCESS
        }
        Ok(v) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&v.to_json()).unwrap_or_default()
            );
            ExitCode::SUCCESS
        }
        Err(Halt::Stop(msg)) => {
            eprintln!("{} {msg}", paint(color, "1;33", "stopped:"));
            ExitCode::FAILURE
        }
        Err(Halt::Error(e) | Halt::NeedsAi(e)) => {
            eprintln!("{} {e}", paint(color, "1;31", "error:"));
            ExitCode::FAILURE
        }
    };
    // The process ends with this command: the runtime and the project (the
    // trees, the types, the typed program, the machine code) go with it,
    // not freed piece by piece first (spec/typed.md §6.36). Dropping them
    // would wait for the native engine's worker; so does this.
    project.shapes.stop_workers();
    std::mem::forget(rt);
    std::mem::forget(project);
    code
}

/// The file and the front end of `prom tokens` and `prom ast`: one file,
/// and `--rust-frontend` (or `PROM_FRONTEND=rust`) for the Rust lexer and
/// parser, kept for one release (spec/typed.md §6.60).
fn one_file(cmd: &str, args: &[String]) -> Result<(Front, SourceMap, FileId), ExitCode> {
    let mut front = Front::standard();
    let mut files = vec![];
    for a in args {
        match Front::from_flag(a) {
            Some(f) => front = f,
            None => files.push(a),
        }
    }
    let [file] = files[..] else {
        eprintln!("prom {cmd}: give exactly one file, e.g. `prom {cmd} reply.prom`");
        return Err(ExitCode::from(2));
    };
    let path = Path::new(file);
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("prom {cmd}: cannot read {file}: {e}");
            return Err(ExitCode::from(2));
        }
    };
    let mut sources = SourceMap::default();
    let id = sources.add(path.to_path_buf(), text);
    Ok((front, sources, id))
}

/// Writes `out` to stdout, then the problems to stderr; the exit code says
/// whether there was an error. What is printed is printed even then.
fn print_with_problems(out: &str, diags: &[Diagnostic], sources: &SourceMap) -> ExitCode {
    let mut stdout = std::io::stdout().lock();
    if stdout
        .write_all(out.as_bytes())
        .and_then(|()| stdout.flush())
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let style = Style {
        color,
        root: std::env::current_dir().unwrap_or_default(),
    };
    for d in diags {
        eprintln!("{}", render(d, sources, &style));
    }
    if diags.iter().any(|d| d.severity == Severity::Error) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Print the tokens of one file, one JSON object per line (spec/tokens.md),
/// as the lexer written in prom reads them. Lexer problems go to stderr
/// and make the exit code non-zero, but the tokens produced are still
/// printed.
fn cmd_tokens(args: &[String]) -> ExitCode {
    let (front, sources, id) = match one_file("tokens", args) {
        Ok(x) => x,
        Err(code) => return code,
    };
    let file = sources.get(id);
    if front == Front::Rust {
        let (tokens, diags) = crate::lexer::lex(id, &file.text);
        return print_with_problems(&tokens::json_lines(file, &tokens), &diags, &sources);
    }
    let lexed = match crate::selfhost::lexed(&file.text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("prom tokens: the lexer written in prom failed: {e}");
            return ExitCode::from(2);
        }
    };
    let out = match tokens::json_lines_of(&lexed) {
        Ok(out) => out,
        Err(e) => {
            eprintln!("prom tokens: the lexer written in prom gave {e}");
            return ExitCode::from(2);
        }
    };
    let diags = crate::selfhost::problems(file, id, &lexed);
    print_with_problems(&out, &diags, &sources)
}

/// Print the parse tree of one file as JSON (spec/ast.md), as the parser
/// written in prom reads it. Lexer and parser problems go to stderr and
/// make the exit code non-zero, but the tree the parser recovered is still
/// printed.
fn cmd_ast(args: &[String]) -> ExitCode {
    let (front, sources, id) = match one_file("ast", args) {
        Ok(x) => x,
        Err(code) => return code,
    };
    let file = sources.get(id);
    if front == Front::Rust {
        let (tokens, mut diags) = crate::lexer::lex(id, &file.text);
        let (tree, parse_diags) = crate::parser::parse(tokens.clone());
        diags.extend(parse_diags);
        let out = ast_dump::json(file, &tokens, &tree);
        return print_with_problems(&out, &diags, &sources);
    }
    let printed = crate::selfhost::read_once(&file.text).and_then(|read| {
        let field = |name: &str| match &read {
            Value::Record(r) => r.get(name).cloned().unwrap_or(Value::Missing),
            _ => Value::Missing,
        };
        let tokens = crate::ast_read::tokens(file, id, &field("tokens"))?;
        let tree = crate::selfhost::tree_of(file, id, &read)?;
        Ok((
            ast_dump::json(file, &tokens, &tree),
            crate::selfhost::problems(file, id, &read),
        ))
    });
    match printed {
        Ok((out, diags)) => print_with_problems(&out, &diags, &sources),
        Err(e) => {
            eprintln!("prom ast: the parser written in prom failed: {e}");
            ExitCode::from(2)
        }
    }
}

fn cmd_test(args: &[String]) -> ExitCode {
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let (mut offline, mut use_cache, mut target) = (false, true, None);
    let mut front = Front::standard();
    let mut dev = DevOptions::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match dev.take("test", a, &mut it) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(code) => return code,
        }
        match a.as_str() {
            "--offline" => offline = true,
            "--no-cache" => use_cache = false,
            _ if let Some(f) = Front::from_flag(a) => front = f,
            _ if a.starts_with("--") => {
                eprintln!("prom test: unknown option `{a}`");
                return ExitCode::from(2);
            }
            _ if target.is_none() => target = Some(a.as_str()),
            _ => {
                eprintln!("prom test: unexpected `{a}`");
                return ExitCode::from(2);
            }
        }
    }
    if let Err(code) = dev.check("test") {
        return code;
    }
    let target = target.unwrap_or(".");
    let lowers = match dev.estimate {
        true => Lowers::Never,
        false => Lowers::IfTests,
    };
    let Some((project, calls)) =
        load_checked_with(Path::new(target), use_cache, front, dev.estimate, lowers)
    else {
        return ExitCode::FAILURE;
    };
    // `prom test reply.prom` with no prom.toml runs only that file's tests.
    let only = if project.has_config {
        None
    } else {
        project.entry
    };
    if dev.estimate {
        return estimate_tests(&project, &calls, only, &dev.providers(&project, color));
    }

    let ai = dev.providers(&project, color);
    let default_provider = project
        .config
        .models
        .get("default")
        .map(|m| m.provider.clone())
        .unwrap_or_else(|| crate::provider::AUTO.into());
    let can_ask = !offline && ai.can_answer(&default_provider);
    let live: Option<&dyn Ai> = if can_ask { Some(&ai) } else { None };
    let mode = if live.is_some() {
        "questions without `pretend` call the AI"
    } else {
        "offline: questions without `pretend` are skipped"
    };
    println!("{}", paint(color, "2", &format!("prom test ({mode})")));

    let reports = testing::run_tests_in(&project, live, |m| only.is_none_or(|e| e == m));
    // A typed program made by the tests is written to the project's cache,
    // as after `prom run`.
    Runtime::new(&project, &ai).keep_program();
    let (mut pass, mut fail, mut skip) = (0, 0, 0);
    for r in &reports {
        match &r.outcome {
            Outcome::Pass => {
                pass += 1;
                println!(
                    "{} {}  {}",
                    paint(color, "32", "pass"),
                    r.name,
                    paint(color, "2", &r.module)
                );
            }
            Outcome::Fail(why) => {
                fail += 1;
                println!(
                    "{} {}  {}\n     {why}",
                    paint(color, "1;31", "FAIL"),
                    r.name,
                    paint(color, "2", &r.module)
                );
            }
            Outcome::Skipped(why) => {
                skip += 1;
                println!(
                    "{} {}  {}\n     {}",
                    paint(color, "33", "skip"),
                    r.name,
                    paint(color, "2", &r.module),
                    paint(color, "2", why)
                );
            }
        }
    }
    report_reuse(&ai, color);
    println!("{pass} passed, {fail} failed, {skip} skipped");
    if fail > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// The options of `prom run` and `prom test` for development: reusing
/// answers, and estimating instead of running.
#[derive(Default)]
struct DevOptions {
    reuse: bool,
    older_than: Option<Duration>,
    estimate: bool,
}

impl DevOptions {
    /// Takes `a` (and its value, from `it`) when it is one of these options.
    fn take<'a>(
        &mut self,
        cmd: &str,
        a: &str,
        it: &mut impl Iterator<Item = &'a String>,
    ) -> Result<bool, ExitCode> {
        match a {
            "--reuse-answers" => self.reuse = true,
            "--estimate" => self.estimate = true,
            "--answers-older-than" => match it.next().and_then(|v| answers::parse_age(v)) {
                Some(age) => self.older_than = Some(age),
                None => {
                    eprintln!("prom {cmd}: --answers-older-than needs an age like 30m, 12h or 7d");
                    return Err(ExitCode::from(2));
                }
            },
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn check(&self, cmd: &str) -> Result<(), ExitCode> {
        if self.older_than.is_some() && !self.reuse {
            eprintln!("prom {cmd}: --answers-older-than goes with --reuse-answers");
            return Err(ExitCode::from(2));
        }
        Ok(())
    }

    /// The providers, reusing answers when asked to.
    fn providers(&self, project: &Project, color: bool) -> Providers {
        let providers = Providers::default();
        if !self.reuse || self.estimate {
            return providers;
        }
        let mut cache = AnswerCache::new(&project.root);
        if let Some(age) = self.older_than {
            cache = cache.older_than(age);
        }
        eprintln!(
            "{} reusing AI answers saved in {} for exactly the same request (development only)",
            paint(color, "2", "note:"),
            shown_path(cache.dir())
        );
        providers.reuse_answers(cache)
    }
}

/// A path as the user sees it: relative to the current folder when inside it.
fn shown_path(p: &Path) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    p.strip_prefix(&cwd).unwrap_or(p).display().to_string()
}

/// How many questions were answered from the answer cache, after a run.
fn report_reuse(providers: &Providers, color: bool) {
    if let Some(cache) = providers.answer_cache() {
        let (hits, misses) = cache.stats();
        eprintln!(
            "{} {hits} reused from the answer cache, {misses} asked",
            paint(color, "2", "answers:")
        );
    }
}

/// The project root of the folder or file `target` of `prom cache`.
fn cache_root(target: &str) -> Option<std::path::PathBuf> {
    let path = Path::new(target);
    if !path.exists() {
        eprintln!("prom cache: {target} does not exist");
        return None;
    }
    // Where the project is: no file of it needs reading.
    let (project, _) = crate::project::load_cached(path, &|_| None, &ParseCache::unread());
    Some(project.root)
}

/// A number of bytes as people read it.
#[cfg(not(target_arch = "wasm32"))]
fn bytes_shown(n: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    format!("{v:.1} {}", UNITS[u])
}

/// `prom cache size [folder]`.
#[cfg(not(target_arch = "wasm32"))]
fn cache_size(root: &Path) -> ExitCode {
    use crate::cache::gc;
    let u = gc::usage(root);
    let dir = root.join(crate::cache::DIR);
    println!("{}", shown_path(&dir));
    let row = |what: &str, files: u64, bytes: u64, note: &str| {
        println!(
            "  {what:<16} {:>12} {:>10}{note}",
            plural(files as usize, "file"),
            bytes_shown(bytes)
        );
    };
    for (kind, files, bytes) in &u.kinds {
        row(kind, *files, *bytes, "");
    }
    let (builds, files, bytes) = u.other_builds;
    if builds > 0 {
        row(
            "other builds",
            files,
            bytes,
            &format!(
                "  ({}, removed after an hour unused)",
                plural(builds as usize, "build")
            ),
        );
    }
    if u.other.0 > 0 {
        row(
            "older layout",
            u.other.0,
            u.other.1,
            "  (removed by the next sweep)",
        );
    }
    if u.answers.0 > 0 {
        row(
            "answers",
            u.answers.0,
            u.answers.1,
            "  (yours: kept until prom cache clear-answers)",
        );
    }
    let (limit, bad) = gc::limit();
    if let Some(bad) = bad {
        eprintln!(
            "prom cache: PROM_CACHE_LIMIT={bad} is not a size (like 500MB or 2GB); the default is used"
        );
    }
    let limit = match limit {
        Some(l) => format!("limit {}", bytes_shown(l)),
        None => "no limit".to_string(),
    };
    println!(
        "  {:<16} {:>12} {:>10}  ({limit}, answers not counted)",
        "total",
        "",
        bytes_shown(u.total_bytes())
    );
    if let Some(user) = crate::cache::user_dir() {
        let u = gc::usage(&user);
        if u.total_bytes() > 0 {
            println!(
                "the user's cache, for the selfhost programs: {} in {}",
                bytes_shown(u.total_bytes()),
                user.join(crate::cache::DIR).display()
            );
        }
    }
    ExitCode::SUCCESS
}

/// `prom cache clear [--all] [folder]`.
#[cfg(not(target_arch = "wasm32"))]
fn cache_clear(root: &Path, all: bool) -> ExitCode {
    match crate::cache::gc::clear(root, all) {
        Ok(n) => {
            println!(
                "removed {} from {}{}",
                bytes_shown(n),
                shown_path(&root.join(crate::cache::DIR)),
                if all { "" } else { " (reused answers kept)" }
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("prom cache: cannot remove the cache: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `prom cache size|clear|clear-answers [folder]`.
fn cmd_cache(args: &[String]) -> ExitCode {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((cmd, rest)) = args.split_first()
        && (cmd == "size" || cmd == "clear")
    {
        let all = rest.iter().any(|a| a == "--all" || a == "--answers");
        let rest: Vec<&String> = rest
            .iter()
            .filter(|a| !(cmd == "clear" && (*a == "--all" || *a == "--answers")))
            .collect();
        if rest.len() > 1 || rest.iter().any(|a| a.starts_with("--")) {
            eprintln!("prom cache: usage: prom cache {cmd} [folder]");
            return ExitCode::from(2);
        }
        let Some(root) = cache_root(rest.first().map_or(".", |a| a.as_str())) else {
            return ExitCode::from(2);
        };
        return if cmd == "size" {
            cache_size(&root)
        } else {
            cache_clear(&root, all)
        };
    }
    match args {
        [cmd, rest @ ..] if cmd == "clear-answers" && rest.len() <= 1 => {
            let Some(root) = cache_root(rest.first().map_or(".", String::as_str)) else {
                return ExitCode::from(2);
            };
            match answers::clear(&root) {
                Ok(n) => {
                    println!(
                        "removed {} from {}",
                        plural(n, "saved answer"),
                        shown_path(&answers::folder(&root))
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("prom cache: cannot remove the saved answers: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("prom cache: usage: prom cache size|clear|clear-answers [folder]");
            ExitCode::from(2)
        }
    }
}

/// `prom test --estimate`: the questions of each test that would call the
/// AI (those without `pretend`).
fn estimate_tests(
    project: &Project,
    calls: &Calls,
    only: Option<usize>,
    providers: &Providers,
) -> ExitCode {
    /// Stands in for the AI in a dry run of the tests: never answers, so a
    /// test that reaches a question without `pretend` is skipped.
    struct Probe;
    impl Ai for Probe {
        fn ask(&self, req: &crate::runtime::AskRequest) -> Result<crate::runtime::Answer, Halt> {
            Err(Halt::NeedsAi(req.key.step.clone()))
        }
    }
    let in_scope = |m: usize| only.is_none_or(|e| e == m);
    // Which tests reach a question without `pretend`, in the order of the
    // loop below.
    let mut needs_ai = testing::run_tests_in(project, Some(&Probe), in_scope)
        .into_iter()
        .map(|r| matches!(r.outcome, Outcome::Skipped(_)));
    let mut groups = vec![];
    let mut offline = 0;
    let mut entry = 0;
    for (m, module) in project.modules.iter().enumerate() {
        if !in_scope(m) {
            continue;
        }
        for d in &module.ast.decls {
            let crate::ast::Decl::Test(t) = d else {
                continue;
            };
            let asks_ai = needs_ai.next().unwrap_or(false);
            let Ok(plan) = testing::plan(project, m, t) else {
                continue;
            };
            let pretended = |k: &crate::runtime::StepKey| plan.answers.contains_key(k);
            let asks = if asks_ai {
                estimate::asks(project, calls, m, plan.flow, &plan.inputs, &pretended)
            } else {
                vec![]
            };
            if asks.is_empty() {
                offline += 1;
                continue;
            }
            if groups.is_empty() {
                entry = m;
            }
            groups.push((format!("test \"{}\" in {}", t.name, module.rel), asks));
        }
    }
    if groups.is_empty() {
        println!(
            "no test would call the AI ({} with every question pretended)",
            plural(offline, "test")
        );
        return ExitCode::SUCCESS;
    }
    print_estimate(project, entry, &groups, providers);
    if offline > 0 {
        println!(
            "{} pretend every question and never call the AI",
            plural(offline, "other test")
        );
    }
    ExitCode::SUCCESS
}

/// Print the estimate of each group of questions, then the totals per
/// model with a price range.
fn print_estimate(
    project: &Project,
    m: usize,
    groups: &[(String, Vec<AskEstimate>)],
    providers: &Providers,
) {
    println!("ESTIMATE: no AI was called; tokens are approximate (characters / 4)");
    let mut all: Vec<&AskEstimate> = vec![];
    for (title, asks) in groups {
        println!("\n{title}");
        for a in asks {
            let name = if a.key.module == m {
                a.key.step.clone()
            } else {
                format!("{}.{}", project.modules[a.key.module].short, a.key.step)
            };
            let mut line = format!(
                "  ask {name:<18} {:<18} ~{} tokens in, answer ~{}+ out",
                a.model.model, a.input_tokens, a.min_output_tokens
            );
            if a.in_loop {
                line.push_str(", once per round of its loop");
            }
            if !a.unknown.is_empty() {
                line.push_str(&format!(
                    " (+ {}, known only while running)",
                    a.unknown.join(", ")
                ));
            }
            println!("{line}");
        }
        all.extend(asks.iter());
    }
    let prices = |provider: &str| {
        providers
            .prices(provider)
            .and_then(|(source, j)| Prices::from_json(&source, &j))
    };
    println!("\nper model, if every question above is asked once:");
    let (mut low, mut high, mut currency, mut complete) = (0.0, Some(0.0), None, true);
    for t in estimate::totals(&all, &prices) {
        let out = match t.max_output_tokens {
            Some(max) => format!("{} to {max}", t.min_output_tokens),
            None => format!("{} or more", t.min_output_tokens),
        };
        let cost = match &t.cost {
            Some((lo, hi, cur)) => {
                low += lo;
                high = high.zip(*hi).map(|(a, b)| a + b);
                currency.get_or_insert_with(|| cur.clone());
                let hi = hi.map_or("?".to_string(), money);
                let from = t
                    .priced_by
                    .as_deref()
                    .map(|p| {
                        let when = t.as_of.as_deref().map(|d| format!(" as of {d}"));
                        format!(", prices from `{p}`{}", when.unwrap_or_default())
                    })
                    .unwrap_or_default();
                format!("{} to {hi} {cur}{from}", money(*lo))
            }
            None => {
                complete = false;
                "no price known for this model".to_string()
            }
        };
        println!(
            "  {} via {}: {}, ~{} tokens in, {out} out; {cost}",
            t.model,
            t.provider,
            plural(t.asks, "question"),
            t.input_tokens
        );
    }
    if let Some(cur) = currency {
        let hi = high.map_or("?".to_string(), money);
        println!(
            "estimated total: {} to {hi} {cur}{}",
            money(low),
            if complete {
                ""
            } else {
                " (only the models with a price)"
            }
        );
    }
    println!(
        "\nThis is an estimate, not a bill. Input: each question's system parts, schema and \
         the values known before running. Output: from the smallest answer of the right shape \
         to the provider's limit per answer. A run takes one branch of each `when`, so it may \
         ask fewer questions; a question in a loop is asked once per round, and an answer of \
         the wrong shape is asked again (up to 3 times)."
    );
}

/// An amount of money as an estimate shows it: four decimals, or two
/// significant digits when it is smaller than that.
fn money(x: f64) -> String {
    if x == 0.0 || x >= 0.01 {
        format!("{x:.4}")
    } else {
        let digits = (1 - x.log10().floor() as i32).max(4) as usize;
        format!("{x:.digits$}")
    }
}
