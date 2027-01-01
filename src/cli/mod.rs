//! The `prom` command line: each command, and the run of a flow that an
//! executable made by `prom build` shares ([`built`]). The `prom` binary
//! (`src/main.rs`) only calls [`main`].

use crate::cache::ParseCache;
use crate::cache::answers::{self, AnswerCache};
use crate::diag::{Diagnostic, Severity};
use crate::estimate::{self, Estimate, Start};
use crate::output;
use crate::project::Project;
use crate::provider::Providers;
use crate::runtime::{Ai, Halt, Runtime};
use crate::span::{FileId, SourceMap};
use crate::testing::{self, Outcome};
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
           [--allow read=data,...]      A file without prom.toml: grant it more for
                                        this run (read, write, environment, run,
                                        network, tasks), as [permissions] would
           [--no-cache]                 Do not use or update .prom-cache/
           [--estimate]                 Print the questions the run could ask, their
                                        tokens and a price range, without calling
                                        any AI (an estimate: characters / 4)
           [--reuse-answers]            Development only: answer a request that is
                                        exactly the same as an earlier one from
                                        .prom-cache/answers/ instead of the AI
           [--answers-older-than <age>] With --reuse-answers: ignore answers saved
                                        longer ago than <age> (30m, 12h, 7d)
  prom cache size [folder]              Show what the project's .prom-cache/ holds (its
                                        reused answers) and the size of the store
  prom cache size --store [--json]      Show the store, shared by every project, by kind
                                        and by build of prom, and its size limit
                                        (PROM_STORE_LIMIT: 1GB by default, e.g. 500MB,
                                        2GB or none)
  prom cache clear [folder]             Delete .prom-cache/ but the reused answers
           [--all]                      The reused answers too (also --answers)
  prom cache clear --store              Delete the store
  prom cache clear-answers [folder]     Delete the reused answers (.prom-cache/answers/)
  prom trace <trace.json>               Show a saved trace: what each question saw,
                                        its answer, tokens and time
  prom replay <trace.json>              Run again with the answers in the trace,
                                        without calling the AI, and compare
           [--to-test]                  Print a `test` that pins those answers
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
           [--no-cache]                 Read every file again: do not use or update
                                        the parse cache in .prom-cache/ (which is
                                        always safe to delete)
  prom tokens <file.prom>               Print the tokens of one file as JSON Lines
                                        (format: spec/tokens.md)
  prom ast <file.prom>                  Print the parse tree of one file as JSON
                                        (format: spec/ast.md)
  prom fmt [file-or-folder] [--check]   Rewrite what prom 0.16 retired: built-ins
                                        called as `count(x)` become phrases
                                        (`count of x`), and a `run` inside a value
                                        moves to a `set` line of its own; fields,
                                        items, lists and comparisons are written
                                        in words (`total of o`, `item 1 of l`,
                                        `a is more than b`). --check
                                        only lists the files it would rewrite;
                                        `prom fmt -` reads stdin, writes stdout
  prom lsp                              Start the language server on stdin/stdout
                                        (for editors; see editors/README.md)
  prom --version                        Print the version

Flows run on typed native code (Cranelift) where this build has it, else on
the typed virtual machine. PROM_ENGINE picks one: native or vm.
`run`, `test`, `check`, `replay` and `serve` take --native, as
PROM_ENGINE=native does.

Every command reads (and checks) the program with the lexer, parser and
checker written in prom (selfhost/, built into prom) and runs (or builds)
the prom parser's trees; `fmt` takes its types from that checker, and an
executable made by `build` carries what it found, so it reads and checks
nothing at start. The prom front end runs on its machine code, linked into
prom, whatever engine runs the program; in a build without it (no `native`
feature), on the typed virtual machine. --selfhost, the old name of this
front end, is still taken and does nothing.

The AI key is read from ANTHROPIC_API_KEY (or the variable named in prom.toml).
";

/// The `prom` command, with the arguments of the process.
pub fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // `PROM_ENGINE=tree` (or `PROM_INTERP=tree`) asked for the tree
    // interpreter, removed after prom 0.17: refused, saying so.
    if let Some(why) = crate::runtime::Engine::removed_in_env() {
        eprintln!("prom: {why}");
        return ExitCode::from(2);
    }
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
/// that it says what the program's flows did (spec/typed.md §6.55).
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

