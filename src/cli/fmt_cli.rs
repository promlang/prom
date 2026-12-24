//! `prom fmt [file-or-folder] [--check] [--rust-frontend]`: rewrite the forms prom 0.16
//! retired (calls of built-ins, `run` inside a value) into the ones that
//! replace them, and symbols into words (`crate::fmt`). `prom fmt -` reads a program on stdin and
//! writes it on stdout, for editors.

use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;

pub fn cmd_fmt(args: &[String]) -> ExitCode {
    // The front end that reads the files and gives the types that tell a
    // list from text (`part`, `l[i]`): the one written in prom
    // (spec/typed.md §6.58, §6.61), or the Rust one with `--rust-frontend`
    // (or `PROM_FRONTEND=rust`), kept for one release.
    let mut front = super::Front::standard();
    let args: Vec<String> = args
        .iter()
        .filter(|a| match super::Front::from_flag(a) {
            Some(f) => {
                front = f;
                false
            }
            None => true,
        })
        .cloned()
        .collect();
    let front = match front {
        super::Front::Rust => crate::fmt::Front::Rust,
        _ => crate::fmt::Front::Prom,
    };
    if args.first().map(String::as_str) == Some("-") {
        let mut text = String::new();
        if let Err(e) = std::io::stdin().read_to_string(&mut text) {
            eprintln!("prom fmt: cannot read stdin: {e}");
            return ExitCode::from(2);
        }
        let (out, left) = crate::fmt::format_text_typed(&text, front);
        for l in &left {
            eprintln!("prom fmt: left as it is, line {l}");
        }
        let _ = std::io::stdout().write_all(out.as_bytes());
        return ExitCode::SUCCESS;
    }
    let mut check = false;
    let mut target = None;
    for a in &args {
        match a.as_str() {
            "--check" => check = true,
            s if s.starts_with('-') => {
                eprintln!("prom fmt: unknown option `{s}`");
                return ExitCode::from(2);
            }
            s if target.is_none() => target = Some(s.to_string()),
            _ => {
                eprintln!("prom fmt: give one file or folder");
                return ExitCode::from(2);
            }
        }
    }
    let target = target.unwrap_or_else(|| ".".into());
    let outcome = match crate::fmt::format_target(Path::new(&target), front) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("prom fmt: {e}");
            return ExitCode::from(2);
        }
    };
    for (path, text) in &outcome.changed {
        if check {
            println!("would rewrite {}", path.display());
        } else if let Err(e) = std::fs::write(path, text) {
            eprintln!("prom fmt: cannot write {}: {e}", path.display());
            return ExitCode::FAILURE;
        } else {
            println!("rewrote {}", path.display());
        }
    }
    for l in &outcome.left {
        eprintln!("prom fmt: left as it is, {l}");
    }
    let n = outcome.changed.len();
    if n == 0 && outcome.left.is_empty() {
        println!("nothing to rewrite");
    }
    if check && (n > 0 || !outcome.left.is_empty()) {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
