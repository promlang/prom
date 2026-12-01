use prom::check::{self, FlowSummary};
use prom::diag::{self, Diagnostic, Severity, Style};
use prom::project::{self, Project};
use prom::span::SourceMap;
use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "\
prom: structure is code, content is intent

Usage:
  prom check [file-or-folder]   Check a project (default: the current folder)
  prom --version                Print the version
  prom help                     Show this message

Coming next: prom run, prom test, prom trace, prom replay
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check") => cmd_check(args.get(1).map(String::as_str).unwrap_or(".")),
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

fn cmd_check(target: &str) -> ExitCode {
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

    let (project, mut diags) = project::load(path);
    let result = check::check(&project);
    diags.extend(result.diagnostics);
    diags.sort_by_key(|d| (d.span.file, d.span.start));
    diags.dedup_by(|a, b| a.code == b.code && a.span == b.span && a.message == b.message);

    let (mut errors, mut warnings) = (0, 0);
    for d in &diags {
        eprintln!("{}", render(d, &project.sources, &style));
        match d.severity {
            Severity::Error => errors += 1,
            Severity::Warning => warnings += 1,
        }
    }
    print_summary(&project, &result.flows, &cwd, color);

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

fn print_summary(p: &Project, flows: &[FlowSummary], cwd: &Path, color: bool) {
    let dim = |s: &str| {
        if color {
            format!("\x1b[2m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    };
    let root = p
        .root
        .strip_prefix(cwd)
        .map(|r| r.display().to_string())
        .unwrap_or_else(|_| p.root.display().to_string());
    let root = if root.is_empty() {
        ".".to_string()
    } else {
        root
    };
    let config = if p.has_config {
        "prom.toml"
    } else {
        "no prom.toml, built-in models"
    };
    println!("{}", dim(&format!("project {root} ({config})")));
    for m in &p.modules {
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
