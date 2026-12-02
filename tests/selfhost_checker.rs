//! The prom checker written in prom (`selfhost/checker.prom`) reports what
//! the Rust checker reports (`src/check.rs`): the whole document of
//! `prom check --json` (`spec/diagnostics.md`), its diagnostics of every
//! code and the summary of the modules.
//!
//! For every `.prom` file and every project under `examples/`,
//! `tests/fixtures/` and `selfhost/`, and for each error fixture checked as
//! a project of its own, the test loads the project as `prom check` does,
//! reads each file with the prom lexer and parser (`selfhost/lexer.prom`,
//! `selfhost/parser.prom`), gives the files to the prom checker, and
//! compares the document it gives with the one of `prom check --json`.
//! Each diagnostic's code, severity, file and range must match exactly, and
//! so must its message, label and notes; a diagnostic missing on either
//! side fails. So does any difference in the summary (`modules`, and for
//! each flow `uses_ai`, `steps`, `tests` and `offline_tests`) or in the
//! counts.
//!
//! The problems found before checking (reading the project and prom.toml,
//! and the syntax errors of the Rust lexer and parser) are given to the
//! prom checker, which reports them with its own: the prom lexer and parser
//! do not report errors yet (`selfhost/README.md`).
//!
//! Everything runs in-process on the interpreter, with an AI that fails the
//! test if it is ever asked.

use prom::check::CheckResult;
use prom::check_json::{self, Report};
use prom::project::{self, Project};
use prom::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use prom::value::Value;
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Targets on which the two checkers are known to disagree, by name. Each
/// one is explained in `selfhost/README.md`. The test fails if one of these
/// starts to match (so the entry can be removed) or if anything else stops
/// matching.
const KNOWN_MISMATCHES: &[&str] = &[];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

struct NoAi;

impl Ai for NoAi {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        panic!("the prom checker asked the AI ({})", req.key.step)
    }
}

/// The selfhost project, and where its lexer, parser and checker are.
struct Selfhost {
    project: Project,
    lexer: usize,
    parser: usize,
    checker: usize,
}

fn load_selfhost() -> Selfhost {
    let (p, mut diags) = project::load(&root().join("selfhost"));
    diags.extend(prom::check::check(&p).diagnostics);
    assert!(diags.is_empty(), "selfhost does not check: {diags:?}");
    let at = |rel: &str| {
        p.modules
            .iter()
            .position(|m| m.rel == rel)
            .unwrap_or_else(|| panic!("no module {rel}"))
    };
    let (lexer, parser, checker) = (at("/lexer"), at("/parser"), at("/checker"));
    Selfhost {
        project: p,
        lexer,
        parser,
        checker,
    }
}

impl Selfhost {
    fn run(&self, m: usize, flow: &str, inputs: Vec<(&str, Value)>) -> Result<Value, String> {
        let mut rt = Runtime::new(&self.project, &NoAi);
        let f = rt.flow(m, flow).unwrap_or_else(|| panic!("no flow {flow}"));
        let inputs = inputs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<HashMap<_, _>>();
        rt.run(m, f, inputs).map_err(|h| format!("{h:?}"))
    }
}

/// The tokens and the tree of a source, from the prom lexer and parser,
/// read once per distinct source.
#[derive(Default)]
struct Read {
    cache: HashMap<String, (Value, Value)>,
}

impl Read {
    fn get(&mut self, sh: &Selfhost, src: &str) -> Result<(Value, Value), String> {
        if let Some(v) = self.cache.get(src) {
            return Ok(v.clone());
        }
        let source = || vec![("source", Value::text(src))];
        let tokens = sh.run(sh.lexer, "tokens_of", source())?;
        let tree = sh.run(sh.parser, "tree_of", source())?;
        self.cache
            .insert(src.to_string(), (tokens.clone(), tree.clone()));
        Ok((tokens, tree))
    }
}

fn record(fields: Vec<(&str, Value)>) -> Value {
    Value::record(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<BTreeMap<_, _>>(),
    )
}

/// A path relative to the project's root, with `/` between its parts.
fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Every file under `dir`, for `knowledge` lines.
fn all_files(root: &Path, dir: &Path, out: &mut Vec<Value>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            all_files(root, &path, out);
        } else {
            out.push(Value::text(relative(root, &path)));
        }
    }
}

