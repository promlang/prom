//! The engines that run flows give the same results: the typed virtual
//! machine (`PROM_ENGINE=vm`, `src/runtime/tvm.rs`, which counts the blocks
//! of each run here: a run that leaves one, or frees one twice, panics),
//! typed native code (`PROM_ENGINE=native`, the default where it is built
//! in, `src/runtime/tvm/tnative.rs`, blocks counted too), and every flow
//! lowered with every value `dyn` (`prom::runtime::every_flow_dyn`, as the
//! flows the typed engines do not run typed are: the lowering that does
//! not trust the checker's types). The tree interpreter (`PROM_ENGINE=tree`)
//! was compared here too until it was removed after prom 0.17, and the
//! dynamic virtual machine and native engine (`vm-dyn`, `native-dyn`) were
//! the reference until they were removed after it (PROM-157).
//!
//! For every project and `.prom` file under `examples/` and
//! `tests/fixtures/offline/`, and for `selfhost/`, each engine runs:
//!
//! - the tests, offline (`prom test --offline`): each outcome, failure
//!   messages included;
//! - the checker written in prom (`prom check --selfhost`): the whole
//!   document of `prom check --json`, which the prom lexer, parser and
//!   checker build by running thousands of flows;
//! - the tests again, on the trees of the parser written in prom
//!   (`prom test --selfhost`), which must give the same outcomes.
//!
//! All must agree exactly, byte for byte. Every engine must also give the
//! same document of the checker written in prom for every checker input: each `.prom` file under `examples/`, `tests/fixtures/`
//! and `selfhost/`, and each folder that holds one. The engine is chosen
//! for the whole process, so everything runs in one test. The native
//! engine runs twice, with a cache of compiled code: compiling, then
//! loading each flow from the cache. What the tests and the checker give
//! is also held to what was kept (the fixtures' expected outcomes,
//! `tests/selfhost_checker.rs`).
//!
//! In processes of their own: executables made by `prom build` do what
//! `prom run` does, for the flow of each test of each example and fixture;
//! `prom run` does the same on each engine as with every value `dyn`; and
//! the caches of native code (`native/` in the store) are used, repaired
//! when damaged, and left alone with `--no-cache`.

use prom::check_json;
use prom::project;
use prom::runtime::Engine;
use prom::selfhost;
use prom::testing::{self, Outcome};
use std::path::{Path, PathBuf};

mod common;
use common::TempDir;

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
        // Its tests run `prom` itself (`program path`), which in this test
        // binary is not prom: `processes_on_every_engine` runs them.
        if path.ends_with("offline/processes") {
            continue;
        }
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

/// The outcome of each test of a project, offline, as text.
fn test_outcomes(p: &project::Project) -> String {
    let mut out = String::new();
    for r in testing::run_tests(p, None) {
        let outcome = match r.outcome {
            Outcome::Pass => "pass".to_string(),
            Outcome::Fail(why) => format!("fail: {why}"),
            Outcome::Skipped(why) => format!("skipped: {why}"),
        };
        out.push_str(&format!("test {} {:?}: {outcome}\n", r.module, r.name));
    }
    out
}

/// What one engine gives for `target`, as text: the outcome of each test,
/// then the document of `prom check --selfhost --json`; and that document.
/// The tests give the same outcomes when the project is read by the front
/// end written in prom (`prom test --selfhost`), on the prom parser's trees.
fn results(target: &Path) -> (String, Option<serde_json::Value>) {
    let (p, _) = project::load(target);
    let mut out = test_outcomes(&p);
    let (from_prom, doc) = selfhost::load_cached(target, |_| ".".to_string(), false);
    if doc.is_ok() {
        assert_eq!(
            test_outcomes(&from_prom),
            out,
            "{}: the tests on the trees of the parser written in prom",
            target.display()
        );
    }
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
    // The typed virtual machine, its blocks counted (debug builds).
    prom::runtime::count_blocks(true);
    let mut engines = vec![("vm", run_all(Engine::Vm))];
    if Engine::native_available() {
        prom::runtime::compile_in_background(false);
        // Its compiled code (spec/typed.md §6.2.1), blocks counted too; twice,
        // with a cache of compiled code: compiled, then found there.
        let cache = scratch("engines-typed-cache");
        prom::runtime::set_native_cache(Some(&cache));
        let before = prom::runtime::native_stats();
        engines.push(("native", run_all(Engine::Native)));
        let cold = prom::runtime::native_stats();
        engines.push(("native, from the cache", run_all(Engine::Native)));
        let warm = prom::runtime::native_stats();
        prom::runtime::set_native_cache(None);
        let _ = std::fs::remove_dir_all(&cache);
        assert!(
            cold.native_flows > before.native_flows,
            "the typed native engine compiled nothing"
        );
        let flows = warm.native_flows - cold.native_flows;
        let found = warm.cached_flows - cold.cached_flows;
        assert!(
            flows > 0 && found == flows,
            "typed native code: {found} of {flows} flow(s) found in the cache"
        );
    }
    // Every flow with every value `dyn`, on the typed virtual machine.
    prom::runtime::every_flow_dyn(true);
    engines.push(("every value dyn", run_all(Engine::Vm)));
    prom::runtime::every_flow_dyn(false);
    prom::runtime::count_blocks(false);
    let vm = engines.remove(0).1;
    Engine::set_default(Engine::Vm);
    selfhost::on_large_stack(every_checker_input_agrees);

    let mut differ = vec![];
    // What the checker written in prom gives, on whatever engine, is
    // compared with what was kept by `tests/selfhost_checker.rs`; here the
    // engines are compared with each other.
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
        assert!(doc.is_some(), "{}: {v}", target.display());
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
/// under each engine (`vm`, `native`, and every value `dyn`): the same,
/// byte for byte.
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
    let mut others = vec![];
    prom::runtime::count_blocks(true);
    let vm = documents(Engine::Vm);
    if Engine::native_available() {
        prom::runtime::compile_in_background(false);
        others.push(("native", documents(Engine::Native)));
    }
    prom::runtime::every_flow_dyn(true);
    others.push(("every value dyn", documents(Engine::Vm)));
    prom::runtime::every_flow_dyn(false);
    prom::runtime::count_blocks(false);
    Engine::set_default(Engine::Vm);
    for (name, docs) in &others {
        let differ: Vec<String> = inputs
            .iter()
            .zip(docs.iter().zip(&vm))
            .filter(|(_, (n, v))| n != v)
            .map(|(t, (n, v))| format!("{}:\n--- {name}\n{n}\n--- vm\n{v}", t.display()))
            .collect();
        assert!(
            differ.is_empty(),
            "{name} and the typed virtual machine disagree on {} checker input(s):\n{}",
            differ.len(),
            differ.join("\n")
        );
    }
}

// ----- `prom build` and the cache of native code -----

/// A folder of its own under the system's temporary folder, empty.
/// The project a file is in: the nearest folder above it with a
/// `prom.toml`, or its own folder.
fn project_root(file: &Path) -> PathBuf {
    let folder = file.parent().unwrap();
    folder
        .ancestors()
        .find(|d| d.join("prom.toml").is_file())
        .unwrap_or(folder)
        .to_path_buf()
}

fn scratch(name: &str) -> TempDir {
    TempDir::new(&format!("prom-engines-{name}"))
}

/// What a run printed and how it ended.
#[derive(Debug, PartialEq)]
struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn ran(out: std::process::Output) -> Ran {
    Ran {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: without_times(&String::from_utf8_lossy(&out.stderr)),
    }
}

/// `text` with each time in milliseconds (`12 ms`) written `N ms`, and
/// the note on what the native engine did left out.
fn without_times(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines().filter(|l| !l.starts_with("native: ")) {
        let words: Vec<&str> = line.split(' ').collect();
        let mut kept = vec![];
        for (i, w) in words.iter().enumerate() {
            let is_ms = words.get(i + 1) == Some(&"ms");
            if is_ms && !w.is_empty() && w.chars().all(|c| c.is_ascii_digit()) {
                kept.push("N");
            } else {
                kept.push(w);
            }
        }
        out.push_str(&kept.join(" "));
        out.push('\n');
    }
    out
}

/// A provider (spec/providers.md) that answers each question with the
/// answer pretended for its step in `FAKE_ANSWERS` (a file of
/// `step<TAB>json` lines: the first for the first time the step is asked,
/// and so on; past the last one, it fails), else with the first option the
/// schema allows, else with a text. It counts in the folder `FAKE_STATE`.
#[cfg(unix)]
const FAKE_PROVIDER: &str = r#"#!/bin/sh
case "$1" in ready) exit 0 ;; prices) exit 1 ;; esac
req=$(cat)
step=$(printf '%s' "$req" | sed -n 's/.*"step":"\([^"]*\)".*/\1/p')
count="$FAKE_STATE/$(printf '%s' "$step" | tr -c 'A-Za-z0-9' '_')"
n=$(cat "$count" 2>/dev/null || echo 0)
n=$((n + 1))
echo "$n" > "$count"
total=$(cat "$FAKE_STATE/all" 2>/dev/null || echo 0)
echo $((total + 1)) > "$FAKE_STATE/all"
if [ "$total" -gt 100 ]; then echo "too many questions" >&2; exit 1; fi
has=$(awk -F '\t' -v s="$step" '$1 == s { k++ } END { print k + 0 }' "$FAKE_ANSWERS")
if [ "$has" -gt 0 ]; then
  ans=$(awk -F '\t' -v s="$step" -v n="$n" '$1 == s { k++; if (k == n) { print $2; exit } }' "$FAKE_ANSWERS")
  if [ -z "$ans" ]; then echo "no more answers for $step" >&2; exit 1; fi
