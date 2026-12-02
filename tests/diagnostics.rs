//! `prom check --json` (`spec/diagnostics.md`): the reference format for the
//! checker written in prom.
//!
//! - Every `.prom` file and every project under `examples/`, `tests/fixtures/`
//!   and `selfhost/` gives one valid document, in the documented shape and
//!   order, that agrees with what `prom check` prints for people.
//! - Each error fixture gives exactly the codes of its `# expect:` line.
//! - A small project with several files gives exactly
//!   `tests/fixtures/diagnostics/golden.json`.
//! - Columns count characters, as in `prom tokens` and `prom ast`, not
//!   UTF-16 code units or bytes.

use serde_json::Value as Json;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn prom(cwd: &Path, args: &[&str]) -> Run {
    let out = Command::new(env!("CARGO_BIN_EXE_prom"))
        .args(args)
        .current_dir(cwd)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    Run {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// `prom check --json <target>` from `cwd`: the parsed document, after
/// checking everything the spec promises about it.
fn check_json(cwd: &Path, target: &str) -> Json {
    let run = prom(cwd, &["check", "--json", target]);
    let name = format!("prom check --json {target} (in {})", cwd.display());
    assert!(
        run.stderr.is_empty(),
        "{name}: wrote to stderr:\n{}",
        run.stderr
    );
    assert!(run.stdout.ends_with("}\n"), "{name}: no final newline");
    let doc: Json = serde_json::from_str(&run.stdout)
        .unwrap_or_else(|e| panic!("{name}: not JSON ({e}):\n{}", run.stdout));
    validate(&name, &doc);
    let errors = doc["errors"].as_u64().unwrap();
    assert_eq!(
        run.code,
        if errors > 0 { 1 } else { 0 },
        "{name}: exit code"
    );
    agrees_with_text(&name, cwd, target, &doc);
    doc
}

fn keys(v: &Json) -> Vec<&str> {
    v.as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn sorted(mut v: Vec<&'static str>) -> Vec<&'static str> {
    v.sort();
    v
}

/// The shape of spec/diagnostics.md §2, and the order of §4.
fn validate(name: &str, doc: &Json) {
    assert_eq!(
        keys(doc),
        sorted(vec![
            "root",
            "has_config",
            "errors",
            "warnings",
            "diagnostics",
            "modules"
        ]),
        "{name}"
    );
    assert!(doc["root"].is_string() && doc["has_config"].is_boolean());
    let diags = doc["diagnostics"].as_array().unwrap();
    let (mut errors, mut warnings) = (0, 0);
    let mut previous: Option<(bool, String, u64, u64, String)> = None;
    for d in diags {
        assert_eq!(
            keys(d),
            sorted(vec![
                "severity", "code", "message", "file", "line", "col", "end_line", "end_col",
                "label", "notes"
            ]),
            "{name}: {d}"
        );
        match d["severity"].as_str().unwrap() {
            "error" => errors += 1,
            "warning" => warnings += 1,
            other => panic!("{name}: severity {other}"),
        }
        let code = d["code"].as_str().unwrap();
        let letter = if d["severity"] == "error" { 'E' } else { 'W' };
        assert!(
            code.len() == 5
                && code.starts_with(letter)
                && code[1..].chars().all(|c| c.is_ascii_digit()),
            "{name}: code {code} for a {}",
            d["severity"]
        );
        assert!(d["message"].as_str().is_some_and(|m| !m.is_empty()));
        assert!(d["label"].is_null() || d["label"].is_string());
        assert!(d["notes"].as_array().unwrap().iter().all(Json::is_string));
        let place = ["line", "col", "end_line", "end_col"].map(|k| d[k].as_u64());
        let key = if d["file"].is_null() {
            assert!(place.iter().all(Option::is_none), "{name}: {d}");
            (false, String::new(), 0, 0, code.to_string())
        } else {
            let file = d["file"].as_str().unwrap();
            assert!(
                !file.starts_with('/') && !file.contains('\\') && !file.contains(".."),
                "{name}: file {file} is not relative to the project"
            );
            let [Some(l), Some(c), Some(el), Some(ec)] = place else {
                panic!("{name}: a diagnostic in a file has no position: {d}")
            };
            assert!(l >= 1 && c >= 1 && (el, ec) >= (l, c), "{name}: {d}");
            (true, file.to_string(), l, c, code.to_string())
        };
        if let Some(prev) = &previous {
            assert!(
                prev <= &key,
                "{name}: out of order: {prev:?} before {key:?}"
            );
        }
        previous = Some(key);
    }
    assert_eq!(doc["errors"].as_u64(), Some(errors), "{name}");
    assert_eq!(doc["warnings"].as_u64(), Some(warnings), "{name}");

    for m in doc["modules"].as_array().unwrap() {
        assert_eq!(keys(m), sorted(vec!["name", "file", "flows"]), "{name}");
        let module = m["name"].as_str().unwrap();
        let file = m["file"].as_str().unwrap();
        assert_eq!(
            format!("/{}", file.trim_end_matches(".prom")),
            module,
            "{name}"
        );
        for f in m["flows"].as_array().unwrap() {
            assert_eq!(
                keys(f),
                sorted(vec!["name", "uses_ai", "steps", "tests", "offline_tests"]),
                "{name}"
            );
            assert!(f["name"].is_string() && f["uses_ai"].is_boolean());
            let steps = f["steps"].as_array().unwrap();
            assert!(steps.iter().all(Json::is_string));
            if !steps.is_empty() {
                assert_eq!(f["uses_ai"], true, "{name}: a flow that asks uses AI");
            }
            assert!(f["offline_tests"].as_u64() <= f["tests"].as_u64());
        }
    }
}

/// The same diagnostics as `prom check` prints for people: the same codes,
/// severities, lines and columns, and the same summary line.
fn agrees_with_text(name: &str, cwd: &Path, target: &str, doc: &Json) {
    let run = prom(cwd, &["check", target]);
    let mut from_text = vec![];
    let mut head: Option<(String, String)> = None;
    for line in run.stderr.lines() {
        if let Some((severity, rest)) = line.split_once('[')
            && (severity == "error" || severity == "warning")
            && let Some((code, _)) = rest.split_once("]: ")
        {
            if code == "E0200" {
                from_text.push(format!("{severity} {code}"));
            } else {
                head = Some((severity.to_string(), code.to_string()));
            }
        } else if let Some(at) = line.trim_start().strip_prefix("--> ")
            && let Some((severity, code)) = head.take()
        {
            let mut parts = at.rsplitn(3, ':');
            let col = parts.next().unwrap();
            let line = parts.next().unwrap();
            from_text.push(format!("{severity} {code} {line}:{col}"));
        }
    }
    let mut from_json: Vec<String> = doc["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            let head = format!(
                "{} {}",
                d["severity"].as_str().unwrap(),
                d["code"].as_str().unwrap()
            );
            match d["line"].as_u64() {
                Some(l) => format!("{head} {l}:{}", d["col"]),
                None => head,
            }
        })
        .collect();
    from_text.sort();
    from_json.sort();
    assert_eq!(from_json, from_text, "{name}: differs from `prom check`");

    let plural = |n: &Json, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    let summary = format!(
        "{}, {}",
        plural(&doc["errors"], "error"),
        plural(&doc["warnings"], "warning")
    );
    assert!(
        run.stdout.trim_end().ends_with(&summary),
        "{name}: `prom check` says\n{}\nthe JSON says {summary}",
        run.stdout
    );
    for m in doc["modules"].as_array().unwrap() {
        let module = m["name"].as_str().unwrap();
        assert!(
            run.stdout.lines().any(|l| l == module),
            "{name}: `prom check` does not list {module}"
        );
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

fn rel(p: &Path) -> String {
    p.strip_prefix(root())
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/")
}

#[test]
fn every_file_and_project_gives_valid_json() {
    let mut files = vec![];
    for dir in ["examples", "tests/fixtures", "selfhost"] {
        prom_files(&root().join(dir), &mut files);
    }
    assert!(files.len() >= 60, "inputs went missing: {}", files.len());

    // Each file, as `prom check <file>` sees it.
    let mut projects = BTreeSet::new();
    for f in &files {
        check_json(&root(), &rel(f));
        // Each folder with a .prom file, as a project.
        projects.insert(f.parent().unwrap().to_path_buf());
    }
    // And each folder that has a prom.toml.
    for f in &files {
        for dir in f.ancestors().skip(1) {
            if dir == root() {
                break;
            }
            if dir.join("prom.toml").is_file() {
                projects.insert(dir.to_path_buf());
            }
        }
    }
    for p in &projects {
        check_json(&root(), &rel(p));
        // From inside the folder too: the root is then `.`.
        let doc = check_json(p, ".");
        if p.join("prom.toml").is_file() {
            assert_eq!(doc["root"], ".");
        }
    }
}

#[test]
fn examples_and_selfhost_are_clean() {
    for target in [
        "examples/support",
        "examples/invoice",
        "examples/reply/reply.prom",
        "examples/shop/shop.prom",
        "examples/review/review.prom",
        "selfhost",
    ] {
        let doc = check_json(&root(), target);
        assert_eq!(doc["diagnostics"], Json::Array(vec![]), "{target}");
        assert!(!doc["modules"].as_array().unwrap().is_empty(), "{target}");
    }
}

// ----- error fixtures -----

const FIXTURE_CONFIG: &str = "[project]\nname = \"fixture\"\n";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("prom-diag-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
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
        .unwrap_or_else(|| panic!("{} must start with `# expect:`", first_file.display()))
        .split_whitespace()
        .map(String::from)
        .collect()
}

fn codes(doc: &Json) -> BTreeSet<String> {
    doc["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["code"].as_str().unwrap().to_string())
        .collect()
}

/// Each fixture is checked as its own project, as `tests/check.rs` does.
#[test]
fn error_fixtures_give_their_expected_codes() {
    let dir = root().join("tests/fixtures/errors");
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        // Not `.prom-cache/`, left by a `prom check` run in place.
        .filter(|p| !p.file_name().unwrap().to_string_lossy().starts_with('.'))
        .collect();
    entries.sort();
    assert!(entries.len() >= 25, "fixtures went missing");

    let mut failures = vec![];
    for entry in &entries {
        let name = entry.file_stem().unwrap().to_string_lossy().to_string();
        let project = temp_dir(&name);
        std::fs::write(project.join("prom.toml"), FIXTURE_CONFIG).unwrap();
        let want = if entry.is_dir() {
            copy_dir(entry, &project);
            expected(&entry.join("main.prom"))
        } else {
            std::fs::copy(entry, project.join(entry.file_name().unwrap())).unwrap();
            expected(entry)
        };
        let doc = check_json(&project, ".");
        let got = codes(&doc);
        if got != want {
            failures.push(format!("{name}: expected {want:?}, got {got:?}"));
        }
        if want.iter().any(|c| c.starts_with('E')) && doc["errors"] == 0 {
            failures.push(format!("{name}: no errors counted"));
        }
        let _ = std::fs::remove_dir_all(&project);
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn prom_toml_problems_are_in_prom_toml() {
    let doc = check_json(&root().join("tests/fixtures/errors/bad_max_repeat"), ".");
    let d = &doc["diagnostics"][0];
    assert_eq!(d["code"], "E0209");
    assert_eq!(d["file"], "prom.toml");
    assert_eq!((&d["line"], &d["col"]), (&Json::from(1), &Json::from(1)));
}

// ----- golden -----

#[test]
fn golden_project() {
    let dir = root().join("tests/fixtures/diagnostics/golden");
    let want = std::fs::read_to_string(root().join("tests/fixtures/diagnostics/golden.json"))
        .unwrap()
        .replace("\r\n", "\n");
    let run = prom(&dir, &["check", "--json"]);
    assert_eq!(run.code, 1);
    assert!(run.stderr.is_empty(), "{}", run.stderr);
    if run.stdout != want {
        panic!(
            "prom check --json differs from tests/fixtures/diagnostics/golden.json; \
             if the change is intended, update that file with:\n  \
             cd tests/fixtures/diagnostics/golden && cargo run -q -- check --json > ../golden.json\n\
             got:\n{}",
            run.stdout
        );
    }
    let doc = check_json(&dir, ".");
    assert_eq!(codes(&doc), expected(&dir.join("main.prom")));
}

// ----- positions -----

#[test]
fn columns_count_characters() {
    let dir = temp_dir("columns");
    // `é` is 2 bytes, `日` 3 bytes, `😀` 4 bytes and 2 UTF-16 code units:
    // each is one character, one column.
    let src =
        "flow f message as text, gives text:\n    set x to \"é日😀\" + nobody\n    finish with x\n";
    std::fs::write(dir.join("main.prom"), src).unwrap();
    let doc = check_json(&dir, "main.prom");
    let _ = std::fs::remove_dir_all(&dir);
    let d = &doc["diagnostics"][0];
    assert_eq!(d["code"], "E0240");
    let line = src.lines().nth(1).unwrap();
    let byte = line.find("nobody").unwrap();
    let chars = line[..byte].chars().count() as u64 + 1;
    let utf16 = line[..byte].encode_utf16().count() as u64 + 1;
    assert_eq!(chars, 22);
    assert_ne!(chars, utf16);
    assert_eq!(d["line"], 2);
    assert_eq!(d["col"], chars);
    assert_eq!(d["end_line"], 2);
    assert_eq!(d["end_col"], chars + "nobody".len() as u64);
}

#[test]
fn exit_codes_are_those_of_prom_check() {
    let r = root();
    assert_eq!(prom(&r, &["check", "--json", "examples/support"]).code, 0);
    assert_eq!(prom(&r, &["check", "examples/support", "--json"]).code, 0);
    let missing = prom(&r, &["check", "--json", "no/such/place"]);
    assert_eq!(missing.code, 2);
    assert!(missing.stdout.is_empty());
    assert_eq!(prom(&r, &["check", "--jsn", "examples/support"]).code, 2);
    let golden = prom(
        &r,
        &["check", "--json", "tests/fixtures/diagnostics/golden"],
    );
    assert_eq!(golden.code, 1);
    let help = prom(&r, &["check", "--help"]);
    assert_eq!(help.code, 0);
    assert!(help.stdout.contains("--json") && help.stdout.contains("spec/diagnostics.md"));
}
