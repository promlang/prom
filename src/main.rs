use prom::ast_dump;
use prom::check::FlowSummary;
use prom::check_json;
use prom::diag::{self, Diagnostic, Severity, Style};
use prom::lexer;
use prom::parser;
use prom::project::Project;
use prom::provider::Providers;
use prom::runtime::{Ai, Halt, Runtime};
use prom::span::SourceMap;
use prom::testing::{self, Outcome};
use prom::tokens;
use prom::value::Value;
use std::collections::{HashMap, HashSet};
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;

#[cfg(not(target_arch = "wasm32"))]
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
  prom test [file-or-folder] [--offline]
                                        Run tests. --offline never calls the AI
  prom check [file-or-folder]           Check a project (default: the current folder)
           [--json]                     Print the problems and the summary as one
                                        JSON document (format: spec/diagnostics.md)
  prom tokens <file.prom>               Print the tokens of one file as JSON Lines
                                        (format: spec/tokens.md)
  prom ast <file.prom>                  Print the parse tree of one file as JSON
                                        (format: spec/ast.md)
  prom lsp                              Start the language server on stdin/stdout
                                        (for editors; see editors/README.md)
  prom --version                        Print the version

The AI key is read from ANTHROPIC_API_KEY (or the variable named in prom.toml).
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check") => cmd_check(&args[1..]),
        Some("run") => cmd_run(&args[1..]),
        Some("test") => cmd_test(&args[1..]),
        Some("tokens") => cmd_tokens(&args[1..]),
        Some("ast") => cmd_ast(&args[1..]),
        Some("lsp") => cmd_lsp(),
        Some("trace") => trace_cli::cmd_trace(&args[1..]),
        Some("replay") => trace_cli::cmd_replay(&args[1..]),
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