else
  first=$(printf '%s' "$req" | sed -n 's/.*"enum":\["\([^"]*\)".*/\1/p')
  if [ -n "$first" ]; then ans="\"$first\""; else ans='"a made-up answer"'; fi
fi
printf '{"answer":%s,"usage":{"input_tokens":3,"output_tokens":2}}\n' "$ans"
"#;

/// A folder holding [`FAKE_PROVIDER`] under the names `auto` looks for.
#[cfg(unix)]
fn fake_providers(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    for name in ["anthropic", "claude-code"] {
        let f = dir.join(format!("prom-provider-{name}"));
        std::fs::write(&f, FAKE_PROVIDER).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// A command run with only the providers in `providers` and the system's
/// tools, and none of the variables that change how prom runs.
fn isolated(program: &Path, providers: &Path) -> std::process::Command {
    let mut c = std::process::Command::new(program);
    for var in [
        "PROM_ENGINE",
        "PROM_INTERP",
        "PROM_NATIVE_STATS",
        "PROM_EVERY_FLOW_DYN",
        "ANTHROPIC_API_KEY",
    ] {
        c.env_remove(var);
    }
    c.env("PATH", "/usr/bin:/bin")
        .env("PROM_PROVIDERS", providers)
        .env("NO_COLOR", "1");
    c
}

fn prom_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_prom"))
}

/// The runtime library `prom build` links against (see
/// [`common::runtime_lib`]), if `prom build` can run here: the native engine
/// is built in, the system has a C compiler to link with, and the sources
/// have not changed since prom was built.
#[cfg(unix)]
fn can_build() -> Option<common::RuntimeLib> {
    if !Engine::native_available() {
        eprintln!("skipped: no native engine in this build");
        return None;
    }
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    if std::process::Command::new(&cc)
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipped: no C compiler (`{cc}`) to link with");
        return None;
    }
    common::runtime_lib(&prom_exe()).unwrap()
}

/// One run to compare: a flow of a file, its inputs as JSON, and the
/// answers its test pretends (lines for [`FAKE_PROVIDER`]).
struct Case {
    file: PathBuf,
    flow: String,
    input: String,
    answers: String,
    name: String,
}

/// A run for each test of each example and fixture whose flow, inputs and
/// pretended answers can be read from it.
fn cases() -> Vec<Case> {
    let mut all = vec![];
    targets(&root().join("examples"), &mut all);
    targets(&root().join("tests/fixtures/offline"), &mut all);
    let mut out = vec![];
    let mut seen = std::collections::HashSet::new();
    for target in all {
        let (p, _) = project::load(&target);
        let modules: Vec<usize> = match p.entry {
            Some(m) => vec![m],
            None => (0..p.modules.len()).collect(),
        };
        for m in modules {
            for d in &p.modules[m].decls().decls {
                let prom::decls::Decl::Test(t) = d else {
                    continue;
                };
                let Ok(plan) = testing::plan(&p, m, t) else {
                    continue;
                };
                let file = p.modules[m].path.clone();
                if !seen.insert((file.clone(), t.name.clone())) {
                    continue;
                }
                let input = serde_json::Value::Object(
                    plan.inputs
                        .iter()
                        .map(|(k, v)| (k.clone(), v.to_json()))
                        .collect(),
                )
                .to_string();
                let mut answers = String::new();
                let mut keys: Vec<_> = plan.answers.iter().collect();
                keys.sort_by_key(|(k, _)| (k.flow.clone(), k.step.clone()));
                for (k, vs) in keys {
                    for v in vs {
                        answers.push_str(&format!("{}.{}\t{}\n", k.flow, k.step, v.to_json()));
                    }
                }
                out.push(Case {
                    file,
                    flow: plan.flow.name.clone(),
                    input,
                    answers,
                    name: t.name.clone(),
                });
            }
        }
    }
    out
}

/// Runs `cmd` with the case's answers, counting from zero.
fn run_case(cmd: std::process::Command, case: &Case, state: &Path) -> Ran {
    ran(run_raw(cmd, case, state))
}

fn run_raw(mut cmd: std::process::Command, case: &Case, state: &Path) -> std::process::Output {
    let _ = std::fs::remove_dir_all(state);
    std::fs::create_dir_all(state).unwrap();
    let answers = state.join("answers.tsv");
    std::fs::write(&answers, &case.answers).unwrap();
    cmd.env("FAKE_ANSWERS", &answers).env("FAKE_STATE", state);
    cmd.output().expect("runs")
}

/// `prom build` makes an executable that does what `prom run` does on the
/// typed virtual machine: for each test of each example and fixture, its flow,
/// built and run with the test's inputs and a provider answering what the
/// test pretends, gives the same output, messages and exit code, byte for
/// byte; and its trace has the same content.
#[cfg(unix)]
#[test]
fn built_executables_agree_with_prom_run() {
    let Some(runtime) = can_build() else {
        return;
    };
    let rt = &runtime.path;
    let dir = scratch("build");
    let providers = dir.join("providers");
    std::fs::create_dir_all(&providers).unwrap();
    fake_providers(&providers);
    let cases = cases();
    assert!(cases.len() > 15, "found only {} cases", cases.len());

    // One executable for each flow, built in parallel from the typed IR
    // (spec/typed.md §6.2.1).
    let mut flows: Vec<(PathBuf, String)> = cases
        .iter()
        .map(|c| (c.file.clone(), c.flow.clone()))
        .collect();
    flows.sort();
    flows.dedup();
    let builds: Vec<usize> = (0..flows.len()).collect();
    let out_of = |i: usize| dir.join(format!("program-{i}"));
    // As many at a time as there are processors: each link of the runtime
    // library (a debug build) takes hundreds of MB, which a runner with many
    // builds at once runs out of.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(builds.len());
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(&i) = builds.get(k) else {
                        break;
                    };
                    let (file, flow) = &flows[i];
                    let r = std::process::Command::new(prom_exe())
                        .arg("build")
                        .arg(file)
                        .args(["--flow", flow, "-o"])
                        .arg(out_of(i))
                        .env("NO_COLOR", "1")
                        .env("PROM_RT_LIB", rt)
                        .output()
                        .unwrap();
                    assert!(
                        r.status.success(),
                        "prom build {} --flow {flow}: {}",
                        file.display(),
                        String::from_utf8_lossy(&r.stderr)
                    );
                }
            });
        }
    });
    let exes: Vec<PathBuf> = builds.iter().map(|&i| out_of(i)).collect();
    let exe_of = |case: &Case| {
        let at = flows
            .iter()
            .position(|(f, n)| *f == case.file && *n == case.flow)
            .unwrap();
        exes[at].clone()
    };

    let mut differ = vec![];
    let (mut native, mut finished) = (0, 0);
    for (i, case) in cases.iter().enumerate() {
        let state = dir.join(format!("state-{i}"));
        let mut run = isolated(&prom_exe(), &providers);
        run.arg("run")
            .arg(&case.file)
            .args(["--flow", &case.flow, "--input", &case.input, "--no-trace"])
            .env("PROM_ENGINE", "vm");
        let want = run_case(run, case, &state);
        finished += usize::from(want.code == Some(0));
        let mut exe = isolated(&exe_of(case), &providers);
        // The executable carries what the front end written in prom made
        // of its project, and runs no checker at start (spec/typed.md
        // §6.58). Started in its project's folder, it works on the disk
        // there, as `prom run` does (spec/system.md §8, *As built (S5)*).
        exe.current_dir(project_root(&case.file))
            .args(["--input", &case.input, "--no-trace"])
            .env("PROM_NATIVE_STATS", "1")
            .env("PROM_TYPES_STRICT", "1");
        let out = run_raw(exe, case, &state);
        // The executable ran compiled code, not only the virtual machine.
        if compiled(&String::from_utf8_lossy(&out.stderr)).0 > 0 {
            native += 1;
        }
        let got = ran(out);
        if got != want {
            differ.push(format!(
                "{} {:?} (flow {}):\n--- prom build\n{got:?}\n--- prom run\n{want:?}",
                case.file.display(),
                case.name,
                case.flow
            ));
        }
    }
    assert!(
        native > cases.len() / 2,
        "only {native} run(s) of compiled code"
    );
    eprintln!(
        "{} run(s) of {} executable(s) compared ({finished} finished); {native} ran compiled code",
        cases.len(),
        exes.len()
    );
    assert!(
        differ.is_empty(),
        "prom build and prom run disagree on {} of {} run(s):\n{}",
        differ.len(),
        cases.len(),
        differ.join("\n")
    );

    // The trace: saved where the program runs, with the same content but
    // for the times.
    let case = cases
        .iter()
        .find(|c| c.file.ends_with("support/support.prom"))
        .expect("a test of examples/support");
    let project = case.file.parent().unwrap().to_path_buf();
    let traces = project.join(".prom-traces");
    let trace_of = |mut cmd: std::process::Command| {
        let before: Vec<PathBuf> = files_in(&traces);
        cmd.current_dir(&project);
        let r = run_case(cmd, case, &dir.join("state-trace"));
        let new: Vec<PathBuf> = files_in(&traces)
            .into_iter()
            .filter(|f| !before.contains(f))
            .collect();
        assert_eq!(new.len(), 1, "one trace: {r:?}");
        let text = std::fs::read_to_string(&new[0]).unwrap();
        let _ = std::fs::remove_file(&new[0]);
        let mut json: serde_json::Value = serde_json::from_str(&text).unwrap();
        forget_times(&mut json);
        (r, json)
    };
    let mut run = isolated(&prom_exe(), &providers);
    run.arg("run")
        .arg(&case.file)
        .args(["--flow", &case.flow, "--input", &case.input])
        .env("PROM_ENGINE", "vm");
    let (want, want_trace) = trace_of(run);
    let mut exe = isolated(&exe_of(case), &providers);
    exe.args(["--input", &case.input]);
    let (got, got_trace) = trace_of(exe);
    assert_eq!(
        without_trace_line(&got.stderr),
        without_trace_line(&want.stderr)
    );
    assert_eq!((&got.code, &got.stdout), (&want.code, &want.stdout));
    assert_eq!(got_trace, want_trace);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `prom run` on the typed engines (`vm`, and `native` where it is built in)
