//! The two engines that run flows give the same results: the virtual
//! machine (the default, `src/runtime/vm.rs`) and the tree interpreter
//! (`PROM_INTERP=tree`, `src/runtime/code.rs`).
//!
//! For every project and `.prom` file under `examples/` and
//! `tests/fixtures/offline/`, and for `selfhost/`, each engine runs:
//!
//! - the tests, offline (`prom test --offline`): each outcome, failure
//!   messages included;
//! - the checker written in prom (`prom check --selfhost`): the whole
//!   document of `prom check --json`, which the prom lexer, parser and
//!   checker build by running thousands of flows.
//!
//! Both must agree exactly, and the checker written in prom must agree with
//! the Rust one. The engine is chosen for the whole process, so everything
//! runs in one test.

use prom::check_json;
use prom::project;
use prom::runtime::Engine;
use prom::selfhost;
use prom::testing::{self, Outcome};
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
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

/// What one engine gives for `target`, as text: the outcome of each test,
/// then the document of `prom check --selfhost --json`; and that document.
fn results(target: &Path) -> (String, Option<serde_json::Value>) {
    let mut out = String::new();
    let (p, _) = project::load(target);
    for r in testing::run_tests(&p, None) {
        let outcome = match r.outcome {
            Outcome::Pass => "pass".to_string(),
            Outcome::Fail(why) => format!("fail: {why}"),
            Outcome::Skipped(why) => format!("skipped: {why}"),
        };
        out.push_str(&format!("test {} {:?}: {outcome}\n", r.module, r.name));
    }
    let (_, doc) = selfhost::check(target, |_| ".".to_string());
    match doc {
        Ok(doc) => {
            out.push_str(&check_json::write_document(&doc));
            (out, Some(doc))
        }
        Err(e) => {
            out.push_str(&format!("the prom checker failed: {e}\n"));
            (out, None)
        }
    }
}

#[test]
fn the_vm_and_the_tree_interpreter_agree() {
    let mut all = vec![];
    targets(&root().join("examples"), &mut all);
    targets(&root().join("tests/fixtures/offline"), &mut all);
    all.push(root().join("selfhost"));
    assert!(all.len() > 10, "found only {} targets", all.len());

    let run_all = |engine: Engine| {
        Engine::set_default(engine);
        all.iter().map(|t| results(t)).collect::<Vec<_>>()
    };
    let tree = run_all(Engine::Tree);
    let vm = run_all(Engine::Vm);
    Engine::set_default(Engine::Vm);

    let mut differ = vec![];
    for ((target, (t, _)), (v, doc)) in all.iter().zip(&tree).zip(&vm) {
        if t != v {
            differ.push(format!("{}:\n--- tree\n{t}\n--- vm\n{v}", target.display()));
        }
        // The checker written in prom agrees with the Rust one, too.
        let rust = serde_json::from_str(&check_json::json(&check_json::run(target), ".")).unwrap();
        let doc = doc
            .as_ref()
            .unwrap_or_else(|| panic!("{}: {v}", target.display()));
        if let Some(diff) = selfhost::differences(&rust, doc) {
            panic!(
                "{}: the prom checker disagrees with the Rust checker:\n{diff}",
                target.display()
            );
        }
    }
    assert!(
        differ.is_empty(),
        "the engines disagree on {} target(s):\n{}",
        differ.len(),
        differ.join("\n")
    );
}