/// `prom lsp`. Other arguments are left alone: editors pass some of their
/// own (`--stdio`).
fn cmd_lsp(args: &[String]) -> ExitCode {
    for a in args {
        if let Some(Err(code)) = front_flag("prom lsp", a) {
            return code;
        }
    }
    match crate::lsp::run() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("prom lsp: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The flags that once chose a front end. `--selfhost`, the name of the
/// front end written in prom when it was not yet the default, is still
/// taken and does nothing (scripts and editors pass it). `--rust-frontend`
/// and `--selfhost=compare` went with the Rust lexer, parser and checker
/// (spec/typed.md §6.62): they are refused, saying so. `None`: another
/// argument.
pub(crate) fn front_flag(cmd: &str, flag: &str) -> Option<Result<(), ExitCode>> {
    match flag {
        "--selfhost" => Some(Ok(())),
        "--rust-frontend" | "--selfhost=compare" => {
            eprintln!(
                "{cmd}: {flag} is no longer taken: the Rust lexer, parser and checker were removed after prom 0.16, and the front end written in prom reads every program"
            );
            Some(Err(ExitCode::from(2)))
        }
        _ => None,
    }
}

fn cmd_check(args: &[String]) -> ExitCode {
    let mut json = false;
    let mut target = None;
    let mut use_cache = true;
    for a in args {
        match a.as_str() {
            "--json" => json = true,
            "--no-cache" => use_cache = false,
            _ if let Some(f) = front_flag("prom check", a) => {
                if let Err(code) = f {
                    return code;
                }
            }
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
    #[cfg(not(target_arch = "wasm32"))]
    return check_selfhost(path, json, color, &cwd, use_cache);
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (json, color, cwd, use_cache);
        eprintln!("prom check: not available here");
        ExitCode::from(2)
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

/// `prom check`: the problems and the summary the lexer, parser and
/// checker written in prom find (spec/typed.md §6.55), as
/// `selfhost/output.prom` prints them (§6.71), on the thread that checked
/// the project.
#[cfg(not(target_arch = "wasm32"))]
fn check_selfhost(path: &Path, json: bool, color: bool, cwd: &Path, use_cache: bool) -> ExitCode {
    let shown = |p: &Project| shown_root(p, cwd);
    let (_, printed) = crate::selfhost::check_printed(path, shown, use_cache, cwd, color, json);
    let printed = match printed {
        Ok(printed) => printed,
        Err(e) => {
            eprintln!("prom check: the checker written in prom failed: {e}");
            return ExitCode::from(2);
        }
    };
    if json {
        return print_document(&printed.summary, printed.errors);
    }
    // The problems first, then the summary, each written out at once.
    eprint!("{}", printed.problems);
    print!("{}", printed.summary);
    match printed.errors {
        0 => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}

fn plural(n: usize, w: &str) -> String {
    format!("{n} {w}{}", if n == 1 { "" } else { "s" })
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

fn paint(color: bool, code: &str, s: &str) -> String {
    if color {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

/// For each flow (module, name), the flows it runs or hands over to, in
/// the order they are written: what `--estimate` follows from a flow, and
/// what an executable made by `prom build` carries for it.
pub(crate) use crate::estimate::Calls;

/// Load and check a project; print problems. `None` if it has errors.
pub(crate) fn load_checked(path: &Path, use_cache: bool) -> Option<Project> {
    load_checked_with(path, use_cache, false, Lowers::Always).map(|(p, _)| p)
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
    /// project's cache, because the executable carries every flow lowered
    /// with every value `dyn` too, which only lowering makes (spec/typed.md
    /// §6.79).
    Carried,
}

/// Whether a file of `p` declares a test: a line that starts with `test `
/// (a declaration is never indented). A text that holds such a line only
/// makes the checker give types that are not needed.
fn has_tests(p: &Project) -> bool {
    p.modules.iter().any(|m| {
        let text = &p.sources.get(m.file).text();
        text.starts_with("test ") || text.contains("\ntest ")
    })
}

/// [`load_checked`]; with `want_calls`, also the flows each flow runs, as
/// the checker found them (`prom build`, for the executable's
/// `--estimate`).
pub(crate) fn load_checked_with(
    path: &Path,
    use_cache: bool,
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
    let read_ahead = |p: &Project| -> bool {
        let carried = matches!(lowers, Lowers::Carried);
        let lowers = match lowers {
            Lowers::Always | Lowers::Carried => true,
            Lowers::IfTests => has_tests(p),
            Lowers::Never => false,
        };
        if keeps(p) && crate::runtime::Engine::default_engine().takes_typed() {
            let key = project_program_key(p);
            let there = crate::runtime::kept_program_there(&key);
            let read = crate::runtime::KeptAhead::start(p.root.clone(), key.clone());
            ahead = Some((key, read));
            return lowers && (!there || carried);
        }
        lowers
    };
    let (project, printed, calls) =
        prom_front(path, use_cache, &cwd, color, want_calls, read_ahead)?;
    front_end_done();
    if let Some(printed) = printed.filter(|p| p.errors > 0) {
        eprint!("{}", printed.problems);
        eprintln!(
            "{} {} error(s); fix them first (`prom check` shows the same list)",
            paint(color, "1;31", "cannot run:"),
            printed.errors
        );
        return None;
    }
    crate::runtime::set_native_cache(use_cache.then_some(project.root.as_path()));
    // The typed program (its type table and every flow's TIR) is kept in
    // the project's cache too, as the selfhost programs keep theirs
    // (spec/typed.md §6.10, §6.25): a run that finds it does not lower,
    // own and verify every flow again.
    if keeps(&project) {
        let (key, read) = match ahead {
            // Read ahead for every module's flows: not the program of a
            // run that lowers only some (spec/typed.md §6.64).
            Some(_) if project.lowers.is_some() => (project_program_key(&project), None),
            Some(a) => a,
            None => (project_program_key(&project), None),
        };
        project.shapes.keep_program_in(project.root.clone(), key);
        if let Some(read) = read {
            project.shapes.read_program_ahead(read);
        }
    }
    Some((project, calls))
}

/// The key of a project's typed program in the store: the build of prom,
/// how it was compiled (the layouts depend on it), the settings of the
/// project and every source file, by its path from the project's root, in
/// the order the project has them, as a BLAKE3 digest (which gives the modules their numbers), and the modules a run
/// lowers when it does not lower them all (spec/typed.md §6.64).
fn project_program_key(project: &Project) -> String {
    let config = format!("{:?}", project.config);
    // Each path from the project's root, not from `/`: the same project in
    // two folders (two worktrees) has the same program, kept once in the
    // store (spec/system.md §15).
    let rels: Vec<String> = project
        .sources
        .files()
        .map(|(_, f)| crate::selfhost::relative(&project.root, &f.path))
        .collect();
    let mut parts: Vec<&[u8]> = vec![config.as_bytes()];
    for ((_, f), rel) in project.sources.files().zip(&rels) {
        parts.push(rel.as_bytes());
        parts.push(f.text().as_bytes());
    }
    let lowers: Option<Vec<u8>> = project
        .lowers
        .as_ref()
        .map(|l| l.iter().map(|&b| u8::from(b)).collect());
    if let Some(l) = &lowers {
        parts.push(b"lowers");
        parts.push(l);
    }
    format!(
        "{} typed program {} project {}",
        crate::cache::build_key(),
        env!("PROM_NATIVE_BUILD"),
        crate::cache::store::digest_hex(&parts)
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

/// `prom run`, `test`, `replay`, `serve` and `build`: the project read by
/// the lexer and parser written in prom, with their trees, and when the
/// checker written in prom finds errors, what `prom check` prints of its
/// problems (`selfhost/output.prom`, in colors with `color`); with
/// `want_calls`, the flows each flow runs, from that checker too.
fn prom_front(
    path: &Path,
    use_cache: bool,
    cwd: &Path,
    color: bool,
    want_calls: bool,
    loaded: impl FnOnce(&Project) -> bool,
) -> Option<(Project, Option<output::Printed>, Calls)> {
    let shown = cwd.to_path_buf();
    let printed =
        move |p: &Project, report: Value| Some(output::check_text(p, report, &shown, color, ""));
    let (project, doc) = crate::selfhost::load_typed_showing(
        path,
        |p| shown_root(p, cwd),
        use_cache,
        loaded,
        printed,
    );
    let out = doc.and_then(|(doc, printed)| {
        let printed = printed.transpose()?;
        let calls = match want_calls && doc["errors"] == 0 {
            true => prom_calls(&project, use_cache)?,
            false => Calls::new(),
        };
        Ok((printed, calls))
    });
    match out {
        Ok((printed, calls)) => Some((project, printed, calls)),
        Err(e) => {
            eprintln!("prom: the front end written in prom failed: {e}");
            None
        }
    }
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
    let mut dev = DevOptions::default();
    let mut allow: Option<crate::permissions::Permissions> = None;
    // `--program`, and the program's arguments after `--` (spec/system.md
    // §9.1).
    let mut program = false;
    let mut program_args: Option<Vec<String>> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if !is_built && a == "--" {
            program_args = Some(it.by_ref().cloned().collect());
            break;
        }
        match dev.take("run", a, &mut it) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(code) => return code,
        }
        match a.as_str() {
            "--no-trace" => no_trace = true,
            "--program" if !is_built => program = true,
            "--no-cache" => use_cache = false,
            _ if !is_built && let Some(f) = front_flag(cmd, a) => {
                if let Err(code) = f {
                    return code;
                }
            }
            "--flow" if !is_built => flow_name = it.next().cloned(),
            // Grants for one run of a single file (spec/system.md §7.2).
            "--allow" if !is_built => {
                let Some(given) = it.next() else {
                    eprintln!("{cmd}: --allow needs what it grants, like `--allow read=data`");
                    return ExitCode::from(2);
                };
                let grants = allow.get_or_insert_with(Default::default);
                if let Err(e) = grants.allow(given) {
                    eprintln!("{cmd}: {e}");
                    return ExitCode::from(2);
                }
            }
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
    if program_args.is_some() && !program {
        eprintln!(
            "{cmd}: what comes after `--` is a program's arguments: add --program to run the program's entry flow with them"
        );
        return ExitCode::from(2);
    }
    if program && (flow_name.is_some() || input_json.is_some() || text.is_some() || dev.estimate) {
        eprintln!(
            "{cmd}: --program runs the entry flow with the arguments after `--`; it takes no --flow, --input, text or --estimate"
        );
        return ExitCode::from(2);
    }
    // `exit with code n` may end this process: it runs a program.
    crate::runtime::system::allow_exit();
    // The flows each flow runs, for `--estimate`: an executable made by
    // `prom build` carries what the prom checker found when it was built
    // (spec/typed.md §6.58); otherwise `estimate.prom` asks the checker.
    let calls;
    let (project, file) = match built {
        Some((project, flow, found)) => {
            flow_name = Some(flow);
            calls = Some(found);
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
            if let Some(grants) = allow.take() {
                if crate::project::has_config(Path::new(&file)) {
                    eprintln!(
                        "{cmd}: --allow is for a single file without prom.toml; this project grants permissions under `[permissions]` in its prom.toml"
                    );
                    return ExitCode::from(2);
                }
                crate::permissions::allow_for_run(grants);
            }
            let Some((project, _)) = load_checked_with(Path::new(&file), use_cache, false, lowers)
            else {
                return ExitCode::FAILURE;
            };
            calls = None;
            (project, file)
        }
    };
    let Some(m) = project.entry else {
        eprintln!("{cmd}: {file} is not a .prom file in this project");
        return ExitCode::from(2);
    };
    if program {
        let providers = dev.providers(&project, color);
        return run_program(
            cmd,
            project,
            m,
            program_args.unwrap_or_default(),
            &providers,
        );
    }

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
            .map(|f| f.name.as_str())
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
                inputs.insert(one.name.clone(), Value::text(t));
            }
            _ => {
                eprintln!(
                    "{cmd}: `{}` has {} inputs; give them with --input '{{...}}'",
                    flow.name,
                    flow.inputs.len()
                );
                return ExitCode::from(2);
            }
        }
    }

    if dev.estimate {
        let start = Start {
            module: m,
            flow: &flow.name,
            inputs: &inputs,
            pretended: vec![],
        };
        let cached = use_cache && !project.in_memory;
        let est = match estimate::estimate(&project, calls.as_ref(), &[start], &providers, cached) {
            Ok(est) => est,
            Err(e) => {
                eprintln!("{cmd}: the estimate written in prom failed: {e}");
                return ExitCode::FAILURE;
            }
        };
        let title = format!(
            "flow {} in {}",
            flow.name,
            project.modules[m].rel.trim_start_matches('/')
        );
        print_estimate(&project, m, &[(title, 0)], &est);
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

/// The entry flow of a program (spec/system.md §9.1): `[program] main` of
/// the project's `prom.toml`, else the flow `main` of module `m` (the file
/// `prom run` was given). Its module and the flow, or why there is none.
pub(crate) fn program_entry(project: &Project, m: usize) -> Result<(usize, String), String> {
    let (m, name) = match &project.config.program {
        Some((module, flow)) => {
            let Some(found) = project.modules.iter().position(|x| &x.rel == module) else {
                return Err(format!(
                    "[program] main names the module `{module}`, and the project has none by that path"
                ));
            };
            (found, flow.clone())
        }
        None => (m, "main".to_string()),
    };
    let decls = project.modules[m].decls();
    let found = decls.decls.iter().find_map(|d| match d {
        crate::decls::Decl::Flow(f) if f.name == name => Some(f),
        _ => None,
    });
    let Some(flow) = found else {
        return Err(match &project.config.program {
            Some((module, _)) => format!(
                "[program] main names the flow `{name}`, and `{module}` has none by that name"
            ),
            None => format!(
                "a program's entry flow is `main`, or the one `[program] main` names in prom.toml, and {} has no flow `main`",
                project.modules[m].rel.trim_start_matches('/')
            ),
        });
    };
    let gives_integer = matches!(&flow.gives, Some(crate::decls::TypeName::Named(n)) if n.len() == 1 && n[0] == "integer");
    if !flow.inputs.is_empty() || !gives_integer || flow.gives_optional {
        return Err(format!(
            "the entry flow `{name}` must take no inputs and give an integer, the exit code: `flow {name}, gives integer:`"
        ));
    }
    Ok((m, name))
}

/// Runs a program (spec/system.md §9.1): the entry flow of the project
/// ([`program_entry`]), with `args` as `program arguments`, no input and
/// no trace. Its result is the exit code (0 to 255); a `stop` prints its
/// message on standard error and exits with 1, as a mistake of the program
/// does (after `error:`).
pub(crate) fn run_program(
    cmd: &str,
    project: Project,
    m: usize,
    args: Vec<String>,
    providers: &Providers,
) -> ExitCode {
    ExitCode::from(program_code(cmd, project, m, args, providers))
}

/// [`run_program`], its exit code as a number.
pub(crate) fn program_code(
    cmd: &str,
    project: Project,
    m: usize,
    args: Vec<String>,
    providers: &Providers,
) -> u8 {
    let (m, name) = match program_entry(&project, m) {
        Ok(found) => found,
        Err(why) => {
            eprintln!("{cmd}: {why}");
            return 2;
        }
    };
    crate::runtime::system::set_program_arguments(args);
    crate::runtime::system::allow_exit();
    let mut rt = Runtime::new(&project, providers);
    let Some(flow) = rt.flow(m, &name) else {
        eprintln!("{cmd}: there is no flow `{name}` to run");
        return 2;
    };
    rt.record = false;
    rt.read_ahead();
    let result = rt.run(m, flow, HashMap::new());
    rt.keep_program();
    crate::runtime::system::flush_standard();
    let code = match result {
        Ok(Value::Int(n)) if (0..=255).contains(&n) => n as u8,
        Ok(Value::Int(n)) => {
            eprintln!("error: the entry flow `{name}` gave {n}; an exit code is 0 to 255");
            1
        }
        Ok(other) => {
            eprintln!(
                "error: the entry flow `{name}` must give an integer, the exit code, not {}",
                crate::runtime::says::a_kind(other.kind())
            );
            1
        }
        Err(Halt::Stop(msg)) => {
            eprintln!("{msg}");
            1
        }
        Err(Halt::Error(e) | Halt::NeedsAi(e)) => {
            eprintln!("error: {e}");
            1
        }
    };
    crate::runtime::system::flush_standard();
    project.shapes.stop_workers();
    std::mem::forget(rt);
    std::mem::forget(project);
    code
}

/// The file of `prom tokens` and `prom ast`: exactly one.
fn one_file(cmd: &str, args: &[String]) -> Result<(SourceMap, FileId), ExitCode> {
    let mut files = vec![];
    for a in args {
        match front_flag(&format!("prom {cmd}"), a) {
            Some(Ok(())) => {}
            Some(Err(code)) => return Err(code),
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
    Ok((sources, id))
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
    let cwd = std::env::current_dir().unwrap_or_default();
    match output::problems_text(sources, diags, &cwd, color) {
        Ok(problems) => eprint!("{problems}"),
        Err(e) => {
            eprintln!("prom: the problems could not be shown: {e}");
            return ExitCode::from(2);
        }
    }
    if diags.iter().any(|d| d.severity == Severity::Error) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Print the tokens of one file, one JSON object per line (spec/tokens.md),
/// as the lexer written in prom reads them and `selfhost/dump.prom` writes
/// them. Lexer problems go to stderr and make the exit code non-zero, but
/// the tokens produced are still printed.
fn cmd_tokens(args: &[String]) -> ExitCode {
    dump_command("tokens", "lexer", args, crate::selfhost::lexed)
}

/// Print the parse tree of one file as JSON (spec/ast.md), as the parser
/// written in prom reads it and `selfhost/dump.prom` writes it. Lexer and
/// parser problems go to stderr and make the exit code non-zero, but the
/// tree the parser recovered is still printed.
fn cmd_ast(args: &[String]) -> ExitCode {
    dump_command("ast", "parser", args, crate::selfhost::read_once)
}

/// `prom tokens` or `prom ast` (`cmd`) of one file: `dump.<cmd>_shown`
/// reads it (with the prom lexer or parser, `reader`) and writes what is
/// printed in one run. Should that run fail, the file is read on its own
/// (`read`, the reader's run as the command made it before it was written
/// in prom, which may go as deep as flows may run each other) and written
/// after (`dump.tokens_text`, `dump.tree_text`): the reader's failure is
/// the command's.
fn dump_command(
    cmd: &str,
    reader: &str,
    args: &[String],
    read: fn(&str) -> Result<Value, String>,
) -> ExitCode {
    let (sources, id) = match one_file(cmd, args) {
        Ok(x) => x,
        Err(code) => return code,
    };
    let file = sources.get(id);
    let source = || Value::text(file.text());
    let shown = crate::selfhost::dump_run(&format!("{cmd}_shown"), vec![("source", source())]);
    let (text, problems) = match shown {
        Ok(shown) => {
            let text = match &shown {
                Value::Record(r) => r.get("text").cloned().unwrap_or(Value::Missing),
                _ => Value::Missing,
            };
            (text, shown)
        }
        Err(_) => {
            let read = match read(file.text()) {
                Ok(read) => read,
                Err(e) => {
                    eprintln!("prom {cmd}: the {reader} written in prom failed: {e}");
                    return ExitCode::from(2);
                }
            };
            let (flow, input) = match cmd {
                "tokens" => ("tokens_text", "lexed"),
                _ => ("tree_text", "read"),
            };
            let inputs = vec![(input, read.clone()), ("source", source())];
            match crate::selfhost::dump_run(flow, inputs) {
                Ok(text) => (text, read),
                Err(e) => {
                    eprintln!(
                        "prom {cmd}: what the {reader} written in prom read could not be written: {e}"
                    );
                    return ExitCode::from(2);
                }
            }
        }
    };
    let Value::Text(text) = text else {
        eprintln!("prom {cmd}: dump.prom gave no text");
        return ExitCode::from(2);
    };
    let diags = crate::selfhost::problems(file, id, &problems);
    print_with_problems(&text, &diags, &sources)
}

fn cmd_test(args: &[String]) -> ExitCode {
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let (mut offline, mut use_cache, mut target) = (false, true, None);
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
            _ if let Some(f) = front_flag("prom test", a) => {
                if let Err(code) = f {
                    return code;
                }
            }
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
    let Some((project, _)) = load_checked_with(Path::new(target), use_cache, false, lowers) else {
        return ExitCode::FAILURE;
    };
    // `prom test reply.prom` with no prom.toml runs only that file's tests.
    let only = if project.has_config {
        None
    } else {
        project.entry
    };
    if dev.estimate {
        return estimate_tests(&project, only, &dev.providers(&project, color), use_cache);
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

/// `prom cache size [folder]`: what the project's `.prom-cache/` holds
/// (its saved answers, and the layout before the store until a command
/// removes it), then the store in one line.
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
    if u.answers.0 > 0 {
        row(
            "answers",
            u.answers.0,
            u.answers.1,
            "  (yours: kept until prom cache clear-answers)",
        );
    }
    if u.other.0 > 0 {
        row(
            "older layout",
            u.other.0,
            u.other.1,
            "  (removed by the next command that writes to the store)",
        );
    }
    println!(
        "  {:<16} {:>12} {:>10}",
        "total",
        "",
        bytes_shown(u.total_bytes())
    );
    match crate::cache::store::dir() {
        Some(store) => match store_usage(store) {
            Ok(rows) => println!(
                "the store, shared by every project: {} in {} (prom cache size --store)",
                bytes_shown(rows.iter().map(|r| r.bytes).sum()),
                store.display()
            ),
            Err(e) => eprintln!("prom cache: cannot read the store: {e}"),
        },
        None => println!("no store (PROM_CACHE_DIR is empty, or there is no home folder)"),
    }
    ExitCode::SUCCESS
}

/// The files and bytes of one kind of one build in the store.
#[cfg(not(target_arch = "wasm32"))]
struct StoreRow {
    build: String,
    kind: String,
    files: u64,
    bytes: u64,
}

/// What the store at `store` holds, by build and kind
/// (`selfhost/store.prom` `usage`).
#[cfg(not(target_arch = "wasm32"))]
fn store_usage(store: &Path) -> Result<Vec<StoreRow>, String> {
    use crate::value::Value;
    let out = crate::selfhost::store_run(
        "usage",
        vec![(
            "store",
            Value::text(crate::runtime::system::prom_path(store)),
        )],
    )?;
    let Value::List(rows) = out else {
        return Err("store.prom gave what is not a list".into());
    };
    let text = |v: Option<&Value>| match v {
        Some(Value::Text(t)) => t.as_str().to_string(),
        _ => String::new(),
    };
    let int = |v: Option<&Value>| match v {
        Some(Value::Int(n)) => u64::try_from(*n).unwrap_or(0),
        _ => 0,
    };
    Ok(rows
        .iter()
        .filter_map(|r| match r {
            Value::Record(r) => Some(StoreRow {
                build: text(r.get("build")),
                kind: text(r.get("kind")),
                files: int(r.get("files")),
                bytes: int(r.get("bytes")),
            }),
            _ => None,
        })
        .collect())
}

/// `prom cache size --store [--json]`: the store by kind (this build's
/// entries) and by build of prom, and its limit (spec/system.md §15.4).
#[cfg(not(target_arch = "wasm32"))]
fn store_size(json: bool) -> ExitCode {
    use crate::cache::store;
    let (limit, bad) = store::limit();
    if let Some(bad) = bad {
        eprintln!(
            "prom cache: PROM_STORE_LIMIT={bad} is not a size (like 500MB or 2GB); the default is used"
        );
    }
    let Some(dir) = store::dir() else {
        eprintln!(
            "prom cache: there is no store (PROM_CACHE_DIR is empty, or there is no home folder)"
        );
        return ExitCode::FAILURE;
    };
    let rows = match store_usage(dir) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("prom cache: cannot read the store: {e}");
            return ExitCode::FAILURE;
        }
    };
    let this = crate::cache::gc::build_name();
    let mut kinds: Vec<(&str, u64, u64)> = vec![];
    let mut builds: Vec<(&str, u64, u64)> = vec![];
    for r in &rows {
        if r.build == this {
            kinds.push((&r.kind, r.files, r.bytes));
        }
        match builds.iter_mut().find(|b| b.0 == r.build) {
            Some(b) => {
                b.1 += r.files;
                b.2 += r.bytes;
            }
            None => builds.push((&r.build, r.files, r.bytes)),
        }
    }
    let total: u64 = rows.iter().map(|r| r.bytes).sum();
    let files: u64 = rows.iter().map(|r| r.files).sum();
    if json {
        let list = |l: &[(&str, u64, u64)], name: &str| {
            l.iter()
                .map(|(k, f, b)| serde_json::json!({ name: k, "files": f, "bytes": b }))
                .collect::<Vec<_>>()
        };
        let doc = serde_json::json!({
            "folder": crate::runtime::system::prom_path(dir),
            "build": this,
            "kinds": list(&kinds, "kind"),
            "builds": list(&builds, "build"),
            "files": files,
            "bytes": total,
            "limit": limit,
        });
        println!("{doc}");
        return ExitCode::SUCCESS;
    }
    println!("{}", dir.display());
    let row = |what: &str, files: u64, bytes: u64, note: &str| {
        println!(
            "  {what:<24} {:>12} {:>10}{note}",
            plural(files as usize, "file"),
            bytes_shown(bytes)
        );
    };
    for (kind, f, b) in &kinds {
        row(kind, *f, *b, "");
    }
    for (build, f, b) in &builds {
        let note = if *build == this {
            "  (this build of prom)"
        } else {
            "  (removed after a week unused)"
        };
        row(build, *f, *b, note);
    }
    let limit = match limit {
        Some(l) => format!("limit {}", bytes_shown(l)),
        None => "no limit".to_string(),
    };
    println!(
        "  {:<24} {:>12} {:>10}  ({limit})",
        "total",
        plural(files as usize, "file"),
        bytes_shown(total)
    );
    ExitCode::SUCCESS
}

/// `prom cache clear --store`: deletes the store (`selfhost/store.prom`
/// `clear`).
#[cfg(not(target_arch = "wasm32"))]
fn store_clear() -> ExitCode {
    use crate::value::Value;
    let Some(dir) = crate::cache::store::dir() else {
        eprintln!(
            "prom cache: there is no store (PROM_CACHE_DIR is empty, or there is no home folder)"
        );
        return ExitCode::FAILURE;
    };
    let out = crate::selfhost::store_run(
        "clear",
        vec![("store", Value::text(crate::runtime::system::prom_path(dir)))],
    );
    let done = match &out {
        Ok(Value::Record(r)) => match r.get("value") {
            Some(Value::Int(n)) => Ok(*n),
            _ => Err(match r.get("problem") {
                Some(Value::Record(p)) => match p.get("message") {
                    Some(Value::Text(t)) => t.as_str().to_string(),
                    _ => "it could not be removed".to_string(),
                },
                _ => "it could not be removed".to_string(),
            }),
        },
        Ok(_) => Err("store.prom gave what is not an outcome".to_string()),
        Err(e) => Err(e.clone()),
    };
    match done {
        Ok(n) => {
            println!(
                "removed {} from {}",
                bytes_shown(u64::try_from(n).unwrap_or(0)),
                dir.display()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("prom cache: cannot remove the store: {e}");
            ExitCode::FAILURE
        }
    }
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

/// `prom cache size|clear|clear-answers [folder]`, `prom cache size|clear
/// --store`.
fn cmd_cache(args: &[String]) -> ExitCode {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((cmd, rest)) = args.split_first()
        && (cmd == "size" || cmd == "clear")
        && rest.iter().any(|a| a == "--store")
    {
        let json = rest.iter().any(|a| a == "--json");
        let other = rest
            .iter()
            .any(|a| a != "--store" && !(cmd == "size" && a == "--json"));
        if other {
            eprintln!(
                "prom cache: usage: prom cache size --store [--json], prom cache clear --store"
            );
            return ExitCode::from(2);
        }
        return match cmd.as_str() {
            "size" => store_size(json),
            _ => store_clear(),
        };
    }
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
    only: Option<usize>,
    providers: &Providers,
    use_cache: bool,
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
    // Each test that would call the AI, with its module and its plan.
    let mut tests = vec![];
    let mut offline = 0;
    for (m, module) in project.modules.iter().enumerate() {
        if !in_scope(m) {
            continue;
        }
        for d in &module.decls().decls {
            let crate::decls::Decl::Test(t) = d else {
                continue;
            };
            let asks_ai = needs_ai.next().unwrap_or(false);
            let Ok(plan) = testing::plan(project, m, t) else {
                continue;
            };
            match asks_ai {
                true => tests.push((m, t, plan)),
                false => offline += 1,
            }
        }
    }
    let starts: Vec<Start> = tests
        .iter()
        .map(|(m, _, plan)| Start {
            module: *m,
            flow: &plan.flow.name,
            inputs: &plan.inputs,
            pretended: plan.answers.keys().collect(),
        })
        .collect();
    if tests.is_empty() {
        println!(
            "no test would call the AI ({} with every question pretended)",
            plural(offline, "test")
        );
        return ExitCode::SUCCESS;
    }
    let est = match estimate::estimate(project, None, &starts, providers, use_cache) {
        Ok(est) => est,
        Err(e) => {
            eprintln!("prom test: the estimate written in prom failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut groups = vec![];
    let mut entry = 0;
    for (i, ((m, t, _), asks)) in tests.iter().zip(&est.groups).enumerate() {
        if asks.is_empty() {
            offline += 1;
            continue;
        }
        if groups.is_empty() {
            entry = *m;
        }
        let title = format!("test \"{}\" in {}", t.name, project.modules[*m].rel);
        groups.push((title, i));
    }
    if groups.is_empty() {
        println!(
            "no test would call the AI ({} with every question pretended)",
            plural(offline, "test")
        );
        return ExitCode::SUCCESS;
    }
    print_estimate(project, entry, &groups, &est);
    if offline > 0 {
        println!(
            "{} pretend every question and never call the AI",
            plural(offline, "other test")
        );
    }
    ExitCode::SUCCESS
}

/// Print the estimate of each group of questions (a title, and its place
/// among the estimate's groups), then the totals per model with a price
/// range.
fn print_estimate(project: &Project, m: usize, groups: &[(String, usize)], est: &Estimate) {
    println!("ESTIMATE: no AI was called; tokens are approximate (characters / 4)");
    for (title, g) in groups {
        println!("\n{title}");
        for a in &est.groups[*g] {
            let name = if a.module == m {
                a.step.clone()
            } else {
                format!("{}.{}", project.modules[a.module].short, a.step)
            };
            let mut line = format!(
                "  ask {name:<18} {:<18} ~{} tokens in, answer ~{}+ out",
                a.model, a.input_tokens, a.min_output_tokens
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
    }
    println!("\nper model, if every question above is asked once:");
    for t in &est.totals {
        let out = match t.max_output_tokens {
            Some(max) => format!("{} to {max}", t.min_output_tokens),
            None => format!("{} or more", t.min_output_tokens),
        };
        let cost = match &t.cost {
            Some((lo, hi, cur)) => {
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
            None => "no price known for this model".to_string(),
        };
        println!(
            "  {} via {}: {}, ~{} tokens in, {out} out; {cost}",
            t.model,
            t.provider,
            plural(t.asks, "question"),
            t.input_tokens
        );
    }
    if let Some((low, high, cur)) = &est.total {
        let hi = high.map_or("?".to_string(), money);
        println!(
            "estimated total: {} to {hi} {cur}{}",
            money(*low),
            if est.complete {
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