/// does what it does with every value `dyn` (`PROM_EVERY_FLOW_DYN=1`, the
/// lowering that does not trust the checker's types; the dynamic virtual
/// machine until prom 0.17): for the flow of each test of each example and
/// fixture, with the test's inputs and a provider answering what the test
/// pretends, the same output, messages and exit code, byte for byte, and a
/// trace with the same content (spec/typed.md §6.6, §6.74).
#[cfg(unix)]
#[test]
fn typed_runs_agree_with_every_value_dyn() {
    let dir = scratch("typed-runs");
    let providers = dir.join("providers");
    std::fs::create_dir_all(&providers).unwrap();
    fake_providers(&providers);
    let cases = cases();
    assert!(cases.len() > 15, "found only {} cases", cases.len());
    let run = |engine: &str, case: &Case, state: &Path, trace: bool| {
        let project = case.file.parent().unwrap().to_path_buf();
        let traces = project.join(".prom-traces");
        let before = files_in(&traces);
        let mut cmd = isolated(&prom_exe(), &providers);
        cmd.current_dir(&project)
            .arg("run")
            .arg(&case.file)
            .args(["--flow", &case.flow, "--input", &case.input])
            .env("PROM_NATIVE_BACKGROUND", "0");
        match engine {
            "every value dyn" => cmd.env("PROM_ENGINE", "vm").env("PROM_EVERY_FLOW_DYN", "1"),
            _ => cmd.env("PROM_ENGINE", engine),
        };
        if !trace {
            cmd.arg("--no-trace");
        }
        let r = run_case(cmd, case, state);
        let new: Vec<PathBuf> = files_in(&traces)
            .into_iter()
            .filter(|f| !before.contains(f))
            .collect();
        let json = new.first().map(|f| {
            let mut j: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap();
            forget_times(&mut j);
            j
        });
        for f in new {
            let _ = std::fs::remove_file(f);
        }
        (
            Ran {
                stderr: without_trace_line(&r.stderr),
                ..r
            },
            json,
        )
    };
    let mut differ = vec![];
    let mut finished = 0;
    for (i, case) in cases.iter().enumerate() {
        let state = dir.join(format!("state-{i}"));
        // With traces for the first few, without for the others.
        let trace = i < 12;
        let want = run("every value dyn", case, &state, trace);
        finished += usize::from(want.0.code == Some(0));
        let mut engines = vec!["vm"];
        if Engine::native_available() {
            engines.push("native");
        }
        for engine in engines {
            let got = run(engine, case, &state, trace);
            if got != want {
                differ.push(format!(
                    "{} {:?} (flow {}):\n--- {engine}\n{got:?}\n--- every value dyn\n{want:?}",
                    case.file.display(),
                    case.name,
                    case.flow
                ));
            }
        }
    }
    eprintln!("{} run(s) compared ({finished} finished)", cases.len());
    assert!(
        differ.is_empty(),
        "the typed engines and every value `dyn` disagree on {} of {} run(s):\n{}",
        differ.len(),
        cases.len(),
        differ.join("\n")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Values given from outside (`prom run --input`) that hold fields a closed
/// record type does not declare (spec/typed.md §6.35): the typed engines
/// run such a run with every value `dyn` (§6.74), and every engine gives
/// what the dynamic virtual machine gave until prom 0.17, those fields
/// kept; values of the very fields, of another shape, and given to open
/// types too.
#[test]
fn closed_types_given_more_fields_from_outside() {
    let dir = scratch("closed");
    let providers = dir.join("providers");
    std::fs::create_dir_all(&providers).unwrap();
    let file = dir.join("closed.prom");
    std::fs::copy(root().join("tests/fixtures/offline/closed.prom"), &file).unwrap();
    let runs = [
        (
            "swap",
            r#"{"p": {"first": {"x": 1, "y": 2, "z": 9}, "second": {"x": 3, "y": 4}, "label": "q", "note": "kept"}}"#,
            (
                0,
                "{\n  \"first\": {\n    \"x\": 3,\n    \"y\": 4\n  },\n  \"label\": \"q\",\n  \"note\": \"kept\",\n  \"second\": {\n    \"x\": 1,\n    \"y\": 2,\n    \"z\": 9\n  }\n}\n",
                "",
            ),
        ),
        (
            "swap",
            r#"{"p": {"first": {"x": 1, "y": 2}, "second": {"x": 3, "y": 4}, "label": "q"}}"#,
            (
                0,
                "{\n  \"first\": {\n    \"x\": 3,\n    \"y\": 4\n  },\n  \"label\": \"q\",\n  \"second\": {\n    \"x\": 1,\n    \"y\": 2\n  }\n}\n",
                "",
            ),
        ),
        (
            "swap",
            r#"{"p": {"first": 1, "second": {"x": 3, "y": 4}, "label": "q", "note": "kept"}}"#,
            (1, "", "error: input `p`: first: expected point, got 1\n"),
        ),
        (
            "sum_points",
            r#"{"ps": [{"x": 1, "y": 2}, {"x": 3, "y": 4, "z": 5}]}"#,
            (0, "10\n", ""),
        ),
        (
            "pick",
            r#"{"ps": [{"first": {"x": 1, "y": 2}, "second": {"x": 3, "y": 4}, "label": "a", "more": [1]}], "at": 1}"#,
            (
                0,
                "{\n  \"first\": {\n    \"x\": 1,\n    \"y\": 2\n  },\n  \"label\": \"a\",\n  \"more\": [\n    1\n  ],\n  \"second\": {\n    \"x\": 3,\n    \"y\": 4\n  }\n}\n",
                "",
            ),
        ),
        (
            "pick",
            r#"{"ps": [{"first": {"x": 1, "y": 2}, "second": {"x": 3, "y": 4}, "label": "a", "more": [1]}], "at": 2}"#,
            (1, "", "error: there is no item 2: the list has 1 item\n"),
        ),
        (
            "weigh",
            r#"{"t": {"name": "z", "weight": 1, "extra": {"deep": [1, 2]}}}"#,
            (
                0,
                "{\n  \"extra\": {\n    \"deep\": [\n      1,\n      2\n    ]\n  },\n  \"name\": \"z\",\n  \"weight\": 2\n}\n",
                "",
            ),
        ),
    ];
    let mut engines = vec!["vm"];
    if Engine::native_available() {
        engines.push("native");
    }
    let mut differ = vec![];
    for (flow, input, (code, stdout, stderr)) in runs {
        let run = |engine: &str| {
            let mut c = isolated(&prom_exe(), &providers);
            c.arg("run")
                .arg(&file)
                .args(["--flow", flow, "--input", input, "--no-trace", "--no-cache"])
                .env("PROM_ENGINE", engine)
                .env("PROM_NATIVE_BACKGROUND", "0");
            ran(c.output().unwrap())
        };
        let want = Ran {
            code: Some(code),
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        };
        for engine in &engines {
            let got = run(engine);
            if got != want {
                differ.push(format!(
                    "{flow} {input} on {engine}:\n{got:?}\n--- want\n{want:?}"
                ));
            }
        }
    }
    assert!(differ.is_empty(), "{}", differ.join("\n"));
    let _ = std::fs::remove_dir_all(&dir);
}

fn files_in(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|r| r.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

/// The `trace: <file>` line left out (the file is named by the time).
#[cfg(unix)]
fn without_trace_line(text: &str) -> String {
    text.lines()
        .filter(|l| !l.starts_with("trace: "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The times of a trace left out.
#[cfg(unix)]
fn forget_times(j: &mut serde_json::Value) {
    match j {
        serde_json::Value::Object(o) => {
            for k in ["started", "ended", "millis"] {
                o.remove(k);
            }
            o.values_mut().for_each(forget_times);
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(forget_times),
        _ => {}
    }
}

/// From the note `PROM_NATIVE_STATS` prints: how many flows were compiled,
/// and how many of them were found in the cache.
fn compiled(stderr: &str) -> (usize, usize) {
    let line = stderr
        .lines()
        .find(|l| l.starts_with("native: "))
        .unwrap_or_else(|| panic!("no note of the native engine in {stderr}"));
    let num = |s: &str| s.trim_start_matches('(').parse::<usize>().unwrap();
    let words: Vec<&str> = line.split(' ').collect();
    (num(words[1]), num(words[4]))
}

/// The cache of native code (`native/` in the store): a second run finds
/// every flow compiled there and gives the same output; an entry that was
/// damaged is compiled again and written again; `--no-cache` neither reads
/// nor writes it.
#[test]
fn compiled_code_is_cached() {
    if !Engine::native_available() {
        return;
    }
    let dir = scratch("native-cache");
    let src = std::fs::read_to_string(root().join("tests/fixtures/offline/values.prom")).unwrap();
    let file = dir.join("values.prom");
    std::fs::write(&file, src).unwrap();
    let providers = dir.join("providers");
    std::fs::create_dir_all(&providers).unwrap();
    let input = r#"{"n": 300}"#;
    let run = |more: &[&str]| {
        let mut c = isolated(&prom_exe(), &providers);
        c.arg("run")
            .arg(&file)
            .args(["--flow", "down", "--input", input, "--no-trace"])
            .args(more)
            .env("PROM_NATIVE_STATS", "1")
            .env("PROM_NATIVE_BACKGROUND", "0")
            .env("PROM_CACHE_DIR", dir.join(".user"))
            .arg("--native");
        let out = c.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        (ran(out), compiled(&stderr))
    };
    let mut vm = isolated(&prom_exe(), &providers);
    vm.arg("run")
        .arg(&file)
        .args(["--flow", "down", "--input", input, "--no-trace"])
        .env("PROM_ENGINE", "vm");
    let want = ran(vm.output().unwrap());
    assert_eq!(want.code, Some(0), "{want:?}");

    let entries = || {
        let mut out = vec![];
        let build = dir.join(".user/store").join(prom::cache::gc::build_name());
        for d in files_in(&build.join("native")) {
            out.extend(files_in(&d));
        }
        out
    };
    let (cold, (n, hits)) = run(&[]);
    assert_eq!(cold, want);
    assert!(
        n > 0 && hits == 0,
        "cold: {n} compiled, {hits} from the cache"
    );
    // It also keeps the code of the whole program in one entry, its pack
    // (spec/typed.md §6.12).
    assert_eq!(entries().len(), n + 1);
    let (warm, counts) = run(&[]);
    assert_eq!(warm, want);
    assert_eq!(counts, (n, n), "warm: every flow from the cache");

    // A damaged entry: its checksum no longer fits, so it is compiled and
    // written again.
    for e in entries() {
        let mut bytes = std::fs::read(&e).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0x55;
        std::fs::write(&e, bytes).unwrap();
    }
    let (again, counts) = run(&[]);
    assert_eq!(again, want);
    assert_eq!(counts, (n, 0), "damaged entries are not used");
    let (_, counts) = run(&[]);
    assert_eq!(counts, (n, n), "and are written again");

    // `--no-cache`: nothing read, nothing written.
    std::fs::remove_dir_all(dir.join(".user/store")).unwrap();
    let (off, counts) = run(&["--no-cache"]);
    assert_eq!(off, want);
    assert_eq!(counts, (n, 0));
    assert!(entries().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `prom build` says what is wrong with what it was given, before it
/// compiles or links anything.
#[test]
fn prom_build_explains_what_it_needs() {
    let build = |args: &[&str]| {
        let out = std::process::Command::new(prom_exe())
            .arg("build")
            .args(args)
            .env("NO_COLOR", "1")
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (code, err) = build(&[]);
    assert_eq!(code, Some(2), "{err}");
    assert!(
        err.contains("give a .prom file or a project folder"),
        "{err}"
    );
    if cfg!(windows) {
        let (code, err) = build(&["examples/reply/reply.prom"]);
        assert_eq!(code, Some(1), "{err}");
        assert!(err.contains("not supported on Windows yet"), "{err}");
        return;
    }
    if !Engine::native_available() {
        let (code, err) = build(&["examples/reply/reply.prom"]);
        assert_eq!(code, Some(1), "{err}");
        assert!(err.contains("no native engine"), "{err}");
        return;
    }
    let support = root().join("examples/support");
    let support = support.to_str().unwrap();
    let (code, err) = build(&[support]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("say which flow to build with --flow"), "{err}");
    let (code, err) = build(&[support, "--flow", "handle"]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("in several modules"), "{err}");
    let (code, err) = build(&[support, "--flow", "nothing"]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("no flow `nothing`"), "{err}");
    let errors = root().join("tests/fixtures/errors/builtin_args.prom");
    let (code, err) = build(&[errors.to_str().unwrap()]);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("cannot run:"), "{err}");
}

/// Permissions (spec/system.md §7, typed.md §6.81): a project that grants a
/// folder outside it to read (`[permissions]` in prom.toml) reads there,
/// with `read text of file`, `read bytes of file`, `file p exists` and
/// `read file`, and is refused anywhere else; a single file is granted more only by `prom run --allow`, which
/// a project with prom.toml refuses; a path written out that no grant
/// covers is an error before running (E0420). Every engine gives the same
/// output, messages and exit code, byte for byte, and the trace names what
/// was granted.
#[test]
fn permissions_hold_on_every_engine() {
    let dir = scratch("permissions");
    let outside = dir.join("outside");
    let project = dir.join("project");
    let lone = dir.join("lone");
    for d in [&outside, &project, &lone] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(outside.join("shared.txt"), "shared\n").unwrap();
    std::fs::write(outside.join("raw.dat"), [0xff_u8, 0xfe, 0x01]).unwrap();
    std::fs::write(dir.join("closed.txt"), "closed\n").unwrap();
    std::fs::write(
        project.join("prom.toml"),
        "[project]\nname = \"granted\"\n\n[permissions]\nread = [\"../outside\"]\n",
    )
    .unwrap();
    std::fs::write(
        project.join("main.prom"),
        r#"flow granted, gives text:
    finish with read text of file "../outside/shared.txt"

flow raw, gives list of text:
    set t to try read text of file "../outside/raw.dat"
    set b to try read bytes of file "../outside/raw.dat"
    set out to []
    when t is failed:
        add kind of problem of t as text + ": " + message of problem of t to out
    otherwise:
        add "text" to out
    add (b otherwise empty bytes) as hex to out
    finish with out

flow there name as text, gives yes/no:
    finish with file "../outside/" + name exists

flow elsewhere name as text, gives text:
    set r to try read text of file "../" + name
    when r is failed:
        finish with kind of problem of r as text + ": " + message of problem of r
    otherwise:
        finish with value of r

flow untried name as text, gives text:
    finish with read text of file "../" + name

flow kept_in name as text, gives text:
    finish with read file ("../outside/" + name)
"#,
    )
    .unwrap();
    std::fs::write(
        lone.join("lone.prom"),
        "flow shared, gives text:\n    finish with read text of file \"../outside/shared.txt\"\n",
    )
    .unwrap();
    let providers = dir.join("providers");
    std::fs::create_dir_all(&providers).unwrap();
    let file = project.join("main.prom");
    let lone_file = lone.join("lone.prom");
    let runs: Vec<(&Path, Vec<&str>)> = vec![
        (&file, vec!["--flow", "granted"]),
        (&file, vec!["--flow", "raw"]),
        (&file, vec!["--flow", "there", "shared.txt"]),
        (&file, vec!["--flow", "there", "none.txt"]),
        (&file, vec!["--flow", "elsewhere", "closed.txt"]),
        (&file, vec!["--flow", "elsewhere", "outside/none.txt"]),
        (&file, vec!["--flow", "elsewhere", "outside/shared.txt"]),
        (&file, vec!["--flow", "untried", "closed.txt"]),
        (&file, vec!["--flow", "kept_in", "shared.txt"]),
        (&file, vec!["--allow", "read=..", "--flow", "granted"]),
        (&lone_file, vec![]),
        (&lone_file, vec!["--allow", "read=../outside"]),
        (&lone_file, vec!["--allow", "read=../elsewhere"]),
        (&lone_file, vec!["--allow", "listen=1"]),
    ];
    let run = |engine: &str, target: &Path, args: &[&str]| {
        let mut cmd = isolated(&prom_exe(), &providers);
        cmd.current_dir(target.parent().unwrap())
            .arg("run")
            .arg(target)
            .args(args)
            .arg("--no-trace")
            .env("PROM_NATIVE_BACKGROUND", "0");
        match engine {
            "every value dyn" => cmd.env("PROM_ENGINE", "vm").env("PROM_EVERY_FLOW_DYN", "1"),
            _ => cmd.env("PROM_ENGINE", engine),
        };
        ran(cmd.output().unwrap())
    };
    let mut engines = vec!["vm", "every value dyn"];
    if Engine::native_available() {
        engines.push("native");
    }
    let mut got = vec![];
    for (target, args) in &runs {
        let want = run("vm", target, args);
        for engine in &engines[1..] {
            assert_eq!(
                run(engine, target, args),
                want,
                "{engine}, {} {args:?}",
                target.display()
            );
        }
        got.push(want);
    }
    let out = |i: usize| (got[i].code, got[i].stdout.trim_end().to_string());
    let err = |i: usize| got[i].stderr.clone();
    assert_eq!(out(0), (Some(0), "shared".to_string()));
    assert_eq!(
        out(1).1,
        "[\n  \"not valid: the file is not text in UTF-8\",\n  \"fffe01\"\n]"
    );
    assert_eq!(out(2), (Some(0), "true".to_string()));
    assert_eq!(out(3), (Some(0), "false".to_string()));
    assert_eq!(
        out(4).1,
        "refused: the path is outside the project and the folders granted to read"
    );
    assert_eq!(out(5).1, "not found: no such file");
    assert_eq!(out(6).1, "shared");
    assert_eq!(out(7).0, Some(1));
    assert!(
        err(7).contains(
            "`read text of file \"../closed.txt\"`: the path is outside the project and the folders granted to read"
        ),
        "{}",
        err(7)
    );
    assert_eq!(out(8), (Some(0), "shared".to_string()));
    assert_eq!(out(9).0, Some(2));
    assert!(
        err(9).contains("--allow is for a single file"),
        "{}",
        err(9)
    );
    assert_eq!(out(10).0, Some(1));
    assert!(err(10).contains("E0420"), "{}", err(10));
    assert!(
        err(10).contains("prom run --allow read=../outside"),
        "{}",
        err(10)
    );
    assert_eq!(out(11), (Some(0), "shared".to_string()));
    assert_eq!(out(12).0, Some(1));
    assert!(err(12).contains("E0420"), "{}", err(12));
    assert_eq!(out(13).0, Some(2));
    assert!(
        err(13).contains("`listen` is not a permission"),
        "{}",
        err(13)
    );

    // The trace of a run names what it was granted.
    let mut cmd = isolated(&prom_exe(), &providers);
    cmd.current_dir(&lone)
        .arg("run")
        .arg(&lone_file)
        .args(["--allow", "read=../outside"]);
    let r = ran(cmd.output().unwrap());
    assert_eq!(r.code, Some(0), "{r:?}");
    let traces = files_in(&lone.join(".prom-traces"));
    let trace: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&traces[0]).unwrap()).unwrap();
    assert_eq!(
        trace["permissions"],
        serde_json::json!({"read": ["../outside"]})
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Writing needs a `write` grant (spec/system.md §7.2, §8): without one an
/// operation that writes is an error before running (E0420); `prom run
/// --allow write=...` grants a single file a folder, and a path worked out
/// while running outside it is refused then. A lock is held between
/// processes: while one holds it, `hold lock on file p, if free:` in
/// another skips its block, and takes it once it is let go. Open files are
/// written and read back. Every engine gives the same output, messages and
/// exit code, byte for byte.
#[test]
fn writes_and_locks_hold_on_every_engine() {
    let dir = scratch("writes");
    let lone = dir.join("lone");
    let project = dir.join("project");
    for d in [&lone, &project.join("out")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(
        lone.join("w.prom"),
        r#"flow main name as text, gives text:
    make folder "out"
    set p to "out/" + name
    set r to try write "line one\r\nline two\n" to file p
    when r is failed:
        finish with kind of problem of r as text + ": " + message of problem of r
    otherwise:
        set s to open file p for reading
        set first to read line from s
        set rest to read all of s
        close s
        finish with (first otherwise "") + " | " + ((rest as text) otherwise "")
"#,
    )
    .unwrap();
    std::fs::write(
        lone.join("fixed.prom"),
        "flow main:\n    write \"x\" to file \"out/x.txt\"\n",
    )
    .unwrap();
    std::fs::write(
        project.join("prom.toml"),
        "[project]\nname = \"locks\"\n\n[permissions]\nwrite = [\"out\"]\n",
    )
    .unwrap();
    std::fs::write(
        project.join("hold.prom"),
        r#"flow main, gives text:
    hold lock on file "out/the.lock":
        write "held" to file "out/held"
        repeat while not (file "out/release" exists):
            set t to clock now
        delete file "out/release"
    finish with "let go"
"#,
    )
    .unwrap();
    std::fs::write(
        project.join("try.prom"),
        r#"flow main, gives text:
    set got to "busy"
    hold lock on file "out/the.lock", if free:
        set got to "free"
    finish with got
"#,
    )
    .unwrap();
    let providers = dir.join("providers");
    std::fs::create_dir_all(&providers).unwrap();
    let command = |engine: &str, target: &Path, args: &[&str]| {
        let mut cmd = isolated(&prom_exe(), &providers);
        cmd.current_dir(target.parent().unwrap())
            .arg("run")
            .arg(target)
            .args(args)
            .arg("--no-trace")
            .env("PROM_NATIVE_BACKGROUND", "0");
        match engine {
            "every value dyn" => cmd.env("PROM_ENGINE", "vm").env("PROM_EVERY_FLOW_DYN", "1"),
            _ => cmd.env("PROM_ENGINE", engine),
        };
        cmd
    };
    let run = |engine: &str, target: &Path, args: &[&str]| {
        ran(command(engine, target, args).output().unwrap())
    };
    let mut engines = vec!["vm", "every value dyn"];
    if Engine::native_available() {
        engines.push("native");
    }
    let alike = |target: &Path, args: &[&str]| {
        let want = run("vm", target, args);
        for engine in &engines[1..] {
            assert_eq!(
                run(engine, target, args),
                want,
                "{engine}, {} {args:?}",
                target.display()
            );
        }
        want
    };
    let w = lone.join("w.prom");
    let fixed = lone.join("fixed.prom");

    // No grant: an error before running, with the grant that allows it.
    let r = alike(&w, &["a.txt"]);
    assert_eq!(r.code, Some(1), "{r:?}");
    assert!(r.stderr.contains("E0420"), "{}", r.stderr);
    assert!(
        r.stderr.contains("prom run --allow write=<folder>"),
        "{}",
        r.stderr
    );
    let r = alike(&fixed, &[]);
    assert!(
        r.stderr.contains("prom run --allow write=out"),
        "{}",
        r.stderr
    );
    assert!(!lone.join("out").exists());

    // Granted: written, then read back piece by piece, line endings kept.
    let r = alike(&w, &["--allow", "write=out", "a.txt"]);
    assert_eq!(r.code, Some(0), "{r:?}");
    assert_eq!(r.stdout.trim_end(), "line one | line two");
    assert_eq!(
        std::fs::read(lone.join("out/a.txt")).unwrap(),
        b"line one\r\nline two\n"
    );
    // A path worked out while running, outside the grant: refused then.
    let r = alike(&w, &["--allow", "write=out", "../b.txt"]);
    assert_eq!(r.code, Some(0), "{r:?}");
    assert_eq!(
        r.stdout.trim_end(),
        "refused: the path is outside the folders granted to write"
    );
    assert!(!lone.join("b.txt").exists());
    // Granted another folder: the path written out is an error.
    let r = alike(&fixed, &["--allow", "write=elsewhere"]);
    assert_eq!(r.code, Some(1), "{r:?}");
    assert!(
        r.stderr
            .contains("outside the folders the project grants to write"),
        "{}",
        r.stderr
    );

    // A lock held by another process.
    let hold = project.join("hold.prom");
    let try_it = project.join("try.prom");
    assert_eq!(alike(&try_it, &[]).stdout.trim_end(), "free");
    let holder = command("vm", &hold, &[])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    while !project.join("out/held").exists() {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "the lock was never taken"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let busy = alike(&try_it, &[]);
    std::fs::write(project.join("out/release"), "").unwrap();
    let held = holder.wait_with_output().unwrap();
    assert_eq!(busy.stdout.trim_end(), "busy", "{busy:?}");
    assert!(held.status.success(), "{held:?}");
    assert_eq!(String::from_utf8_lossy(&held.stdout).trim_end(), "let go");
    assert_eq!(alike(&try_it, &[]).stdout.trim_end(), "free");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The reads of standard input with a time limit (spec/system.md §9.4,
/// *As built (S9b)*): a read that runs out of time fails with kind `timed
/// out` and keeps what came for the next read (a line without its end); a
/// read up to n bytes gives what is there, fewer than n; at the end of the
/// input, reads give nothing at once; and a limit on standard output is
/// refused. The program tells the test when to write, so that what it
/// reads does not hang on how fast the machine is. Every engine alike.
#[test]
fn timed_reads_of_standard_input_on_every_engine() {
    let dir = scratch("timed-stdin");
    std::fs::write(
        dir.join("prom.toml"),
        "[project]\nname = \"timed\"\n\n[program]\nmain = \"/main.main\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("main.prom"),
        r#"flow say t as text:
    write t + "\n" to standard output
    flush standard output

flow main, gives integer:
    run say with t: "nothing yet"
    set a to try read up to 100 bytes from standard input, waiting at most 50
    when a is failed:
        run say with t: "1 " + kind of problem of a as text
    otherwise:
        run say with t: "1 read"
    run say with t: "send ab"
    set b to try read up to 100 bytes from standard input, waiting at most 20000
    when b is done:
        run say with t: "2 " + (value of b as text otherwise "?")
    otherwise:
        run say with t: "2 " + kind of problem of b as text
    run say with t: "send cd"
    set c to try read line from standard input, waiting at most 50
    when c is failed:
        run say with t: "3 " + kind of problem of c as text
    otherwise:
        run say with t: "3 read"
    run say with t: "send the rest"
    set d to try read line from standard input, waiting at most 20000
    when d is done:
        run say with t: "4 " + (value of d otherwise "missing")
    otherwise:
        run say with t: "4 " + kind of problem of d as text
    set e to try read up to 100 bytes from standard input, waiting at most 20000
    when e is done:
        run say with t: "5 " + (value of e as text otherwise "?")
    otherwise:
        run say with t: "5 " + kind of problem of e as text
    set f to try read up to 100 bytes from standard input, waiting at most 20000
    when f is done:
        run say with t: "6 " + (count of value of f) as text
    otherwise:
        run say with t: "6 " + kind of problem of f as text
    set g to try read all of standard input, waiting at most 50
    when g is done:
        run say with t: "7 " + (count of value of g) as text
    otherwise:
        run say with t: "7 " + kind of problem of g as text
    set h to try write "x" to standard output, waiting at most 50
    when h is failed:
        run say with t: "8 " + kind of problem of h as text
    otherwise:
        run say with t: "8 written"
    finish with 0
"#,
    )
    .unwrap();
    let providers = dir.join("providers");
    std::fs::create_dir_all(&providers).unwrap();
    let mut engines = vec!["vm", "every value dyn"];
    if Engine::native_available() {
        engines.push("native");
    }
    for engine in engines {
        use std::io::{BufRead, Write};
        let mut cmd = isolated(&prom_exe(), &providers);
        cmd.current_dir(&dir)
            .arg("run")
            .arg(dir.join("main.prom"))
            .arg("--program")
            .env("PROM_NATIVE_BACKGROUND", "0")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        match engine {
            "every value dyn" => cmd.env("PROM_ENGINE", "vm").env("PROM_EVERY_FLOW_DYN", "1"),
            _ => cmd.env("PROM_ENGINE", engine),
        };
        let mut child = cmd.spawn().unwrap();
        let mut stdin = Some(child.stdin.take().unwrap());
        let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut lines = vec![];
        loop {
            let mut line = String::new();
            if out.read_line(&mut line).unwrap() == 0 {
                break;
            }
            let line = line.trim_end().to_string();
            let send: &[u8] = match line.as_str() {
                "send ab" => b"ab",
                "send cd" => b"cd",
                "send the rest" => b"\r\nef",
                _ => b"",
            };
            if !send.is_empty() {
                let w = stdin.as_mut().unwrap();
                w.write_all(send).unwrap();
                w.flush().unwrap();
            }
            if line == "send the rest" {
                stdin = None;
            }
            lines.push(line);
        }
        drop(stdin);
        let status = child.wait().unwrap();
        assert_eq!(
            lines,
            [
                "nothing yet",
                "1 timed out",
                "send ab",
                "2 ab",
                "send cd",
                "3 timed out",
                "send the rest",
                "4 cd",
                "5 ef",
                "6 0",
                "7 0",
                "8 not valid",
            ],
            "{engine}"
        );
        assert_eq!(status.code(), Some(0), "{engine}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A program (spec/system.md §9): `prom run --program` runs the entry flow
/// `[program] main` names with the arguments after `--`, reads standard
/// input, writes standard output and error, reads the environment
/// variables `prom.toml` grants (a name worked out while running that it
/// does not grant is refused), and exits with the code the flow gives, or
/// the one `exit with code` gives from deep inside; a `stop` prints its
/// message and exits with 1. A single file without `[program]` runs its
/// flow `main`. Every engine gives the same output, messages and exit
/// code, byte for byte, with every value `dyn` too; an executable `prom
/// build` makes of the project
/// is the program, run with its own arguments.
#[test]
fn programs_run_on_every_engine() {
    let dir = scratch("program");
    let project = dir.join("project");
    std::fs::create_dir_all(project.join("cli")).unwrap();
    std::fs::write(
        project.join("prom.toml"),
        "[project]\nname = \"tool\"\n\n[program]\nmain = \"/cli/main.main\"\n\n[permissions]\nenvironment = [\"PROM_TOOL_*\"]\n",
    )
    .unwrap();
    std::fs::write(
        project.join("cli/main.prom"),
        r#"flow main, gives integer:
    set args to program arguments
    if count of args is 0:
        write "usage: tool <command> [words]\n" to standard error
        finish with 2
    set command to item 1 of args
    if command is "echo":
        for each a in args:
            write a + ";" to standard output
        write "\n" to standard output
        finish with 0
    if command is "env":
        set mode to environment variable "PROM_TOOL_MODE"
        write "mode " + (mode otherwise "unset") + "\n" to standard output
        set all to environment variables
        write (keys of all joined with ",") + "\n" to standard output
        set r to try environment variable (item 2 of args)
        when r is failed:
            write kind of problem of r as text + ": " + message of problem of r + "\n" to standard error
        otherwise:
            write "granted\n" to standard output
        finish with 0
    if command is "cat":
        set n to 0
        set line to read line from standard input
        repeat while line is not missing:
            set n to n + 1
            write n as text + ": " + (line otherwise "") + "\n" to standard output
            set line to read line from standard input
        set rest to read all of standard input
        write "rest " + (count of rest) as text + "\n" to standard output
        finish with n
    if command is "exit":
        run leave with code: (item 2 of args) as integer otherwise 9
    if command is "stop":
        stop with "stopped on purpose"
    write "unknown command " + command + "\n" to standard error
    finish with 3

flow leave code as integer:
    write "leaving\n" to standard output
    exit with code code
"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("lone.prom"),
        "flow main, gives integer:\n    write (program arguments joined with \" \") + \"\\n\" to standard output\n    finish with count of program arguments\n",
    )
    .unwrap();
    let providers = dir.join("providers");
    std::fs::create_dir_all(&providers).unwrap();
    let main = project.join("cli/main.prom");
    let lone = dir.join("lone.prom");
    let run = |engine: &str, target: &Path, args: &[&str], input: &str| {
        let mut cmd = isolated(&prom_exe(), &providers);
        cmd.current_dir(target.parent().unwrap())
            .arg("run")
            .arg(target)
            .arg("--program")
            .arg("--")
            .args(args)
            .env("PROM_NATIVE_BACKGROUND", "0")
            .env("PROM_TOOL_MODE", "fast")
            .env("PROM_TOOL_OTHER", "x")
            .env("PROM_ELSE", "y")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        match engine {
            "every value dyn" => cmd.env("PROM_ENGINE", "vm").env("PROM_EVERY_FLOW_DYN", "1"),
            _ => cmd.env("PROM_ENGINE", engine),
        };
        let mut child = cmd.spawn().unwrap();
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(input.as_bytes()).unwrap();
        }
        ran(child.wait_with_output().unwrap())
    };
    let mut engines = vec!["vm", "every value dyn"];
    if Engine::native_available() {
        engines.push("native");
    }
    let alike = |target: &Path, args: &[&str], input: &str| {
        let want = run("vm", target, args, input);
        for engine in &engines[1..] {
            assert_eq!(
                run(engine, target, args, input),
                want,
                "{engine}, {} {args:?}",
                target.display()
            );
        }
        want
    };
    let expect = |args: &[&str], input: &str, code: i32, stdout: &str, stderr: &str| {
        let r = alike(&main, args, input);
        assert_eq!(
            (r.code, r.stdout.as_str(), r.stderr.as_str()),
            (Some(code), stdout, stderr),
            "{args:?}"
        );
    };
    expect(&[], "", 2, "", "usage: tool <command> [words]\n");
    expect(&["echo", "a b", "c"], "", 0, "echo;a b;c;\n", "");
    expect(
        &["env", "PROM_TOOL_OTHER"],
        "",
        0,
        "mode fast\nPROM_TOOL_MODE,PROM_TOOL_OTHER\ngranted\n",
        "",
    );
    expect(
        &["env", "PROM_ELSE"],
        "",
        0,
        "mode fast\nPROM_TOOL_MODE,PROM_TOOL_OTHER\n",
        "refused: the project does not grant reading this variable (`environment` under `[permissions]`)\n",
    );
    expect(
        &["cat"],
        "one\r\ntwo\nthree",
        3,
        "1: one\n2: two\n3: three\nrest 0\n",
        "",
    );
    expect(&["exit", "7"], "", 7, "leaving\n", "");
    expect(
        &["exit", "300"],
        "",
        1,
        "leaving\n",
        "error: `exit with code 300`: an exit code is 0 to 255\n",
    );
    expect(&["stop"], "", 1, "", "stopped on purpose\n");
    expect(&["what"], "", 3, "", "unknown command what\n");
    // A single file without `[program]`: its flow `main`.
    let r = alike(&lone, &["x", "y"], "");
    assert_eq!((r.code, r.stdout.as_str()), (Some(2), "x y\n"), "{r:?}");

    // An executable of the project is the program.
    #[cfg(unix)]
    if let Some(runtime) = can_build() {
        let exe = dir.join("tool");
        let r = std::process::Command::new(prom_exe())
            .current_dir(&project)
            .arg("build")
            .arg(".")
            .arg("-o")
            .arg(&exe)
            .env("NO_COLOR", "1")
            .env("PROM_RT_LIB", &runtime.path)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        for args in [
            vec![],
            vec!["echo", "a b", "c"],
            vec!["env", "PROM_ELSE"],
            vec!["exit", "7"],
            vec!["stop"],
        ] {
            let want = run("vm", &main, &args, "");
            let mut cmd = isolated(&exe, &providers);
            cmd.current_dir(&project)
                .args(&args)
                .env("PROM_TOOL_MODE", "fast")
                .env("PROM_TOOL_OTHER", "x")
                .env("PROM_ELSE", "y")
                .stdin(std::process::Stdio::null());
            let got = ran(cmd.output().unwrap());
            assert_eq!(got, want, "the executable, {args:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Child processes (spec/system.md §10): the tests of
/// tests/fixtures/offline/processes, which run `prom` itself, pass and
/// print the same on every engine, every value `dyn` and with lowering's
/// types worked out in prom; the `run` permission refuses a program the
/// project does not grant while running, and one written out when checked,
/// unless `--allow run=` grants it to a single file.
#[test]
fn processes_on_every_engine() {
    let dir = scratch("processes");
    let project = dir.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let from = root().join("tests/fixtures/offline/processes");
    for f in ["main.prom", "child.prom", "prom.toml"] {
        std::fs::copy(from.join(f), project.join(f)).unwrap();
    }
    let providers = dir.join("providers");
    std::fs::create_dir_all(&providers).unwrap();
    let prom = |engine: &str, at: &Path, args: &[&str]| {
        let mut cmd = isolated(&prom_exe(), &providers);
        cmd.current_dir(at)
            .args(args)
            .env("NO_COLOR", "1")
            .env("PROM_NATIVE_BACKGROUND", "0");
        match engine {
            "every value dyn" => cmd.env("PROM_ENGINE", "vm").env("PROM_EVERY_FLOW_DYN", "1"),
            _ => cmd.env("PROM_ENGINE", engine),
        };
        ran(cmd.output().unwrap())
    };
    let mut engines = vec!["vm", "every value dyn"];
    if Engine::native_available() {
        engines.push("native");
    }
    let test = ["test", "--offline", "--no-cache"];
    let want = prom("vm", &project, &test);
    assert_eq!(want.code, Some(0), "{want:?}");
    assert!(
        want.stdout.contains("8 passed, 0 failed, 0 skipped"),
        "{want:?}"
    );
    for engine in &engines[1..] {
        let got = prom(engine, &project, &test);
        assert_eq!(
            (got.code, &got.stdout),
            (want.code, &want.stdout),
            "{engine}: {got:?}"
        );
    }

    // A program worked out while running and not granted: refused then.
    let refused = dir.join("refused");
    std::fs::create_dir_all(&refused).unwrap();
    std::fs::write(
        refused.join("prom.toml"),
        "[project]\nname = \"refused\"\n\n[permissions]\nrun = [\"prom-fixture-other\"]\n",
    )
    .unwrap();
    std::fs::write(
        refused.join("main.prom"),
        r#"flow main, gives integer:
    set c to command { program: program path, arguments: ["--version"] }
    set r to try run command c
    when r is done:
        write output of value of r as text otherwise "?" to standard output
        finish with 0
    otherwise:
        write kind of problem of r as text + ": " + message of problem of r + "\n" to standard error
        finish with 1
"#,
    )
    .unwrap();
    let main = ["run", "main.prom", "--program"];
    for engine in &engines {
        let r = prom(engine, &refused, &main);
        assert_eq!(r.code, Some(1), "{engine}: {r:?}");
        assert!(
            r.stderr
                .starts_with("refused: the project does not grant running \""),
            "{engine}: {r:?}"
        );
    }

    // A program written out and not granted: an error when checked, unless
    // `--allow run=` grants it (or every program) to a single file.
    let lone = dir.join("lone");
    std::fs::create_dir_all(&lone).unwrap();
    std::fs::write(
        lone.join("named.prom"),
        r#"flow main, gives integer:
    set r to try run command { program: "prom-fixture-none" }
    when r is failed:
        write kind of problem of r as text + ": " + message of problem of r + "\n" to standard error
        finish with 4
    otherwise:
        finish with 0
"#,
    )
    .unwrap();
    let named = ["run", "named.prom", "--program"];
    for (allow, code) in [
        (None, 1),
        (Some("run=prom-fixture-other"), 1),
        (Some("run=prom-fixture-none"), 4),
        (Some("run=*"), 4),
    ] {
        let mut args = named.to_vec();
        if let Some(a) = allow {
            args.extend(["--allow", a]);
        }
        for engine in &engines {
            let r = prom(engine, &lone, &args);
            assert_eq!(r.code, Some(code), "{engine}, {allow:?}: {r:?}");
            if code == 1 {
                assert!(r.stderr.contains("error[E0420]"), "{allow:?}: {r:?}");
            } else {
                assert_eq!(
                    r.stderr,
                    "not found: no program named \"prom-fixture-none\" was found on PATH\n",
                    "{engine}, {allow:?}"
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Tasks, channels and shared cells (spec/system.md §12): the tests of
/// tests/fixtures/offline/tasks pass and print the same on every engine,
/// every value `dyn` (lowered by lower.prom, spec/typed.md §6.93); a
/// program whose tasks all wait stops with the deadlock error, which names
/// each wait, on every engine and in an executable, which also runs the
/// pool as `prom run` does.
#[test]
fn tasks_on_every_engine() {
    let dir = scratch("tasks");
    let project = dir.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let from = root().join("tests/fixtures/offline/tasks");
    for f in ["main.prom", "prom.toml"] {
        std::fs::copy(from.join(f), project.join(f)).unwrap();
    }
    let providers = dir.join("providers");
    std::fs::create_dir_all(&providers).unwrap();
    let prom = |engine: &str, at: &Path, args: &[&str]| {
        let mut cmd = isolated(&prom_exe(), &providers);
        cmd.current_dir(at)
            .args(args)
            .env("NO_COLOR", "1")
            .env("PROM_NATIVE_BACKGROUND", "0");
        match engine {
            "every value dyn" => cmd.env("PROM_ENGINE", "vm").env("PROM_EVERY_FLOW_DYN", "1"),
            _ => cmd.env("PROM_ENGINE", engine),
        };
        ran(cmd.output().unwrap())
    };
    let mut engines = vec!["vm", "every value dyn"];
    if Engine::native_available() {
        engines.push("native");
    }
    let test = ["test", "--offline", "--no-cache"];
    let want = prom("vm", &project, &test);
    assert_eq!(want.code, Some(0), "{want:?}");
    assert!(
        want.stdout.contains("9 passed, 0 failed, 0 skipped"),
        "{want:?}"
    );
    for engine in &engines[1..] {
        let got = prom(engine, &project, &test);
        assert_eq!(
            (got.code, &got.stdout),
            (want.code, &want.stdout),
            "{engine}: {got:?}"
        );
    }

    // A program: workers on a pool, and, given `stuck`, a deadlock.
    let program = dir.join("program");
    std::fs::create_dir_all(&program).unwrap();
    std::fs::write(
        program.join("prom.toml"),
        "[project]\nname = \"pool\"\n\n[program]\nmain = \"/main.main\"\n\n[permissions]\ntasks = true\n",
    )
    .unwrap();
    std::fs::write(
        program.join("main.prom"),
        r#"flow main, gives integer:
    set args to program arguments
    if count of args is 1:
        run stuck
    set jobs to channel of integer
    set results to channel of integer
    set workers to an empty list
    for each w from 1 to 4:
        add start run square with jobs: jobs, results: results to workers
    for each n from 1 to 100:
        send n to jobs
    close jobs
    set total to 0
    for each n from 1 to 100:
        set total to total + (receive from results otherwise 0)
    for each w in workers:
        set k to wait for w
    write total as text + "\n" to standard output
    finish with 0

flow square jobs as channel of integer and results as channel of integer, gives integer:
    for each n in jobs:
        send n * n to results
    finish with 0

flow stuck:
    set a to channel of text
    set b to channel of text
    set t to start run echo with from: a, into: b
    set r to receive from b
    write r otherwise "none" to standard output

flow echo from as channel of text and into as channel of text, gives integer:
    for each v in from:
        send v to into
    finish with 1
"#,
    )
    .unwrap();
    // `t` is not used after its start: letting it go waits for it there
    // (spec/system.md §11.2), before `receive from b`.
    let deadlock = "error: every task is waiting, and none can go on: `echo` (line 34) waits to receive from a channel; the program, letting go of a task, waits for the task of `echo`\n";
    let main = ["run", "main.prom", "--program", "--"];
    for engine in &engines {
        let r = prom(engine, &program, &main);
        assert_eq!(
            (r.code, r.stdout.as_str(), r.stderr.as_str()),
            (Some(0), "338350\n", ""),
            "{engine}"
        );
        let mut stuck = main.to_vec();
        stuck.push("stuck");
        let r = prom(engine, &program, &stuck);
        assert_eq!(
            (r.code, r.stdout.as_str(), r.stderr.as_str()),
            (Some(1), "", deadlock),
            "{engine}"
        );
    }

    #[cfg(unix)]
    if let Some(runtime) = can_build() {
        let exe = dir.join("pool");
        let r = std::process::Command::new(prom_exe())
            .current_dir(&program)
            .arg("build")
            .arg(".")
            .arg("-o")
            .arg(&exe)
            .env("NO_COLOR", "1")
            .env("PROM_RT_LIB", &runtime.path)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let r = ran(std::process::Command::new(&exe).output().unwrap());
        assert_eq!((r.code, r.stdout.as_str()), (Some(0), "338350\n"), "{r:?}");
        let r = ran(std::process::Command::new(&exe)
            .arg("stuck")
            .output()
            .unwrap());
        assert_eq!(
            (r.code, r.stdout.as_str(), r.stderr.as_str()),
            (Some(1), "", deadlock),
            "the executable"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Sockets (spec/system.md §13): the tests of tests/fixtures/offline/
/// sockets pass and print the same on every engine, every value `dyn` and
/// with lowering's types worked out in prom; a program that serves each
/// connection in a task of its own and connects to itself prints the same
/// with `prom run`, as an executable, and as a single file granted with
/// `--allow`, which without it is refused while running (and E0420 when
/// checked).
#[test]
fn sockets_on_every_engine() {
    let dir = scratch("sockets");
    let project = dir.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let from = root().join("tests/fixtures/offline/sockets");
    for f in ["main.prom", "prom.toml"] {
        std::fs::copy(from.join(f), project.join(f)).unwrap();
    }
    let providers = dir.join("providers");
    std::fs::create_dir_all(&providers).unwrap();
    let prom = |engine: &str, at: &Path, args: &[&str]| {
        let mut cmd = isolated(&prom_exe(), &providers);
        cmd.current_dir(at)
            .args(args)
            .env("NO_COLOR", "1")
            .env("PROM_NATIVE_BACKGROUND", "0");
        match engine {
            "every value dyn" => cmd.env("PROM_ENGINE", "vm").env("PROM_EVERY_FLOW_DYN", "1"),
            _ => cmd.env("PROM_ENGINE", engine),
        };
        ran(cmd.output().unwrap())
    };
    let mut engines = vec!["vm", "every value dyn"];
    if Engine::native_available() {
        engines.push("native");
    }
    let test = ["test", "--offline", "--no-cache"];
    let want = prom("vm", &project, &test);
    assert_eq!(want.code, Some(0), "{want:?}");
    assert!(
        want.stdout.contains("5 passed, 0 failed, 0 skipped"),
        "{want:?}"
    );
    for engine in &engines[1..] {
        let got = prom(engine, &project, &test);
        assert_eq!(
            (got.code, &got.stdout),
            (want.code, &want.stdout),
            "{engine}: {got:?}"
        );
    }

    // A program: a server with a task for each connection, and a client.
    let program = dir.join("program");
    std::fs::create_dir_all(&program).unwrap();
    std::fs::write(
        program.join("prom.toml"),
        "[project]\nname = \"sized\"\n\n[program]\nmain = \"/main.main\"\n\n[permissions]\nnetwork = [\"listen 127.0.0.1\", \"connect 127.0.0.1\"]\ntasks = true\n",
    )
    .unwrap();
    let source = r#"flow main, gives integer:
    set l to listen on "127.0.0.1:0"
    start run serve_all with l: l
    set at to local address of l
    for each n from 1 to 3:
        set c to connect to at
        write characters 1 to n of "xyz" to c
        close writing of c
        set reply to read all of c, waiting at most 5000
        write (reply as text otherwise "?") + "\n" to standard output
        close c
    close l
    finish with 0

flow serve_all l as listener:
    for each conn in l:
        start run sized with conn: conn

flow sized conn as stream:
    set all to read all of conn, waiting at most 5000
    write count of all as text + " bytes" to conn
    close conn
"#;
    std::fs::write(program.join("main.prom"), source).unwrap();
    let main = ["run", "main.prom", "--program", "--"];
    let printed = "1 bytes\n2 bytes\n3 bytes\n";
    for engine in &engines {
        let r = prom(engine, &program, &main);
        assert_eq!(
            (r.code, r.stdout.as_str(), r.stderr.as_str()),
            (Some(0), printed, ""),
            "{engine}"
        );
    }

    // The same as a single file: granted with `--allow`, refused without.
    let single = dir.join("single");
    std::fs::create_dir_all(&single).unwrap();
    std::fs::write(single.join("main.prom"), source).unwrap();
    let allow = [
        "run",
        "main.prom",
        "--program",
        "--allow",
        "network=listen 127.0.0.1",
        "--allow",
        "network=connect 127.0.0.1,tasks",
        "--",
    ];
    let r = prom("vm", &single, &allow);
    assert_eq!((r.code, r.stdout.as_str()), (Some(0), printed), "{r:?}");
    let r = prom("vm", &single, &["check", "main.prom"]);
    assert_eq!(r.code, Some(1), "{r:?}");
    assert!(r.stderr.contains("error[E0420]: this listens"), "{r:?}");

    #[cfg(unix)]
    if let Some(runtime) = can_build() {
        let exe = dir.join("sized");
        let r = std::process::Command::new(prom_exe())
            .current_dir(&program)
            .arg("build")
            .arg(".")
            .arg("-o")
            .arg(&exe)
            .env("NO_COLOR", "1")
            .env("PROM_RT_LIB", &runtime.path)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let r = ran(std::process::Command::new(&exe)
            .current_dir(&program)
            .output()
            .unwrap());
        assert_eq!((r.code, r.stdout.as_str()), (Some(0), printed), "{r:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Raw memory and calls to C (spec/system.md §14): the tests of tests/
/// fixtures/offline/unsafe pass and print the same on every engine, every
/// value `dyn`, natively with every value `dyn`; a program whose safe
/// flows read memory and call C prints the same with `prom run` and as an
/// executable. Texts compared on native code, through `k_text_eq` written
/// in prom (`selfhost/kernel.prom`) and through the Rust one
/// (`PROM_KERNEL=rust`), give the same.
#[test]
fn unsafe_on_every_engine() {
    let dir = scratch("unsafe");
    let project = dir.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let from = root().join("tests/fixtures/offline/unsafe");
    for f in ["main.prom", "kernel.prom", "prom.toml"] {
        std::fs::copy(from.join(f), project.join(f)).unwrap();
    }
    let providers = dir.join("providers");
    std::fs::create_dir_all(&providers).unwrap();
    let prom = |engine: &str, at: &Path, args: &[&str]| {
        let mut cmd = isolated(&prom_exe(), &providers);
        cmd.current_dir(at)
            .args(args)
            .env("NO_COLOR", "1")
            .env("PROM_NATIVE_BACKGROUND", "0");
        match engine {
            "every value dyn" => cmd.env("PROM_ENGINE", "vm").env("PROM_EVERY_FLOW_DYN", "1"),
            "native, every value dyn" => cmd
                .env("PROM_ENGINE", "native")
                .env("PROM_EVERY_FLOW_DYN", "1"),
            "native, Rust kernel" => cmd.env("PROM_ENGINE", "native").env("PROM_KERNEL", "rust"),
            _ => cmd.env("PROM_ENGINE", engine),
        };
        ran(cmd.output().unwrap())
    };
    let mut engines = vec!["vm", "every value dyn"];
    if Engine::native_available() {
        engines.push("native");
        engines.push("native, every value dyn");
        engines.push("native, Rust kernel");
    }
    // Calls to C need a dynamic linker: not on Windows yet, nor in a
    // statically linked prom (musl), where they fail when run.
    let c_calls = cfg!(all(unix, not(target_env = "musl")));
    let test = ["test", "--offline", "--no-cache"];
    let want = prom("vm", &project, &test);
    if c_calls {
        assert_eq!(want.code, Some(0), "{want:?}");
        assert!(
            want.stdout.contains("9 passed, 0 failed, 0 skipped"),
            "{want:?}"
        );
    } else {
        assert_eq!(want.code, Some(1), "{want:?}");
        assert!(
            want.stdout.contains("7 passed, 2 failed, 0 skipped")
                && want
                    .stdout
                    .contains("calls to C are not available on this system yet"),
            "{want:?}"
        );
    }
    for engine in &engines[1..] {
        let got = prom(engine, &project, &test);
        assert_eq!(
            (got.code, &got.stdout),
            (want.code, &want.stdout),
            "{engine}: {got:?}"
        );
    }

    // A program: safe flows of an unsafe module, and texts compared.
    let program = dir.join("program");
    std::fs::create_dir_all(&program).unwrap();
    std::fs::copy(from.join("kernel.prom"), program.join("kernel.prom")).unwrap();
    std::fs::write(
        program.join("prom.toml"),
        "[project]\nname = \"raw\"\n\n[program]\nmain = \"/main.main\"\n\n[permissions]\nunsafe = [\"/kernel\"]\n",
    )
    .unwrap();
    let source = r#"use /kernel

flow main, gives integer:
    set long to "a text longer than what is kept in place"
    set same to 0
    for each n from 1 to 40:
        set t to characters 1 to n of long
        set u to characters 1 to n of (long + "!")
        if t is u:
            set same to same + 1
        if t is long:
            set same to same + 100
    write (same as text) + "\n" to standard output
    set sum to run kernel.byte_sum with t: "xyz"
    write (sum as text) + "\n" to standard output
C_LENGTH    set copied to run kernel.record_copy with count: 3, size: 4
    write copied + "\n" to standard output
    finish with 0
"#;
    let c_length = if c_calls {
        "    set length to run kernel.c_length with t: long\n    write (length as text) + \"\\n\" to standard output\n"
    } else {
        ""
    };
    let source = source.replace("C_LENGTH", c_length);
    std::fs::write(program.join("main.prom"), source).unwrap();
    let main = ["run", "main.prom", "--program", "--"];
    let printed = if c_calls {
        "140\n363\n40\n16 3 4 7\n"
    } else {
        "140\n363\n16 3 4 7\n"
    };
    for engine in &engines {
        let r = prom(engine, &program, &main);
        assert_eq!(
            (r.code, r.stdout.as_str(), r.stderr.as_str()),
            (Some(0), printed, ""),
            "{engine}"
        );
    }

    #[cfg(unix)]
    if let Some(runtime) = can_build() {
        let exe = dir.join("raw");
        let r = std::process::Command::new(prom_exe())
            .current_dir(&program)
            .arg("build")
            .arg(".")
            .arg("-o")
            .arg(&exe)
            .env("NO_COLOR", "1")
            .env("PROM_RT_LIB", &runtime.path)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let r = ran(std::process::Command::new(&exe)
            .current_dir(&program)
            .output()
            .unwrap());
        assert_eq!((r.code, r.stdout.as_str()), (Some(0), printed), "{r:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
