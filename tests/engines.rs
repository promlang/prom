//! The engines that run flows give the same results: the virtual machine
//! (the default, `src/runtime/vm.rs`), the tree interpreter
//! (`PROM_INTERP=tree`, `src/runtime/code.rs`) and, where it is built in,
//! the experimental native engine (`PROM_ENGINE=native`,
//! `src/runtime/native/`).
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
//! All must agree exactly, byte for byte, and the checker written in prom
//! must agree with the Rust one. The virtual machine and the native engine
//! must also give the same document of the checker written in prom for
//! every checker input: each `.prom` file under `examples/`,
//! `tests/fixtures/` and `selfhost/`, and each folder that holds one. The engine is chosen for the whole process,
//! so everything runs in one test.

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
fn the_engines_agree() {
    let mut all = vec![];
    targets(&root().join("examples"), &mut all);
    targets(&root().join("tests/fixtures/offline"), &mut all);
    all.push(root().join("selfhost"));
    assert!(all.len() > 10, "found only {} targets", all.len());

    let run_all = |engine: Engine| {
        Engine::set_default(engine);
        all.iter().map(|t| results(t)).collect::<Vec<_>>()
    };
    let mut engines = vec![("tree", run_all(Engine::Tree))];
    if Engine::native_available() {
        let before = prom::runtime::native_stats();
        engines.push(("native", run_all(Engine::Native)));
        let after = prom::runtime::native_stats();
        // The native engine really ran: it compiled flows.
        assert!(
            after.native_flows > before.native_flows,
            "the native engine compiled nothing"
        );
    }
    let vm = run_all(Engine::Vm);
    Engine::set_default(Engine::Vm);
    if Engine::native_available() {
        selfhost::on_large_stack(every_checker_input_agrees);
    }

    let mut differ = vec![];
    for (i, (target, (v, doc))) in all.iter().zip(&vm).enumerate() {
        for (name, results) in &engines {
            let (other, _) = &results[i];
            if other != v {
                differ.push(format!(
                    "{}:\n--- {name}\n{other}\n--- vm\n{v}",
                    target.display()
                ));
            }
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

/// Every checker input: each `.prom` file under `examples/`,
/// `tests/fixtures/` and `selfhost/`, and each folder that holds one.
fn checker_inputs() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        entries.sort();
        let mut has_prom = false;
        for path in entries {
            let hidden = path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'));
            if hidden {
                continue;
            }
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "prom") {
                has_prom = true;
                out.push(path);
            }
        }
        if has_prom || dir.join("prom.toml").is_file() {
            out.push(dir.to_path_buf());
        }
    }
    let mut out = vec![];
    for dir in ["examples", "tests/fixtures", "selfhost"] {
        walk(&root().join(dir), &mut out);
    }
    out
}

/// The document of the checker written in prom for every checker input,
/// under the virtual machine and the native engine: the same, byte for byte.
fn every_checker_input_agrees() {
    let inputs = checker_inputs();
    assert!(inputs.len() > 80, "found only {} inputs", inputs.len());
    // A file met before is lexed and parsed once per engine, as by
    // `tests/selfhost_checker.rs`.
    let documents = |engine: Engine| {
        Engine::set_default(engine);
        let mut session = selfhost::Session::new();
        inputs
            .iter()
            .map(|t| {
                let (p, earlier, _) = project::load_apart(t);
                match session.check(&p, &earlier, ".") {
                    Ok(doc) => check_json::write_document(&doc),
                    Err(e) => format!("the prom checker failed: {e}"),
                }
            })
            .collect::<Vec<_>>()
    };
    let native = documents(Engine::Native);
    let vm = documents(Engine::Vm);
    Engine::set_default(Engine::Vm);
    let differ: Vec<String> = inputs
        .iter()
        .zip(native.iter().zip(&vm))
        .filter(|(_, (n, v))| n != v)
        .map(|(t, (n, v))| format!("{}:\n--- native\n{n}\n--- vm\n{v}", t.display()))
        .collect();
    assert!(
        differ.is_empty(),
        "the native engine and the virtual machine disagree on {} checker input(s):\n{}",
        differ.len(),
        differ.join("\n")
    );
}
