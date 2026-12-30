//! `prom ast`: the JSON parse tree described in `spec/ast.md`.

use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod common;
use common::TempDir;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn dump(path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_prom"))
        .arg("ast")
        .arg(path)
        .env("NO_COLOR", "1")
        .output()
        .expect("run prom ast")
}

fn prom_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            prom_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "prom") {
            out.push(path);
        }
    }
}

/// Every node kind of `spec/ast.md` §4.
const KINDS: &[&str] = &[
    "file",
    // declarations
    "use",
    "record_type",
    "field_decl",
    "choice_type",
    "option",
    "knowledge",
    "flow",
    "input",
    "test",
    "test_input",
    "pretend",
    "expect_steps",
    "expect_stop",
    "expect_result",
    // types
    "named_type",
    "yes_no_type",
    "list_type",
    "one_of_type",
    "table_type",
    "outcome_type",
    "handle_type",
    // statements
    "ask",
    "set",
    "add",
    "set_entry",
    "remove",
    "if",
    "when",
    "when_arm",
    "for_each",
    "for_range",
    "repeat_while",
    "finish",
    "stop",
    "hand_over",
    "together",
    "expression",
    // expressions
    "integer",
    "number",
    "text",
    "yes_no",
    "missing",
    "name",
    "field",
    "index",
    "call",
    "run",
    "argument",
    "unary",
    "binary",
    "one_of",
    "list",
    "new_table",
    "has",
    "record",
    "field_value",
    "update",
];

/// Where a node starts and where it ends, as (line, column) pairs.
type Range = ((u64, u64), (u64, u64));

fn range(o: &serde_json::Map<String, Value>) -> Range {
    let n = |k: &str| o[k].as_u64().unwrap();
    ((n("line"), n("col")), (n("end_line"), n("end_col")))
}

/// Checks the shape every node shares, and collects the kinds seen. A node
/// ends at or after its start, and lies inside the node that holds it.
fn walk(v: &Value, seen: &mut BTreeSet<String>, at: &str) {
    walk_in(v, None, seen, at);
}

fn walk_in(v: &Value, parent: Option<Range>, seen: &mut BTreeSet<String>, at: &str) {
    match v {
        Value::Object(o) => {
            let kind = o["kind"].as_str().unwrap();
            assert!(KINDS.contains(&kind), "{at}: unknown node kind {kind}");
            assert!(o["line"].as_u64().unwrap() >= 1, "{at}: {kind}");
            assert!(o["col"].as_u64().unwrap() >= 1, "{at}: {kind}");
            let (start, end) = range(o);
            assert!(start <= end, "{at}: {kind} ends before it starts");
            if let Some((p_start, p_end)) = parent {
                assert!(
                    p_start <= start && end <= p_end,
                    "{at}: {kind} {start:?}..{end:?} is not inside {p_start:?}..{p_end:?}"
                );
            }
            seen.insert(kind.to_string());
            o.values()
                .for_each(|child| walk_in(child, Some((start, end)), seen, at));
        }
        Value::Array(items) => items.iter().for_each(|i| walk_in(i, parent, seen, at)),
        _ => {}
    }
}

/// In the printed text, every object starts with the keys `kind`, `line`,
/// `col`, `end_line`, `end_col` in that order (serde_json sorts keys, so
/// this reads the text).
fn node_keys_first(text: &str, at: &str) {
    let lines: Vec<&str> = text.lines().map(str::trim_start).collect();
    for (i, l) in lines.iter().enumerate() {
        if l.ends_with('{') {
            let next = &lines[i + 1..i + 6];
            assert!(
                next[0].starts_with("\"kind\": ")
                    && next[1].starts_with("\"line\": ")
                    && next[2].starts_with("\"col\": ")
                    && next[3].starts_with("\"end_line\": ")
                    && next[4].starts_with("\"end_col\": "),
                "{at}: line {}: {next:?}",
                i + 2
            );
        }
    }
}

/// Every `.prom` file in the repository dumps without panicking or hanging,
/// into valid JSON whose root is a `file` node and whose objects are all
/// nodes. Files that are wrong on purpose exit 1, never anything else.
#[test]
fn every_prom_file_dumps() {
    let mut files = vec![];
    for dir in ["examples", "tests/fixtures", "selfhost"] {
        prom_files(&root().join(dir), &mut files);
    }
    assert!(files.len() > 20, "found only {files:?}");
    for f in &files {
        let out = dump(f);
        let code = out.status.code();
        assert!(
            matches!(code, Some(0 | 1)),
            "{}: exit {code:?}\n{}",
            f.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).unwrap();
        let v: Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("{}: bad JSON: {e}", f.display()));
        assert_eq!(v["kind"], "file", "{}", f.display());
        assert!(v["declarations"].is_array(), "{}", f.display());
        walk(&v, &mut BTreeSet::new(), &f.display().to_string());
        node_keys_first(&stdout, &f.display().to_string());
        if code == Some(0) {
            // Warnings only (W0120 in the fixtures that keep old calls).
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.lines().all(|l| !l.starts_with("error")),
                "{}",
                f.display()
            );
        } else {
            assert!(!out.stderr.is_empty(), "{}", f.display());
        }
    }
}

/// The exact output for a sample that uses every node kind.
/// `PROM_BLESS=1 cargo test --test ast` rewrites the expected file.
#[test]
fn golden_every_node() {
    let src = root().join("tests/fixtures/ast/every_node.prom");
    let golden = root().join("tests/fixtures/ast/every_node.json");
    let out = dump(&src);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let got = String::from_utf8(out.stdout).unwrap();
    if std::env::var_os("PROM_BLESS").is_some() {
        std::fs::write(&golden, &got).unwrap();
    }
    let want = std::fs::read_to_string(&golden).unwrap();
    assert!(got == want, "output differs from {}", golden.display());

    let mut seen = BTreeSet::new();
    walk(&serde_json::from_str(&got).unwrap(), &mut seen, "golden");
    let missing: Vec<&&str> = KINDS.iter().filter(|k| !seen.contains(**k)).collect();
    assert!(missing.is_empty(), "the sample has no {missing:?}");
}

/// A syntax error goes to stderr with exit 1, and the tree the parser
/// recovered is still printed: the bad line is left out and its flow says
/// `has_syntax_errors`.
#[test]
fn syntax_errors_still_print_the_tree() {
    let dir = TempDir::new("prom-ast-err");
    let f = dir.join("bad.prom");
    std::fs::write(
        &f,
        "flow f x as text, gives text:\n    set a to 1 +\n    finish with x\n\nflow g:\n    finish\n",
    )
    .unwrap();
    let out = dump(&f);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("E0100"));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let decls = v["declarations"].as_array().unwrap();
    assert_eq!(decls.len(), 2);
    assert_eq!(decls[0]["name"], "f");
    assert_eq!(decls[0]["has_syntax_errors"], true);
    let body = decls[0]["body"].as_array().unwrap();
    assert_eq!(body.len(), 1);
    assert_eq!(body[0]["kind"], "finish");
    assert_eq!(body[0]["line"], 3);
    assert_eq!(decls[1]["has_syntax_errors"], false);
}

/// No file, two files, or a file that cannot be read: exit 2, nothing on
/// stdout.
#[test]
fn usage_errors_exit_2() {
    let bin = env!("CARGO_BIN_EXE_prom");
    for args in [
        vec!["ast"],
        vec!["ast", "a.prom", "b.prom"],
        vec!["ast", "/no/such/file.prom"],
    ] {
        let out = Command::new(bin).args(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
}