fn cmd_lsp() -> ExitCode {
    match prom::lsp::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("prom lsp: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_check(args: &[String]) -> ExitCode {
    let mut json = false;
    let mut target = None;
    for a in args {
        match a.as_str() {
            "--json" => json = true,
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
    let style = Style {
        color,
        root: cwd.clone(),
    };

    let report = check_json::run(path);
    if json {
        let doc = check_json::json(&report, &shown_root(&report.project, &cwd));
        let mut out = std::io::stdout().lock();
        if out
            .write_all(doc.as_bytes())
            .and_then(|()| out.flush())
            .is_err()
        {
            return ExitCode::FAILURE;
        }
        return if report.errors() == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let (project, result, focus, diags) = (
        &report.project,
        &report.result,
        report.focus.as_ref(),
        &report.diagnostics,
    );

    let (mut errors, mut warnings) = (0, 0);
    for d in diags {
        eprintln!("{}", render(d, &project.sources, &style));
        match d.severity {
            Severity::Error => errors += 1,
            Severity::Warning => warnings += 1,
        }
    }
    print_summary(project, &result.flows, focus, &cwd, color);

    let paint = |code: &str, s: &str| {
        if color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    };
    let plural = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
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

fn print_summary(
    p: &Project,
    flows: &[FlowSummary],
    focus: Option<&HashSet<usize>>,
    cwd: &Path,
    color: bool,
) {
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
    println!("{}", dim(&format!("project {root} ({config})")));
    for (i, m) in p.modules.iter().enumerate() {
        if focus.is_some_and(|f| !f.contains(&i)) {
            continue;
        }
        println!("{}", m.rel);
        for f in flows.iter().filter(|f| f.module == m.rel) {
            let kind = if f.uses_ai { "ai" } else { "fixed" };
            let mut line = format!("  flow {:<12} {:<6}", f.name, kind);
            if !f.steps.is_empty() {
                line.push_str(&format!(" asks: {}", f.steps.join(", ")));
            }
            if f.tests > 0 {
                line.push_str(&format!(
                    "  tests: {} ({} offline)",
                    f.tests, f.offline_tests
                ));
            }
            println!("{line}");
        }
    }
}

fn paint(color: bool, code: &str, s: &str) -> String {
    if color {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

/// Load and check a project; print problems. `None` if it has errors.
fn load_checked(path: &Path) -> Option<Project> {
    let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let cwd = std::env::current_dir().unwrap_or_default();
    let style = Style { color, root: cwd };
    let report = check_json::run(path);
    let errors = report.errors();
    let project = report.project;
    if errors > 0 {
        for d in &report.diagnostics {
            eprintln!("{}", render(d, &project.sources, &style));
        }
        eprintln!(
            "{} {errors} error(s); fix them first (`prom check` shows the same list)",
            paint(color, "1;31", "cannot run:")
        );
        return None;
    }
    Some(project)
}

fn cmd_run(args: &[String]) -> ExitCode {
    let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let (mut file, mut flow_name, mut input_json, mut text) = (None, None, None, None);
    let mut no_trace = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--no-trace" => no_trace = true,
            "--flow" => flow_name = it.next().cloned(),
            "--input" => input_json = it.next().cloned(),
            _ if file.is_none() => file = Some(a.clone()),
            _ if text.is_none() => text = Some(a.clone()),
            _ => {
                eprintln!("prom run: unexpected `{a}`");
                return ExitCode::from(2);
            }
        }
    }
    let Some(file) = file else {
        eprintln!("prom run: give a .prom file, e.g. `prom run reply.prom \"Hello\"`");
        return ExitCode::from(2);
    };
    let Some(project) = load_checked(Path::new(&file)) else {
        return ExitCode::FAILURE;
    };
    let Some(m) = project.entry else {
        eprintln!("prom run: {file} is not a .prom file in this project");
        return ExitCode::from(2);
    };

    let providers = Providers::default();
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
        eprintln!("prom run: say which flow to run with --flow (flows: {names})");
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
                eprintln!(
                    "prom run: --input must be a JSON object, like '{{\"message\": \"Hi\"}}'"
                );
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
                    "prom run: `{}` has {} inputs; give them with --input '{{...}}'",
                    flow.name.name,
                    flow.inputs.len()
                );
                return ExitCode::from(2);
            }
        }
    }

    rt.record = !no_trace;
    let clock = trace_cli::Clock::start();
    let result = rt.run(m, flow, inputs.clone());
    for t in &rt.trace {
        let tokens = t
            .usage
            .as_ref()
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
            .unwrap_or_default();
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
    match result {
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
    }
}

/// Print the lexer's tokens for one file, one JSON object per line.
/// Lexer problems go to stderr and make the exit code non-zero, but the tokens
/// produced are still printed.
fn cmd_tokens(args: &[String]) -> ExitCode {
    let [file] = args else {
        eprintln!("prom tokens: give exactly one file, e.g. `prom tokens reply.prom`");
        return ExitCode::from(2);
    };
    let path = Path::new(file);
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("prom tokens: cannot read {file}: {e}");
            return ExitCode::from(2);
        }
    };
    let mut sources = SourceMap::default();
    let id = sources.add(path.to_path_buf(), text);
    let (tokens, diags) = lexer::lex(id, &sources.get(id).text);

    let mut out = std::io::stdout().lock();
    if out
        .write_all(tokens::json_lines(sources.get(id), &tokens).as_bytes())
        .and_then(|()| out.flush())
        .is_err()
    {
        return ExitCode::FAILURE;
    }

    let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let style = Style {
        color,
        root: std::env::current_dir().unwrap_or_default(),
    };
    for d in &diags {
        eprintln!("{}", render(d, &sources, &style));
    }
    if diags.iter().any(|d| d.severity == Severity::Error) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Print the parse tree of one file as JSON. Lexer and parser problems go to
/// stderr and make the exit code non-zero, but the tree the parser recovered
/// is still printed.
fn cmd_ast(args: &[String]) -> ExitCode {
    let [file] = args else {
        eprintln!("prom ast: give exactly one file, e.g. `prom ast reply.prom`");
        return ExitCode::from(2);
    };
    let path = Path::new(file);
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("prom ast: cannot read {file}: {e}");
            return ExitCode::from(2);
        }
    };
    let mut sources = SourceMap::default();
    let id = sources.add(path.to_path_buf(), text);
    let (tokens, mut diags) = lexer::lex(id, &sources.get(id).text);
    let (tree, parse_diags) = parser::parse(tokens.clone());
    diags.extend(parse_diags);

    let mut out = std::io::stdout().lock();
    if out
        .write_all(ast_dump::json(sources.get(id), &tokens, &tree).as_bytes())
        .and_then(|()| out.flush())
        .is_err()
    {
        return ExitCode::FAILURE;
    }

    let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let style = Style {
        color,
        root: std::env::current_dir().unwrap_or_default(),
    };
    for d in &diags {
        eprintln!("{}", render(d, &sources, &style));
    }
    if diags.iter().any(|d| d.severity == Severity::Error) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn cmd_test(args: &[String]) -> ExitCode {
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let offline = args.iter().any(|a| a == "--offline");
    let target = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .map(String::as_str)
        .unwrap_or(".");
    let Some(project) = load_checked(Path::new(target)) else {
        return ExitCode::FAILURE;
    };

    let ai = Providers::default();
    let default_provider = project
        .config
        .models
        .get("default")
        .map(|m| m.provider.clone())
        .unwrap_or_else(|| prom::provider::AUTO.into());
    let can_ask = !offline && ai.can_answer(&default_provider);
    let live: Option<&dyn Ai> = if can_ask { Some(&ai) } else { None };
    let mode = if live.is_some() {
        "questions without `pretend` call the AI"
    } else {
        "offline: questions without `pretend` are skipped"
    };
    println!("{}", paint(color, "2", &format!("prom test ({mode})")));

    // `prom test reply.prom` with no prom.toml runs only that file's tests.
    let only = if project.has_config {
        None
    } else {
        project.entry
    };
    let reports = testing::run_tests_in(&project, live, |m| only.is_none_or(|e| e == m));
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
    println!("{pass} passed, {fail} failed, {skip} skipped");
    if fail > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