/// The project as the prom checker takes it (`project` in checker.prom).
fn project_value(
    sh: &Selfhost,
    read: &mut Read,
    target: &Path,
    p: &Project,
) -> Result<Value, String> {
    let mut modules = vec![];
    for m in &p.modules {
        let src = &p.sources.get(m.file).text;
        let (tokens, tree) = read.get(sh, src)?;
        modules.push(record(vec![
            ("name", Value::text(m.rel.as_str())),
            ("short", Value::text(m.short.as_str())),
            ("file", Value::text(relative(&p.root, &m.path))),
            ("source", Value::text(src.as_str())),
            ("tree", tree),
            ("tokens", tokens),
        ]));
    }
    let documents = p
        .knowledge
        .iter()
        .map(|k| {
            record(vec![
                ("key", Value::text(k.key.as_str())),
                ("file", Value::text(k.rel.as_str())),
            ])
        })
        .collect();
    let mut files = vec![];
    all_files(&p.root, &p.root, &mut files);
    let entry = match p.entry {
        Some(i) => Value::text(p.modules[i].rel.as_str()),
        None => Value::Missing,
    };
    let models = p
        .config
        .models
        .keys()
        .map(|k| Value::text(k.as_str()))
        .collect();
    Ok(record(vec![
        ("shown_root", Value::text(".")),
        ("earlier", earlier(target)),
        ("root", Value::text(p.root.display().to_string())),
        ("has_config", Value::Bool(p.has_config)),
        ("entry", entry),
        ("modules", Value::list(modules)),
        ("documents", Value::list(documents)),
        ("files", Value::list(files)),
        ("models", Value::list(models)),
    ]))
}

/// One diagnostic as compared: the fields of spec/diagnostics.md §2.1.
fn line_of(d: &Json) -> String {
    let get = |k: &str| match &d[k] {
        Json::Null => "null".to_string(),
        v => v.to_string(),
    };
    [
        "severity", "code", "file", "line", "col", "end_line", "end_col", "message", "label",
        "notes",
    ]
    .iter()
    .map(|k| format!("{k}={}", get(k)))
    .collect::<Vec<_>>()
    .join(" ")
}

/// The problems found before checking, as `prom check --json` shows them:
/// reading the project and prom.toml, and the syntax of each file.
fn earlier(target: &Path) -> Value {
    let (project, diagnostics) = project::load(target);
    let report = Report {
        project,
        result: CheckResult {
            diagnostics: vec![],
            flows: vec![],
            uses: vec![],
        },
        focus: None,
        diagnostics,
    };
    let doc: Json = serde_json::from_str(&check_json::json(&report, ".")).unwrap();
    Value::from_json(&doc["diagnostics"])
}

/// The document of `prom check --json`.
fn rust_document(target: &Path) -> Json {
    let report = check_json::run(target);
    serde_json::from_str(&check_json::json(&report, ".")).unwrap()
}

/// The document of the prom checker, and how long it took (lexing and
/// parsing left out).
fn prom_document(
    sh: &Selfhost,
    read: &mut Read,
    target: &Path,
) -> Result<(Json, Duration), String> {
    let (p, _) = project::load(target);
    let input = project_value(sh, read, target, &p)?;
    let started = Instant::now();
    let out = sh.run(sh.checker, "check", vec![("project", input)])?;
    Ok((out.to_json(), started.elapsed()))
}

fn diagnostics_of(doc: &Json) -> Vec<String> {
    doc["diagnostics"]
        .as_array()
        .map(|d| d.iter().map(line_of).collect())
        .unwrap_or_default()
}

/// What documents hold, counted: diagnostics by code, flows, flows that use
/// the AI, tests and offline tests.
#[derive(Default)]
struct Tally {
    codes: BTreeMap<String, usize>,
    flows: usize,
    uses_ai: usize,
    tests: u64,
    offline: u64,
}

impl Tally {
    fn add(&mut self, doc: &Json) {
        for d in doc["diagnostics"].as_array().into_iter().flatten() {
            let code = d["code"].as_str().unwrap_or("").to_string();
            *self.codes.entry(code).or_insert(0) += 1;
        }
        for m in doc["modules"].as_array().into_iter().flatten() {
            for f in m["flows"].as_array().into_iter().flatten() {
                self.flows += 1;
                self.uses_ai += f["uses_ai"].as_bool().unwrap_or(false) as usize;
                self.tests += f["tests"].as_u64().unwrap_or(0);
                self.offline += f["offline_tests"].as_u64().unwrap_or(0);
            }
        }
    }

