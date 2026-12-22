//! The engines that run flows give the same results: the typed virtual
//! machine (`PROM_ENGINE=vm`, `src/runtime/tvm.rs`, which counts the blocks
//! of each run here: a run that leaves one, or frees one twice, panics),
//! typed native code (`PROM_ENGINE=native`, the default where it is built
//! in, `src/runtime/tvm/tnative.rs`, blocks counted too), the dynamic
//! virtual machine (`PROM_ENGINE=vm-dyn`, `src/runtime/vm.rs`, kept for one
//! release: the reference the others are compared with), the dynamic
//! native engine (`PROM_ENGINE=native-dyn`, `src/runtime/native/`) and the
//! tree interpreter (`PROM_ENGINE=tree`, `src/runtime/code.rs`).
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
//! All must agree exactly, byte for byte, and the checker written in prom
//! must agree with the Rust one. Every engine but the tree interpreter must
//! also give the same document of the checker written in prom for every
//! checker input: each `.prom` file under `examples/`, `tests/fixtures/`
//! and `selfhost/`, and each folder that holds one. The engine is chosen
//! for the whole process, so everything runs in one test. The native
//! engines run twice, with a cache of compiled code: compiling, then
//! loading each flow from the cache.
//!
//! In processes of their own: executables made by `prom build` (typed, and
//! with `PROM_BUILD_DYN=1`) do what `prom run` does on the dynamic virtual
//! machine, for the flow of each test of each example and fixture; `prom
//! run` does the same on each engine; and the caches of native code
//! (`.prom-cache/native/`) are used, repaired when damaged, and left alone
//! with `--no-cache`.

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
    let mut engines = vec![("tree", run_all(Engine::Tree))];
    // The typed virtual machine, its blocks counted (debug builds).
    prom::runtime::count_blocks(true);
    engines.push(("vm", run_all(Engine::Vm)));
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
    prom::runtime::count_blocks(false);
    if Engine::native_available() {
        // Twice, with a cache of compiled code: compiled (and written to
        // the cache), then found in the cache.
        let cache = scratch("engines-cache");
        prom::runtime::set_native_cache(Some(&cache));
        let before = prom::runtime::native_stats();
        engines.push(("native-dyn", run_all(Engine::NativeDyn)));
        let cold = prom::runtime::native_stats();
        engines.push(("native-dyn, from the cache", run_all(Engine::NativeDyn)));
        let warm = prom::runtime::native_stats();
        prom::runtime::set_native_cache(None);
        let _ = std::fs::remove_dir_all(&cache);
        // The dynamic native engine really ran: it compiled flows...
        assert!(
            cold.native_flows > before.native_flows,
            "the dynamic native engine compiled nothing"
        );
        // ... and the second time found each in the cache.
        let flows = warm.native_flows - cold.native_flows;
        let found = warm.cached_flows - cold.cached_flows;
        assert!(
            flows > 0 && found == flows,
            "{found} of {flows} flow(s) found in the cache"
        );
    }
    let vm = run_all(Engine::VmDyn);
    Engine::set_default(Engine::VmDyn);
    selfhost::on_large_stack(every_checker_input_agrees);

    let mut differ = vec![];
    for (i, (target, (v, doc))) in all.iter().zip(&vm).enumerate() {
        for (name, results) in &engines {
            let (other, _) = &results[i];
            if other != v {
                differ.push(format!(
                    "{}:\n--- {name}\n{other}\n--- vm-dyn\n{v}",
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
/// under each engine but the tree interpreter (`vm`, `native`, `vm-dyn`,
/// `native-dyn`): the same, byte for byte.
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
    if Engine::native_available() {
        others.push(("native-dyn", documents(Engine::NativeDyn)));
    }
    prom::runtime::count_blocks(true);
    others.push(("vm", documents(Engine::Vm)));
    if Engine::native_available() {
        prom::runtime::compile_in_background(false);
        others.push(("native", documents(Engine::Native)));
    }
    prom::runtime::count_blocks(false);
    let vm = documents(Engine::VmDyn);
    Engine::set_default(Engine::VmDyn);
    for (name, docs) in &others {
        let differ: Vec<String> = inputs
            .iter()
            .zip(docs.iter().zip(&vm))
            .filter(|(_, (n, v))| n != v)
            .map(|(t, (n, v))| format!("{}:\n--- {name}\n{n}\n--- vm-dyn\n{v}", t.display()))
            .collect();
        assert!(
            differ.is_empty(),
            "the {name} engine and the dynamic virtual machine disagree on {} checker input(s):\n{}",
            differ.len(),
            differ.join("\n")
        );
    }
}

// ----- `prom build` and the cache of native code -----

/// A folder of its own under the system's temporary folder, empty.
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
            for d in &p.modules[m].ast.decls {
                let prom::ast::Decl::Test(t) = d else {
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
                    flow: plan.flow.name.name.clone(),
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
/// dynamic virtual machine: for each test of each example and fixture, its flow,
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

    // One executable for each flow, built in parallel: from the dynamic IR
    // (`PROM_BUILD_DYN=1`), and from the typed IR (the default,
    // spec/typed.md §6.2.1).
    let mut flows: Vec<(PathBuf, String)> = cases
        .iter()
        .map(|c| (c.file.clone(), c.flow.clone()))
        .collect();
    flows.sort();
    flows.dedup();
    let builds: Vec<(usize, bool)> = (0..flows.len())
        .flat_map(|i| [(i, false), (i, true)])
        .collect();
    let out_of = |i: usize, typed: bool| {
        dir.join(format!("program-{i}{}", if typed { "-typed" } else { "" }))
    };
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
                    let Some(&(i, typed)) = builds.get(k) else {
                        break;
                    };
                    let (file, flow) = &flows[i];
                    let r = std::process::Command::new(prom_exe())
                        .arg("build")
                        .arg(file)
                        .args(["--flow", flow, "-o"])
                        .arg(out_of(i, typed))
                        .env("NO_COLOR", "1")
                        .env("PROM_RT_LIB", rt)
                        .env("PROM_BUILD_DYN", if typed { "0" } else { "1" })
                        .output()
                        .unwrap();
                    assert!(
                        r.status.success(),
                        "prom build {} --flow {flow} (typed: {typed}): {}",
                        file.display(),
                        String::from_utf8_lossy(&r.stderr)
                    );
                }
            });
        }
    });
    let exes: Vec<PathBuf> = builds.iter().map(|&(i, typed)| out_of(i, typed)).collect();
    let exe_of = |case: &Case, typed: bool| {
        let at = flows
            .iter()
            .position(|(f, n)| *f == case.file && *n == case.flow)
            .unwrap();
        exes[at * 2 + usize::from(typed)].clone()
    };

    let mut differ = vec![];
    let (mut native, mut typed_native, mut finished) = (0, 0, 0);
    for (i, case) in cases.iter().enumerate() {
        let state = dir.join(format!("state-{i}"));
        let mut run = isolated(&prom_exe(), &providers);
        run.arg("run")
            .arg(&case.file)
            .args(["--flow", &case.flow, "--input", &case.input, "--no-trace"])
            .env("PROM_ENGINE", "vm-dyn");
        let want = run_case(run, case, &state);
        finished += usize::from(want.code == Some(0));
        for typed in [false, true] {
            let mut exe = isolated(&exe_of(case, typed), &providers);
            // The executable carries what the front end written in prom made
            // of its project, and runs no checker at start (spec/typed.md
            // §6.58): the Rust one stops the process if it is asked.
            exe.args(["--input", &case.input, "--no-trace"])
                .env("PROM_NATIVE_STATS", "1")
                .env("PROM_NO_RUST_CHECKER", "1")
                .env("PROM_TYPES_STRICT", "1");
            let out = run_raw(exe, case, &state);
            // The executable ran compiled code, not only the engines that
            // interpret.
            if compiled(&String::from_utf8_lossy(&out.stderr)).0 > 0 {
                match typed {
                    false => native += 1,
                    true => typed_native += 1,
                }
            }
            let got = ran(out);
            if got != want {
                differ.push(format!(
                    "{} {:?} (flow {}, typed: {typed}):\n--- prom build\n{got:?}\n--- prom run\n{want:?}",
                    case.file.display(),
                    case.name,
                    case.flow
                ));
            }
        }
    }
    assert!(
        native > cases.len() / 2 && typed_native > cases.len() / 2,
        "only {native} run(s) of compiled code, {typed_native} of typed compiled code"
    );
    eprintln!(
        "{} run(s) of {} executable(s) compared ({finished} finished); {native} ran compiled code, {typed_native} typed compiled code",
        cases.len() * 2,
        exes.len()
    );
    assert!(
        differ.is_empty(),
        "prom build and prom run disagree on {} of {} run(s):\n{}",
        differ.len(),
        cases.len() * 2,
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
        .env("PROM_ENGINE", "vm-dyn");
    let (want, want_trace) = trace_of(run);
    let mut exe = isolated(&exe_of(case, true), &providers);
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
/// does what it does on the dynamic virtual machine: for the flow of each test of each example and fixture,
/// with the test's inputs and a provider answering what the test pretends,
/// the same output, messages and exit code, byte for byte, and a trace with
/// the same content (spec/typed.md §6.6).
#[cfg(unix)]
#[test]
fn typed_runs_agree_with_the_virtual_machine() {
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
            .env("PROM_ENGINE", engine)
            .env("PROM_NATIVE_BACKGROUND", "0");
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
        let want = run("vm-dyn", case, &state, trace);
        finished += usize::from(want.0.code == Some(0));
        let mut engines = vec!["vm"];
        if Engine::native_available() {
            engines.push("native");
        }
        for engine in engines {
            let got = run(engine, case, &state, trace);
            if got != want {
                differ.push(format!(
                    "{} {:?} (flow {}):\n--- {engine}\n{got:?}\n--- vm-dyn\n{want:?}",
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
        "the typed engines and the dynamic virtual machine disagree on {} of {} run(s):\n{}",
        differ.len(),
        cases.len(),
        differ.join("\n")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Values given from outside (`prom run --input`) that hold fields a closed
/// record type does not declare (spec/typed.md §6.35): the typed engines
/// run such a run on the dynamic engine, and every engine gives what the
/// dynamic virtual machine gives, those fields kept; values of the very
/// fields, of another shape, and given to open types too.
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
        ),
        (
            "swap",
            r#"{"p": {"first": {"x": 1, "y": 2}, "second": {"x": 3, "y": 4}, "label": "q"}}"#,
        ),
        (
            "swap",
            r#"{"p": {"first": 1, "second": {"x": 3, "y": 4}, "label": "q", "note": "kept"}}"#,
        ),
        (
            "sum_points",
            r#"{"ps": [{"x": 1, "y": 2}, {"x": 3, "y": 4, "z": 5}]}"#,
        ),
        (
            "pick",
            r#"{"ps": [{"first": {"x": 1, "y": 2}, "second": {"x": 3, "y": 4}, "label": "a", "more": [1]}], "at": 1}"#,
        ),
        (
            "pick",
            r#"{"ps": [{"first": {"x": 1, "y": 2}, "second": {"x": 3, "y": 4}, "label": "a", "more": [1]}], "at": 2}"#,
        ),
        (
            "weigh",
            r#"{"t": {"name": "z", "weight": 1, "extra": {"deep": [1, 2]}}}"#,
        ),
    ];
    let mut engines = vec!["tree", "vm", "native-dyn", "native"];
    if !Engine::native_available() {
        engines.retain(|e| !e.starts_with("native"));
    }
    let mut differ = vec![];
    for (flow, input) in runs {
        let run = |engine: &str| {
            let mut c = isolated(&prom_exe(), &providers);
            c.arg("run")
                .arg(&file)
                .args(["--flow", flow, "--input", input, "--no-trace", "--no-cache"])
                .env("PROM_ENGINE", engine)
                .env("PROM_NATIVE_BACKGROUND", "0");
            ran(c.output().unwrap())
        };
        let want = run("vm-dyn");
        for engine in &engines {
            let got = run(engine);
            if got != want {
                differ.push(format!(
                    "{flow} {input} on {engine}:\n{got:?}\n--- vm-dyn\n{want:?}"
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

/// The cache of native code (`.prom-cache/native/`): a second run finds
/// every flow compiled there and gives the same output; an entry that was
/// damaged is compiled again and written again; `--no-cache` neither reads
/// nor writes it. For both native engines: `native` (`--native`, typed) and
/// `native-dyn`.
#[test]
fn compiled_code_is_cached() {
    if !Engine::native_available() {
        return;
    }
    cached_on("native");
    cached_on("native-dyn");
}

fn cached_on(engine: &str) {
    let dir = scratch(&format!("native-cache-{engine}"));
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
            .env("PROM_NATIVE_BACKGROUND", "0");
        match engine {
            "native" => c.arg("--native"),
            _ => c.env("PROM_ENGINE", engine),
        };
        let out = c.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        (ran(out), compiled(&stderr))
    };
    let mut vm = isolated(&prom_exe(), &providers);
    vm.arg("run")
        .arg(&file)
        .args(["--flow", "down", "--input", input, "--no-trace"])
        .env("PROM_ENGINE", "vm-dyn");
    let want = ran(vm.output().unwrap());
    assert_eq!(want.code, Some(0), "{want:?}");

    let entries = || {
        let mut out = vec![];
        for d in files_in(&prom::cache::gc::build_folder(&dir).join("native")) {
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
    // The typed engine also keeps the code of the whole program in one
    // entry, its pack (spec/typed.md §6.12).
    let packs = usize::from(engine == "native");
    assert_eq!(entries().len(), n + packs);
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
    std::fs::remove_dir_all(dir.join(".prom-cache")).unwrap();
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
