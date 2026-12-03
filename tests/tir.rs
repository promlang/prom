//! The typed IR (spec/typed.md §2.7, PROM-55).
//!
//! - Every flow of every program of the repository (`examples/`,
//!   `tests/fixtures/`, `selfhost/`, `bench/`) is lowered to TIR and
//!   verified (a flow that does not verify panics, naming it), on the Rust
//!   parser's trees and on the prom parser's (`--selfhost`). How many
//!   instructions are typed, how many cross into `dyn` and how many work on
//!   `dyn` values is printed, with why; the selfhost programs are nearly
//!   all typed.
//! - `PROM_TIR_DUMP` of the flows of `tests/fixtures/typed/tir.prom` is
//!   compared with `tests/fixtures/typed/tir.dump`
//!   (`PROM_UPDATE_SNAPSHOTS=1` writes it again).
//! - Each flow's bridge (§5.3) takes the values a dynamic caller gives as
//!   the runtime does: right ones made typed and given back the same,
//!   wrong or missing ones refused with today's message.

use prom::check;
use prom::diag::Severity;
use prom::project::{self, Project};
use prom::runtime::tir::Counts;
use prom::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use prom::selfhost;
use prom::typed::values::Gen;
use prom::typed::{Layouts, same_value};
use prom::value::Value;
use std::collections::HashMap;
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

/// Whether the Rust checker finds an error in `p` (such a program never
/// runs, so it is never lowered).
fn has_errors(p: &Project, load: &[prom::diag::Diagnostic]) -> bool {
    load.iter().any(|d| d.severity == Severity::Error)
        || check::check(p)
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error)
}

/// Every program of the repository that runs.
fn programs() -> Vec<(PathBuf, Project)> {
    let mut out = vec![];
    for dir in ["examples", "tests/fixtures", "selfhost", "bench"] {
        let mut found = vec![];
        // `selfhost/` is a project itself.
        if root().join(dir).join("prom.toml").exists() {
            found.push(root().join(dir));
        }
        targets(&root().join(dir), &mut found);
        for target in found {
            let (p, diags) = project::load(&target);
            if !has_errors(&p, &diags) {
                out.push((target, p));
            }
        }
    }
    assert!(out.len() > 30, "only {} programs", out.len());
    out
}

fn report(what: &str, c: &Counts) {
    let pct = |n: usize| 100.0 * n as f64 / c.total.max(1) as f64;
    eprintln!(
        "{what}: {} flows, {} instructions: {} typed ({:.1}%), {} boundary ({:.1}%), {} on dyn ({:.1}%)",
        c.flows,
        c.total,
        c.typed,
        pct(c.typed),
        c.boundary,
        pct(c.boundary),
        c.dyn_ops,
        pct(c.dyn_ops)
    );
    if std::env::var("PROM_TIR_KINDS").is_ok() {
        for (k, n) in &c.by_kind {
            eprintln!("    {n:7}  {k}");
        }
    }
    for (k, n) in &c.reasons {
        eprintln!("    {n:7}  {k}");
    }
}

#[test]
fn every_flow_of_the_repository_has_verified_tir() {
    let mut all = Counts::default();
    let mut selfhost = Counts::default();
    let mut count = 0;
    for (target, p) in programs() {
        let rt = Runtime::new(&p, &NoAi);
        let start = std::time::Instant::now();
        let c = rt.tir_every_flow();
        if target == root().join("selfhost") {
            selfhost = c.clone();
            // The types are worked out once per project, before.
            let again = std::time::Instant::now();
            rt.tir_every_flow();
            eprintln!(
                "the selfhost project: TIR of every flow made and verified in {:?} ({:?} with the checker's types)",
                again.elapsed(),
                again - start
            );
        }
        all.add(&c);
        count += 1;
    }
    report(&format!("{count} programs"), &all);
    report("the selfhost project", &selfhost);
    assert!(all.flows > 2000, "only {} flows", all.flows);
    // The front end written in prom is nearly all typed.
    assert!(selfhost.flows > 200, "{selfhost:?}");
    assert!(
        selfhost.typed * 100 >= selfhost.total * 98,
        "the selfhost programs are typed less: {} of {}",
        selfhost.typed,
        selfhost.total
    );
    assert!(
        selfhost.dyn_ops * 100 <= selfhost.total,
        "the selfhost programs work on `dyn` more: {} of {}",
        selfhost.dyn_ops,
        selfhost.total
    );
}

/// `--selfhost`: the trees are the prom parser's, and the types are worked
/// out by the Rust checker on them.
#[test]
fn the_prom_parsers_trees_have_verified_tir() {
    let mut all = Counts::default();
    for dir in ["examples", "selfhost"] {
        let mut found = vec![];
        targets(&root().join(dir), &mut found);
        for target in found {
            let (p, doc) = selfhost::load_cached(&target, |_| String::new(), false);
            let doc = doc.unwrap_or_else(|e| panic!("{}: {e}", target.display()));
            if doc["errors"].as_u64() != Some(0) {
                continue;
            }
            let rt = Runtime::new(&p, &NoAi);
            all.add(&rt.tir_every_flow());
        }
    }
    report("on the prom parser's trees", &all);
    assert!(all.flows > 100, "only {} flows", all.flows);
}