    fn summary(&self) -> String {
        format!(
            "{} diagnostics of {} codes, {} flows ({} using the AI), {} tests ({} offline)",
            self.codes.values().sum::<usize>(),
            self.codes.len(),
            self.flows,
            self.uses_ai,
            self.tests,
            self.offline
        )
    }
}

/// The document of the Rust checker, how long the prom checker took, and
/// `None` when both documents agree, otherwise the differences.
fn compare(sh: &Selfhost, read: &mut Read, target: &Path) -> (Json, Duration, Option<String>) {
    let want = rust_document(target);
    let (got, took) = match prom_document(sh, read, target) {
        Ok(got) => got,
        Err(e) => {
            let e = format!("the prom checker failed: {e}");
            return (want, Duration::ZERO, Some(e));
        }
    };
    let diff = differences(&want, &got);
    (want, took, diff)
}

/// What differs between two documents: diagnostics missing or extra, then
/// any other field, module by module.
fn differences(want: &Json, got: &Json) -> Option<String> {
    if want == got {
        return None;
    }
    let mut out = vec![];
    let (want_lines, got_lines) = (diagnostics_of(want), diagnostics_of(got));
    for w in &want_lines {
        if !got_lines.contains(w) {
            out.push(format!("    missing:  {w}"));
        }
    }
    for g in &got_lines {
        if !want_lines.contains(g) {
            out.push(format!("    extra:    {g}"));
        }
    }
    if out.is_empty() && want_lines != got_lines {
        out.push(format!(
            "    in another order:\n      rust: {want_lines:#?}\n      prom: {got_lines:#?}"
        ));
    }
    let keys: BTreeSet<&String> = [want, got]
        .iter()
        .filter_map(|d| d.as_object())
        .flat_map(|o| o.keys())
        .collect();
    for k in keys {
        if k == "diagnostics" || want.get(k) == got.get(k) {
            continue;
        }
        match (want[k].as_array(), got[k].as_array()) {
            (Some(a), Some(b)) if k == "modules" => {
                for i in 0..a.len().max(b.len()) {
                    if a.get(i) != b.get(i) {
                        let show = |m: Option<&Json>| m.map(Json::to_string).unwrap_or_default();
                        out.push(format!(
                            "    module {i}:\n      rust: {}\n      prom: {}",
                            show(a.get(i)),
                            show(b.get(i))
                        ));
                    }
                }
            }
            _ => out.push(format!(
                "    {k}: rust {}, prom {}",
                want.get(k).unwrap_or(&Json::Null),
                got.get(k).unwrap_or(&Json::Null)
            )),
        }
    }
    Some(out.join("\n"))
}

fn prom_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            prom_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "prom") {
            out.push(p);
        }
    }
}

fn copy_dir(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// What is compared: every file, as `prom check <file>` sees it; every
/// folder with a `.prom` file and every folder with a `prom.toml`, as a
/// project; and each error fixture as a project of its own, with a
/// `prom.toml`, as `tests/diagnostics.rs` checks them. The fixtures are
/// copied into `scratch`.
fn targets(scratch: &Path) -> Vec<(String, PathBuf)> {
    let rel = |p: &Path| {
        p.strip_prefix(root())
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/")
    };
    let mut files = vec![];
    for dir in ["examples", "tests/fixtures", "selfhost"] {
        prom_files(&root().join(dir), &mut files);
    }
    assert!(files.len() > 60, "found only {} files", files.len());
    let mut out = vec![];
    let mut projects = BTreeSet::new();
    for f in &files {
        out.push((rel(f), f.clone()));
        projects.insert(f.parent().unwrap().to_path_buf());
        for dir in f.ancestors().skip(1) {
            if dir == root() {
                break;
            }
            if dir.join("prom.toml").is_file() {
                projects.insert(dir.to_path_buf());
            }
        }
    }
    for p in projects {
        out.push((format!("{}/", rel(&p)), p));
    }

    let fixtures = root().join("tests/fixtures/errors");
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&fixtures)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for entry in entries {
        let name = entry.file_stem().unwrap().to_string_lossy().to_string();
        let project = scratch.join(&name);
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("prom.toml"), "[project]\nname = \"fixture\"\n").unwrap();
        if entry.is_dir() {
            copy_dir(&entry, &project);
        } else {
            std::fs::copy(&entry, project.join(entry.file_name().unwrap())).unwrap();
        }
        out.push((format!("fixture project: {name}"), project));
    }
    out
}

