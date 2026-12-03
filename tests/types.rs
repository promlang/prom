//! The types the checker gives lowering (spec/typed.md §2.1, PROM-52).
//!
//! - Every flow of every program of the repository (`examples/`,
//!   `tests/fixtures/`, `selfhost/`, `bench/`) is lowered. In a debug build
//!   lowering checks, at every type it asks for, that the checker's type is
//!   never weaker than the one lowering inferred before it had them
//!   (`ir.rs`, `Lower::cross`); a weaker one panics, naming the flow and the
//!   place. The same again on the trees of the parser written in prom, whose
//!   types the Rust checker works out without its diagnostics (what
//!   `--selfhost` does). And lowering with the checker's types makes at
//!   least as many typed instructions, in total, as before.
//! - `PROM_TYPES_DUMP` and `PROM_IR_DUMP` of the flows of
//!   `tests/fixtures/typed/lowering.prom` are compared with
//!   `tests/fixtures/typed/lowering.dump` (`PROM_UPDATE_SNAPSHOTS=1` writes
//!   it again).

use prom::check;
use prom::diag::Severity;
use prom::project::{self, Project};
use prom::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use prom::selfhost;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

struct NoAi;

impl Ai for NoAi {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        panic!("lowering asked the AI ({})", req.key.step)
    }
}

/// The projects (folders with a `prom.toml`) and `.prom` files under `dir`.
fn targets(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            if path.join("prom.toml").exists() {
                out.push(path.clone());
            }
            targets(&path, out);
        } else if path.extension().is_some_and(|e| e == "prom") {
            out.push(path);
        }
    }
}

fn every_target() -> Vec<PathBuf> {
    let mut out = vec![];
    for dir in ["examples", "tests/fixtures", "selfhost", "bench"] {
        targets(&root().join(dir), &mut out);
    }
    out
}

/// Whether the Rust checker finds an error in `p` (such a program never
/// runs, so it is never lowered).
fn has_errors(p: &Project, load: &[prom::diag::Diagnostic]) -> bool {
    load.iter().any(|d| d.severity == Severity::Error)
        || check::check(p)
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error)
}

fn add(total: &mut BTreeMap<&'static str, usize>, more: BTreeMap<&'static str, usize>) {
    for (k, n) in more {
        *total.entry(k).or_default() += n;
    }
}

#[test]
fn every_flow_of_the_repository_lowers_with_the_checkers_types() {
    let mut flows = 0;
    let mut programs = 0;
    let (mut now, mut before) = (BTreeMap::new(), BTreeMap::new());
    for target in every_target() {
        let (p, diags) = project::load(&target);
        if has_errors(&p, &diags) {
            continue;
        }
        programs += 1;
        let rt = Runtime::new(&p, &NoAi);
        let (n, typed) = rt.lower_every_flow(false);
        flows += n;
        add(&mut now, typed);
        add(&mut before, rt.lower_every_flow(true).1);
    }
    assert!(programs > 30, "only {programs} programs");
    assert!(flows > 300, "only {flows} flows");
    eprintln!("{programs} programs, {flows} flows");
    eprintln!("typed instructions, with the checker's types: {now:?}");
    eprintln!("typed instructions, with lowering's own types: {before:?}");
    let total = |m: &BTreeMap<&str, usize>| m.values().sum::<usize>();
    assert!(
        total(&now) >= total(&before),
        "fewer typed instructions than before: {now:?} against {before:?}"
    );
    for (k, n) in &before {
        assert!(
            now.get(k).copied().unwrap_or(0) >= *n,
            "fewer {k} than before: {now:?} against {before:?}"
        );
    }
}

/// `--selfhost`: the trees are the prom parser's, and the types are worked
/// out by the Rust checker on them, for lowering only.
#[test]
fn the_prom_parsers_trees_lower_with_the_rust_checkers_types() {
    let mut flows = 0;
    for dir in ["examples", "selfhost"] {
        let mut targets_here = vec![];
        targets(&root().join(dir), &mut targets_here);
        for target in targets_here {
            let (p, doc) = selfhost::load_cached(&target, |_| String::new(), false);
            let doc = doc.unwrap_or_else(|e| panic!("{}: {e}", target.display()));
            if doc["errors"].as_u64() != Some(0) {
                continue;
            }
            let rt = Runtime::new(&p, &NoAi);
            flows += rt.lower_every_flow(false).0;
        }
    }
    assert!(flows > 100, "only {flows} flows");
}

#[test]
fn types_and_ir_dumps_are_the_ones_kept() {
    let dir = root().join("tests/fixtures/typed");
    let file = dir.join("lowering.prom");
    let flows = "totals,narrowed,from_tables,answers";
    let out = Command::new(env!("CARGO_BIN_EXE_prom"))
        .args(["test", "--offline", "--no-cache"])
        .arg(&file)
        .env("PROM_TYPES_DUMP", flows)
        .env("PROM_IR_DUMP", flows)
        // The IR dumped is the dynamic one, which the typed engines lower
        // only for the flows they leave to it.
        .env("PROM_ENGINE", "vm-dyn")
        .env_remove("PROM_INTERP")
        .output()
        .expect("prom runs");
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let got = String::from_utf8(out.stderr).unwrap();
    let kept = dir.join("lowering.dump");
    if std::env::var("PROM_UPDATE_SNAPSHOTS").is_ok_and(|v| v == "1") {
        std::fs::write(&kept, &got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&kept).unwrap_or_default();
    assert!(
        got == want,
        "the dumps changed; if that is meant, run again with PROM_UPDATE_SNAPSHOTS=1\n--- got\n{got}\n--- kept\n{want}"
    );
}
