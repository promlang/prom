//! `prom check` against the examples (must be clean) and against fixtures that
//! are wrong on purpose.
//!
//! Each fixture is checked as its own project in a temporary folder, so broken
//! fixtures never see each other. A fixture is either one `.prom` file, or a
//! folder whose `main.prom` starts the same way. The first line lists the
//! diagnostic codes it must produce, e.g. `# expect: E0260`. Nothing more,
//! nothing less.

use prom::{check, project};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const FIXTURE_CONFIG: &str = "[project]\nname = \"fixture\"\n";

fn codes(path: &Path) -> BTreeSet<String> {
    let (p, mut diags) = project::load(path);
    diags.extend(check::check(&p).diagnostics);
    diags.iter().map(|d| d.code.to_string()).collect()
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn temp_project(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("prom-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("prom.toml"), FIXTURE_CONFIG).unwrap();
    dir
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

fn expected(first_file: &Path) -> BTreeSet<String> {
    let text = std::fs::read_to_string(first_file).unwrap();
    text.lines()
        .next()
        .and_then(|l| l.strip_prefix("# expect:"))
        .unwrap_or_else(|| {
            panic!(
                "{} must start with `# expect: CODE...`",
                first_file.display()
            )
        })
        .split_whitespace()
        .map(String::from)
        .collect()
}

#[test]
fn examples_are_clean() {
    for f in [
        "examples/support",
        "examples/invoice",
        "examples/reply/reply.prom",
    ] {
        let got = codes(&root().join(f));
        assert!(got.is_empty(), "{f} should check cleanly, got {got:?}");
    }
}

#[test]
fn error_fixtures() {
    let dir = root().join("tests/fixtures/errors");
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    assert!(entries.len() >= 25, "fixtures went missing");

    let mut failures = vec![];
    for entry in &entries {
        let name = entry.file_stem().unwrap().to_string_lossy().to_string();
        let project = temp_project(&name);
        let want = if entry.is_dir() {
            copy_dir(entry, &project);
            expected(&entry.join("main.prom"))
        } else {
            std::fs::copy(entry, project.join(entry.file_name().unwrap())).unwrap();
            expected(entry)
        };
        let got = codes(&project);
        if got != want {
            failures.push(format!("{name}: expected {want:?}, got {got:?}"));
        }
        let _ = std::fs::remove_dir_all(&project);
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn file_names_must_be_ascii() {
    let project = temp_project("file-name");
    std::fs::write(
        project.join("Đơn hàng.prom"),
        "flow f message as text, gives text:\n    finish with message\n",
    )
    .unwrap();
    let got = codes(&project);
    let _ = std::fs::remove_dir_all(&project);
    assert_eq!(got, BTreeSet::from(["E0205".to_string()]));
}

#[test]
fn single_file_runs_without_config() {
    // Like a .php file on cheap hosting: no prom.toml, built-in models.
    let dir = std::env::temp_dir().join(format!("prom-test-{}-lone", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("lone.prom");
    std::fs::write(&file, "flow f message as text, gives text:\n    ask x, answer is text, using fast:\n        Rewrite it.\n    finish with x\n").unwrap();
    let (p, mut diags) = project::load(&file);
    diags.extend(check::check(&p).diagnostics);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!p.has_config);
    assert!(diags.is_empty(), "{diags:?}");
}