#[test]
fn tir_dumps_are_the_ones_kept() {
    let dir = root().join("tests/fixtures/typed");
    let file = dir.join("tir.prom");
    let flows = "ends,tally,area,classify,kind_of,feel";
    let out = Command::new(env!("CARGO_BIN_EXE_prom"))
        .args(["test", "--offline", "--no-cache"])
        .arg(&file)
        .env("PROM_TIR_DUMP", flows)
        .env_remove("PROM_ENGINE")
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
    let kept = dir.join("tir.dump");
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

#[derive(Default, Debug)]
struct Bridged {
    flows: usize,
    entered: usize,
    refused: usize,
    missing: usize,
}

#[test]
fn bridges_take_values_as_the_runtime_does() {
    let mut c = Bridged::default();
    for (target, p) in programs() {
        let mut rt = Runtime::new(&p, &NoAi);
        let types = rt.types_for_tests();
        let layouts = Layouts::new(types);
        let mut g = Gen::new(&layouts, 7 + c.flows as u64);
        g.outside = false;
        let at = target.display();
        for (m, d, bridge) in rt.bridges() {
            c.flows += 1;
            let prom::ast::Decl::Flow(f) = &p.modules[m].ast.decls[d] else {
                unreachable!("a flow")
            };
            let names: Vec<&str> = bridge.inputs.iter().map(|(n, ..)| n.as_str()).collect();
            if (1..names.len()).any(|i| names[..i].contains(&names[i])) {
                continue;
            }
            // Right values: made typed, and given back the same.
            for _ in 0..4 {
                let given: Vec<Option<Value>> = bridge
                    .inputs
                    .iter()
                    .map(|(_, t, _)| Some(g.value(&layouts, *t)))
                    .collect();
                let typed = bridge
                    .enter(&layouts, &given)
                    .unwrap_or_else(|e| panic!("{at}: flow `{}`: {e}: {given:?}", bridge.flow));
                for (((_, _, schema), v), back) in bridge
                    .inputs
                    .iter()
                    .zip(&given)
                    .zip(bridge.call_out(&typed))
                {
                    let want = match schema {
                        Some(s) => s.conform(v.as_ref().unwrap()).unwrap(),
                        None => v.clone().unwrap(),
                    };
                    assert!(
                        same_value(&back, &want),
                        "{at}: flow `{}`: {want:?} came back as {back:?}",
                        bridge.flow
                    );
                }
                c.entered += 1;
            }
            // What a flow gives, back and forth.
            let result = g.value(&layouts, bridge.gives);
            let x = bridge.back(&layouts, &result).unwrap();
            let y = bridge.back(&layouts, &bridge.leave(&x)).unwrap();
            assert!(x.same(&y), "{at}: flow `{}`: {result:?}", bridge.flow);
            if bridge.inputs.is_empty() {
                continue;
            }
            // An input without a value: today's message.
            let k = bridge.inputs.len() - 1;
            let mut given: Vec<Option<Value>> = bridge
                .inputs
                .iter()
                .map(|(_, t, _)| Some(g.value(&layouts, *t)))
                .collect();
            given[k] = None;
            let e = bridge.enter(&layouts, &given).unwrap_err();
            let by_name: HashMap<String, Value> = bridge
                .inputs
                .iter()
                .zip(&given)
                .filter_map(|((n, ..), v)| v.clone().map(|v| (n.clone(), v)))
                .collect();
            match rt.run(m, f, by_name) {
                Err(Halt::Error(got)) => assert_eq!(got, e, "{at}: flow `{}`", bridge.flow),
                other => panic!(
                    "{at}: flow `{}` ran without an input: {other:?}",
                    bridge.flow
                ),
            }
            c.missing += 1;
            // A wrong value: refused with the message the runtime gives.
            let (name, ty, schema) = &bridge.inputs[0];
            if schema.is_some() {
                let mut given: Vec<Option<Value>> = bridge
                    .inputs
                    .iter()
                    .map(|(_, t, _)| Some(g.value(&layouts, *t)))
                    .collect();
                given[0] = Some(g.bad(&layouts, *ty));
                if let Err(e) = bridge.enter(&layouts, &given) {
                    assert!(e.starts_with(&format!("input `{name}`: ")), "{at}: {e}");
                    c.refused += 1;
                }
            }
        }
    }
    eprintln!("{c:?}");
    assert!(
        c.entered > 1000 && c.missing > 200 && c.refused > 100,
        "{c:?}"
    );
}
