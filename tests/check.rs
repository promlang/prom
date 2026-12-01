//! `prom check` against the examples (must be clean) and against fixtures that
//! are wrong on purpose. Each fixture's first line lists the diagnostic codes
//! it must produce, e.g. `# expect: E0260 E0270`. Nothing more, nothing less.

use prom::check;
use prom::loader;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn codes(path: &Path) -> BTreeSet<String> {
    let (program, mut diags) = loader::load(path);
    diags.extend(check::check(&program).diagnostics);
    diags.iter().map(|d| d.code.to_string()).collect()
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn examples_are_clean() {
    for f in [
        "examples/support/support.prom",
        "examples/invoice/invoice.prom",
    ] {
        let got = codes(&root().join(f));
        assert!(got.is_empty(), "{f} should check cleanly, got {got:?}");
    }
}

#[test]
fn error_fixtures() {
    let dir = root().join("tests/fixtures/errors");
    let mut files: Vec<PathBuf> = vec![];
    for entry in std::fs::read_dir(&dir).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().is_some_and(|e| e == "prom") {
            files.push(p);
        }
    }
    files.push(dir.join("cycle/a.prom"));
    files.sort();
    assert!(files.len() >= 20, "fixtures went missing");

    let mut failures = vec![];
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap();
        let first = text.lines().next().unwrap_or_default();
        let expected: BTreeSet<String> = first
            .strip_prefix("# expect:")
            .unwrap_or_else(|| panic!("{} must start with `# expect: CODE...`", f.display()))
            .split_whitespace()
            .map(String::from)
            .collect();
        let got = codes(f);
        if got != expected {
            failures.push(format!(
                "{}: expected {expected:?}, got {got:?}",
                f.strip_prefix(&dir).unwrap().display()
            ));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}
