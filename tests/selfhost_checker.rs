//! The prom checker written in prom (`selfhost/checker.prom`) reports what
//! the Rust checker reported when it was the reference: the whole document
//! of `prom check --json` (`spec/diagnostics.md`), its diagnostics of every
//! code and the summary of the modules, kept as a hash of the document for
//! each target in `tests/fixtures/golden/checker.txt` (spec/typed.md
//! §6.60).
//!
//! For every `.prom` file and every project under `examples/`,
//! `tests/fixtures/` and `selfhost/`, and for each error fixture checked as
//! a project of its own, the test loads the project as `prom check` does,
//! reads each file with the prom lexer and parser (`selfhost/lexer.prom`,
//! `selfhost/parser.prom`), gives the files to the prom checker, and
//! compares the document it gives, written as `prom check --json` writes
//! it, with the one kept: every diagnostic's code, severity, file, range,
//! message, label and notes, the summary (`modules`, and for each flow
//! `uses_ai`, `steps`, `tests` and `offline_tests`) and the counts.
//!
//! The syntax errors come from the prom lexer and parser too; only the
//! problems found while loading the project (a file that cannot be read, a
//! file name that is not a module path, prom.toml) come from Rust, and are
//! given to the prom checker as `earlier`.
//!
//! Everything runs in-process on the interpreter, through `prom::selfhost`
//! (what `prom check --selfhost` runs), with an AI that refuses every
//! question.

use prom::check_json;
use prom::project;

use prom::selfhost::{self, Session};
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

mod common;
use common::TempDir;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn load_selfhost() {
    // The sources built into the binary are the files of `selfhost/`, and
    // they check: the project with every tree, and the one the selfhost
    // programs run in (their declarations, when their program is linked
    // into prom) has the same modules.
    let sh = selfhost::selfhost();
    let whole = selfhost::whole();
    let (on_disk, _) = project::load(&root().join("selfhost"));
    let names = |p: &project::Project| p.modules.iter().map(|m| m.rel.clone()).collect::<Vec<_>>();
    assert_eq!(
        names(whole),
        names(&on_disk),
        "the modules built in (src/selfhost.rs) are not those of selfhost/"
    );
    assert_eq!(names(sh.project), names(whole));
    for m in &whole.modules {
        let on_disk = std::fs::read_to_string(root().join("selfhost").join(&m.path)).unwrap();
        assert!(
            whole.sources.get(m.file).text() == on_disk,
            "the embedded source of {} is out of date",
            m.rel
        );
    }
    let mut diags = sh.problems.clone();
    diags.extend(selfhost::problems_of(whole));
    assert!(diags.is_empty(), "selfhost does not check: {diags:?}");
}

