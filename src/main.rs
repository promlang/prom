use prom::check::{self, FnSummary};
use prom::diag::{self, Diagnostic, Severity, Style};
use prom::loader;
use prom::span::SourceMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
prom: structure is code, content is intent

Usage:
  prom check <file.prom>...   Check structure, types, matches, paths and examples
  prom --version              Print the version
  prom help                   Show this message

Coming next: prom run, prom trace, prom replay, prom test
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check") => cmd_check(&args[1..]),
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

fn cmd_check(files: &[String]) -> ExitCode {
    if files.is_empty() {
        eprintln!("prom check: give at least one .prom file");
        return ExitCode::from(2);
    }
    let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let cwd = std::env::current_dir().unwrap_or_default();
    let style = Style {
        color,
        root: cwd.clone(),
    };

    let mut errors = 0;
    let mut warnings = 0;
    for f in files {
        let (program, mut diags) = loader::load(Path::new(f));
        let result = check::check(&program);
        diags.extend(result.diagnostics);
        diags.sort_by_key(|d| (d.span.file, d.span.start));
        diags.dedup_by(|a, b| a.code == b.code && a.span == b.span && a.message == b.message);

        for d in &diags {
            eprint!("{}", render(d, &program.sources, &style));
            eprintln!();
            match d.severity {
                Severity::Error => errors += 1,
                Severity::Warning => warnings += 1,
            }
        }
        print_summary(&program, &result.functions, &cwd, color);
    }

    let paint = |code: &str, s: &str| {
        if color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    };
    let plural = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    if errors == 0 {
        println!(
            "{} {}, {}",
            paint("1;32", "ok:"),
            plural(errors, "error"),
            plural(warnings, "warning")
        );
        ExitCode::SUCCESS
    } else {
        println!(
            "{} {}, {}",
            paint("1;31", "failed:"),
            plural(errors, "error"),
            plural(warnings, "warning")
        );
        ExitCode::FAILURE
    }
}

fn render(d: &Diagnostic, sources: &SourceMap, style: &Style) -> String {
    if d.span.file.0 == u32::MAX {
        // Not tied to a source file (e.g. the entry file cannot be opened).
        return format!("error[{}]: {}\n", d.code, d.message);
    }
    diag::render(d, sources, style)
}

fn print_summary(program: &loader::Program, fns: &[FnSummary], cwd: &Path, color: bool) {
    let dim = |s: &str| {
        if color {
            format!("\x1b[2m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    };
    for m in &program.modules {
        let rel: PathBuf = m
            .path
            .strip_prefix(cwd)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| m.path.clone());
        println!("{}  {}", m.ast.name.name, dim(&rel.display().to_string()));
        for f in fns.iter().filter(|f| f.module == m.ast.name.name) {
            let kind = if f.uses_ai { "ai" } else { "deterministic" };
            let mut line = format!("  fn {:<14} {:<13}", f.name, kind);
            if !f.steps.is_empty() {
                line.push_str(&format!(" steps: {}", f.steps.join(", ")));
            }
            if f.examples > 0 {
                line.push_str(&format!(
                    "  examples: {} ({} offline)",
                    f.examples, f.offline_examples
                ));
            }
            println!("{line}");
        }
    }
}