#[test]
fn the_prom_checker_matches_the_rust_checker() {
    // The lexer, the parser and the checker are recursive; give the
    // interpreter room.
    let run = std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(compare_all)
        .unwrap();
    if let Err(e) = run.join() {
        std::panic::resume_unwind(e);
    }
}

fn compare_all() {
    let sh = load_selfhost();
    let scratch =
        std::env::temp_dir().join(format!("prom-selfhost-checker-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let cases = targets(&scratch);

    let started = Instant::now();
    let mut read = Read::default();
    let mut mismatched = vec![];
    let mut reports = vec![];
    let mut tally = Tally::default();
    for (name, target) in &cases {
        let one = Instant::now();
        let (want, took, diff) = compare(&sh, &mut read, target);
        tally.add(&want);
        eprintln!(
            "{:>7} ms  {:>7} ms checking  {:>3} diagnostics  {name}",
            one.elapsed().as_millis(),
            took.as_millis(),
            diagnostics_of(&want).len()
        );
        if let Some(d) = diff {
            mismatched.push(name.clone());
            if !KNOWN_MISMATCHES.contains(&name.as_str()) {
                reports.push(format!("{name}:\n{d}"));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&scratch);
    eprintln!(
        "{} targets, {} matched, in {:.1} s; compared: {}",
        cases.len(),
        cases.len() - mismatched.len(),
        started.elapsed().as_secs_f64(),
        tally.summary()
    );

    assert!(
        reports.is_empty(),
        "the prom checker differs from the Rust checker:\n\n{}",
        reports.join("\n\n")
    );
    let fixed: Vec<&&str> = KNOWN_MISMATCHES
        .iter()
        .filter(|k| !mismatched.iter().any(|m| m == **k))
        .collect();
    assert!(
        fixed.is_empty(),
        "these known mismatches match now; remove them from KNOWN_MISMATCHES and selfhost/README.md: {fixed:?}"
    );
}

// ----- randomly broken inputs -----

/// A small deterministic random number generator, so a failing case can be
/// found again from its seed.
fn next(seed: &mut u64) -> usize {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (*seed >> 33) as usize
}

/// Values of every type and shape, put in place of a word to break the
/// types of a line.
const VALUES: &[&str] = &[
    "1",
    "-2",
    "2.5",
    "\"x\"",
    "yes",
    "missing",
    "[]",
    "[1, \"a\"]",
    "{ a: 1 }",
    "table of text",
    "count(x)",
    "value_or(x, 1)",
    "x.y",
    "x[1]",
    "not x",
    "x + 1",
    "x is not missing",
    "x has \"k\"",
    "x is one of 1, 2",
    "(run f)",
];

/// `src` broken in one to three places: a line deleted, repeated, copied
/// from elsewhere, indented, dedented, a word replaced by another word of
/// the file, or by a value. Broken files have names used twice, unknown
/// types, lines after a `finish`, values changed that cannot be, values of
/// the wrong type, ...
fn broken(src: &str, seed: &mut u64) -> String {
    let words: Vec<&str> = src
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    let mut lines: Vec<String> = src.lines().map(String::from).collect();
    for _ in 0..1 + next(seed) % 3 {
        if lines.is_empty() {
            break;
        }
        let i = next(seed) % lines.len();
        match next(seed) % 7 {
            0 => {
                lines.remove(i);
            }
            1 => lines.insert(i, lines[i].clone()),
            2 => {
                let j = next(seed) % lines.len();
                lines.insert(i, lines[j].clone());
            }
            3 => lines[i] = format!("    {}", lines[i]),
            4 => {
                if let Some(rest) = lines[i].strip_prefix("    ") {
                    lines[i] = rest.to_string();
                }
            }
            5 => {
                let mine: Vec<&str> = lines[i]
                    .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .filter(|w| !w.is_empty())
                    .collect();
                if !mine.is_empty() {
                    let from = mine[next(seed) % mine.len()].to_string();
                    let to = VALUES[next(seed) % VALUES.len()];
                    lines[i] = lines[i].replacen(&from, to, 1);
                }
            }
            _ => {
                let mine: Vec<&str> = lines[i]
                    .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .filter(|w| !w.is_empty())
                    .collect();
                if !mine.is_empty() && !words.is_empty() {
                    let from = mine[next(seed) % mine.len()].to_string();
                    let to = words[next(seed) % words.len()];
                    lines[i] = lines[i].replacen(&from, to, 1);
                }
            }
        }
    }
    lines.join("\n") + "\n"
}

/// Randomly broken copies of the repository's files and projects, compared
/// the same way. Slow, so not run by default:
///
/// ```sh
/// PROM_CASES=3000 PROM_SEED=7 cargo test --release --test selfhost_checker -- --ignored --nocapture
/// ```
#[test]
#[ignore]
fn the_prom_checker_matches_on_broken_inputs() {
    let run = std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(compare_broken)
        .unwrap();
    if let Err(e) = run.join() {
        std::panic::resume_unwind(e);
    }
}

fn compare_broken() {
    let sh = load_selfhost();
    let setting = |name: &str, default: u64| {
        std::env::var(name)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(default)
    };
    let cases = setting("PROM_CASES", 300) as usize;
    let mut seed = setting("PROM_SEED", 7);
    let mut files = vec![];
    for dir in ["examples", "tests/fixtures", "selfhost"] {
        prom_files(&root().join(dir), &mut files);
    }
    // Projects of several files, to break one file of.
    let projects = [
        "examples/support",
        "tests/fixtures/diagnostics/golden",
        "tests/fixtures/errors/ambiguous_names",
        "tests/fixtures/errors/ambiguous_module",
        "tests/fixtures/errors/ambiguous_types",
        "tests/fixtures/errors/use_twice",
        "tests/fixtures/offline",
        "selfhost",
    ];
    let scratch = std::env::temp_dir().join(format!("prom-selfhost-broken-{}", std::process::id()));
    let mut read = Read::default();
    let mut failures = vec![];
    let mut tally = Tally::default();
    for k in 0..cases {
        let dir = scratch.join(format!("case{k}"));
        std::fs::create_dir_all(&dir).unwrap();
        let target = if next(&mut seed).is_multiple_of(3) {
            // One file of a project broken; the project or that file checked.
            copy_dir(
                &root().join(projects[next(&mut seed) % projects.len()]),
                &dir,
            );
            let _ = std::fs::remove_dir_all(dir.join("samples"));
            let mut in_project = vec![];
            prom_files(&dir, &mut in_project);
            let victim = in_project[next(&mut seed) % in_project.len()].clone();
            let src = std::fs::read_to_string(&victim).unwrap();
            std::fs::write(&victim, broken(&src, &mut seed)).unwrap();
            if next(&mut seed).is_multiple_of(2) {
                dir.clone()
            } else {
                victim
            }
        } else {
            // One file on its own, with or without a prom.toml.
            let f = &files[next(&mut seed) % files.len()];
            let src = std::fs::read_to_string(f).unwrap();
            let file = dir.join("main.prom");
            std::fs::write(&file, broken(&src, &mut seed)).unwrap();
            if next(&mut seed).is_multiple_of(2) {
                std::fs::write(dir.join("prom.toml"), "[project]\nname = \"broken\"\n").unwrap();
            }
            file
        };
        let (want, _, diff) = compare(&sh, &mut read, &target);
        tally.add(&want);
        match diff {
            Some(d) => failures.push(format!("case {k}, {}:\n{d}", target.display())),
            None => {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }
    let codes: Vec<String> = tally
        .codes
        .iter()
        .map(|(c, n)| format!("{c} {n}"))
        .collect();
    eprintln!("diagnostics compared, by code: {}", codes.join(", "));
    eprintln!("compared: {}", tally.summary());
    eprintln!("{cases} broken inputs, {} differ", failures.len());
    assert!(
        failures.is_empty(),
        "the prom checker differs from the Rust checker (the inputs are kept):\n\n{}",
        failures.join("\n\n")
    );
    let _ = std::fs::remove_dir_all(&scratch);
}