/// The document of the prom checker, and how long it took, lexing and
/// parsing included (a file met before is read once).
fn prom_document(session: &mut Session, target: &Path) -> Result<(Json, Duration), String> {
    let (p, earlier, _) = project::load_apart(target);
    let started = Instant::now();
    let doc = session.check(&p, &earlier, ".")?;
    Ok((doc, started.elapsed()))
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

/// The document of the prom checker, how long it took, and the document
/// as `prom check --json` writes it, as kept in the golden file: the folders
/// of `places` (the scratch folder, the repository) written as `<0>`, `<1>`,
/// ..., where a message names a file by its whole path ([`shown`]).
fn output(session: &mut Session, target: &Path, places: &[&Path]) -> (Json, Duration, String) {
    match prom_document(session, target) {
        Ok((doc, took)) => {
            let out = check_json::write_document(&shown(doc.clone(), places));
            (doc, took, out)
        }
        Err(e) => (
            Json::Null,
            Duration::ZERO,
            format!("the prom checker failed: {e}"),
        ),
    }
}

/// `doc` with each text that names one of `places` naming it `<0>`, `<1>`,
/// ..., and with `/` between the parts of that path, whatever the machine
/// and wherever its temporary folder is.
fn shown(doc: Json, places: &[&Path]) -> Json {
    match doc {
        Json::String(mut t) => {
            let mut named = false;
            for (i, p) in places.iter().enumerate() {
                // As prom names the folder (`project::canonicalize`, which
                // follows links: `/var` is `/private/var` on macOS, and
                // gives Windows its long names), then as it was given.
                let canonical = prom::project::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
                for p in [canonical.display().to_string(), p.display().to_string()] {
                    if t.contains(&p) {
                        t = t.replace(&p, &format!("<{i}>"));
                        named = true;
                    }
                }
            }
            if named {
                t = t.replace('\\', "/");
            }
            Json::String(t)
        }
        Json::Array(items) => Json::Array(items.into_iter().map(|v| shown(v, places)).collect()),
        Json::Object(m) => {
            Json::Object(m.into_iter().map(|(k, v)| (k, shown(v, places))).collect())
        }
        other => other,
    }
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
        // Not `.prom-cache/`, left by a `prom check` run in place.
        .filter(|p| !p.file_name().unwrap().to_string_lossy().starts_with('.'))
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
fn the_prom_checker_gives_the_documents_kept() {
    // The lexer, the parser and the checker are recursive; give the
    // interpreter room.
    selfhost::on_large_stack(compare_all);
}

fn compare_all() {
    load_selfhost();
    let scratch = TempDir::new("prom-selfhost-checker");
    let cases = targets(&scratch);

    let started = Instant::now();
    let mut session = Session::new();
    let mut outputs = vec![];
    let mut tally = Tally::default();
    for (name, target) in &cases {
        let one = Instant::now();
        let (doc, took, out) = output(&mut session, target, &[&*scratch, root().as_path()]);
        tally.add(&doc);
        eprintln!(
            "{:>7} ms  {:>7} ms prom  {:>3} diagnostics  {name}",
            one.elapsed().as_millis(),
            took.as_millis(),
            doc["diagnostics"].as_array().map_or(0, Vec::len)
        );
        outputs.push((name.clone(), out));
    }
    let _ = std::fs::remove_dir_all(&scratch);
    let failures = common::golden_hashes("checker.txt", &outputs);
    eprintln!(
        "{} targets, {} differ, in {:.1} s; checked: {}",
        cases.len(),
        failures.len(),
        started.elapsed().as_secs_f64(),
        tally.summary()
    );
    assert!(
        failures.is_empty(),
        "the prom checker differs from the documents kept:\n{}",
        failures.join("\n")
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
/// the same way (`tests/fixtures/golden/checker-broken.txt`, for the cases
/// and the seed by default; other ones are only checked). Slow, so not run
/// by default:
///
/// ```sh
/// PROM_CASES=3000 PROM_SEED=7 cargo test --release --test selfhost_checker -- --ignored --nocapture
/// ```
#[test]
#[ignore]
fn the_prom_checker_gives_the_documents_kept_on_broken_inputs() {
    selfhost::on_large_stack(compare_broken);
}

fn compare_broken() {
    load_selfhost();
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
    let kept = cases == 300 && seed == 7;
    let scratch = TempDir::new("prom-selfhost-broken");
    let mut session = Session::new();
    let mut failures = vec![];
    let mut outputs = vec![];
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
        let (doc, _, out) = output(&mut session, &target, &[&*scratch, root().as_path()]);
        tally.add(&doc);
        if doc.is_null() {
            failures.push(format!("case {k}, {}:\n{out}", target.display()));
        }
        outputs.push((format!("case {k}"), out));
    }
    if kept {
        failures.extend(common::golden_hashes("checker-broken.txt", &outputs));
    }
    let codes: Vec<String> = tally
        .codes
        .iter()
        .map(|(c, n)| format!("{c} {n}"))
        .collect();
    eprintln!("diagnostics found, by code: {}", codes.join(", "));
    eprintln!("checked: {}", tally.summary());
    eprintln!("{cases} broken inputs, {} differ", failures.len());
    assert!(
        failures.is_empty(),
        "the prom checker differs from the documents kept:\n\n{}",
        failures.join("\n\n")
    );
    let _ = std::fs::remove_dir_all(&scratch);
}
