//! `prom check` against the examples (must be clean) and against fixtures that
//! are wrong on purpose: the checker written in prom, as `prom check` runs it
//! (spec/typed.md §6.60).
//!
//! Each fixture is checked as its own project in a temporary folder, so broken
//! fixtures never see each other. A fixture is either one `.prom` file, or a
//! folder whose `main.prom` starts the same way. The first line lists the
//! diagnostic codes it must produce, e.g. `# expect: E0260`. Nothing more,
//! nothing less.

use prom::diag::Diagnostic;
use prom::project::Project;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

mod common;
use common::TempDir;

const FIXTURE_CONFIG: &str = "[project]\nname = \"fixture\"\n";

/// The project at `path`, the problems `prom check` reports for it, and its
/// document (`prom check --json`), from the checker written in prom.
fn checked(path: &Path) -> (Project, Vec<Diagnostic>, serde_json::Value) {
    let (p, doc) = prom::selfhost::check(path, |_| ".".to_string());
    let doc = doc.unwrap_or_else(|e| panic!("{}: the checker failed: {e}", path.display()));
    let diags = prom::selfhost::diagnostics(&p, &doc);
    (p, diags, doc)
}

/// Each flow of a document's modules: its name, its tests and its offline
/// tests.
fn flows(doc: &serde_json::Value) -> Vec<(String, usize, usize)> {
    let n = |v: &serde_json::Value| v.as_u64().unwrap_or(0) as usize;
    doc["modules"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| m["flows"].as_array().into_iter().flatten())
        .map(|f| {
            let name = f["name"].as_str().unwrap_or_default().to_string();
            (name, n(&f["tests"]), n(&f["offline_tests"]))
        })
        .collect()
}

fn codes(path: &Path) -> BTreeSet<String> {
    let (_, diags, _) = checked(path);
    diags.iter().map(|d| d.code.to_string()).collect()
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn temp_project(name: &str) -> TempDir {
    let dir = TempDir::new(&format!("prom-test-{name}"));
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
        "examples/shop/shop.prom",
        "examples/review/review.prom",
        "examples/email-triage/email-triage.prom",
        "examples/invoice-check/invoice-check.prom",
        "examples/moderation",
        "examples/faq-bot/faq-bot.prom",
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
        // Not `.prom-cache/`, left by a `prom check` run in place.
        .filter(|p| !p.file_name().unwrap().to_string_lossy().starts_with('.'))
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
    let dir = TempDir::new("prom-test-lone");
    let file = dir.join("lone.prom");
    std::fs::write(&file, "flow f message as text, gives text:\n    ask x, answer is text, using fast:\n        Rewrite it.\n    finish with x\n").unwrap();
    let (p, diags, _) = checked(&file);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!p.has_config);
    assert!(diags.is_empty(), "{diags:?}");
}

/// Check `text` as a lone file; return each flow's (tests, offline tests).
fn test_counts(name: &str, text: &str) -> Vec<(String, usize, usize)> {
    let project = temp_project(name);
    std::fs::write(project.join("main.prom"), text).unwrap();
    let (_, diags, doc) = checked(&project);
    let _ = std::fs::remove_dir_all(&project);
    assert!(diags.is_empty(), "{name}: {diags:?}");
    flows(&doc)
}

#[test]
fn examples_count_offline_tests_honestly() {
    // Every one of these runs with `prom test --offline`.
    for (f, flow, n) in [
        ("examples/reply/reply.prom", "reply", 4),
        ("examples/invoice", "process", 2),
    ] {
        let (_, _, doc) = checked(&root().join(f));
        let flows = flows(&doc);
        let s = flows.iter().find(|s| s.0 == flow).unwrap();
        assert_eq!((s.1, s.2), (n, n), "{f}");
    }
}

#[test]
fn expect_stop_needs_only_the_questions_on_its_path() {
    let src = "\
flow route message as text, gives text:
    ask kind, answer is one of question, spam:
        Classify it.
    when kind is question:
        ask reply, answer is text:
            Answer it.
        finish with reply
    when kind is spam:
        stop with \"spam\"

test \"spam stops\":
    message: \"win\"
    pretend kind is spam
    expect stop: \"spam\"

test \"quoted answer picks the branch too\":
    message: \"win\"
    pretend kind is \"spam\"
    expect stop: \"spam\"

test \"no pretend\":
    message: \"win\"
    expect stop: \"spam\"
";
    assert_eq!(test_counts("stop-path", src), vec![("route".into(), 3, 2)]);
}

#[test]
fn if_and_loops_count_every_branch() {
    let src = "\
flow f message as text, gives text:
    ask kind, answer is one of a, b:
        Pick.
    if message is \"x\":
        ask extra, answer is text:
            More.
    for each w in message split by \" \":
        ask word, answer is text:
            Word.
    stop with \"done\"

test \"if may ask extra\":
    message: \"x\"
    pretend kind is a
    pretend word is \"w\"
    expect stop: \"done\"

test \"every question pinned\":
    message: \"x\"
    pretend kind is a
    pretend extra is \"e\"
    pretend word is \"w\"
    expect stop: \"done\"
";
    assert_eq!(test_counts("stop-if", src), vec![("f".into(), 2, 1)]);
}

#[test]
fn only_paths_to_the_expected_stop_count() {
    // Like examples/invoice: a check stops before the later questions.
    let src = "\
flow f message as text, gives text:
    ask kind, answer is text:
        Pick.
    if kind is \"bad\":
        stop with \"bad input\"
    ask more, answer is text:
        More.
    if more is \"\":
        stop with \"empty\"
    finish with more

test \"bad input stops early\":
    message: \"x\"
    pretend kind is \"bad\"
    expect stop: \"bad input\"

test \"empty needs more\":
    message: \"x\"
    pretend kind is \"ok\"
    expect stop: \"empty\"
";
    assert_eq!(test_counts("stop-target", src), vec![("f".into(), 2, 1)]);
}

#[test]
fn questions_of_a_flow_run_on_the_way_count() {
    let src = "\
flow helper message as text, gives text:
    ask tone, answer is text:
        Tone.
    finish with tone

flow f message as text, gives text:
    set t to run helper
    stop with \"after helper\"

test \"helper unpinned\" for f:
    message: \"x\"
    expect stop: \"after helper\"

test \"helper pinned\" for f:
    message: \"x\"
    pretend helper.tone is \"calm\"
    expect stop: \"after helper\"
";
    let counts = test_counts("stop-run", src);
    assert!(counts.contains(&("f".into(), 2, 1)), "{counts:?}");
}

#[test]
fn answer_as_a_name_is_a_warning_everywhere() {
    let src = "\
flow f answer as text, gives text:
    ask a, answer is text:
        Hi.
    finish with a

flow g message as text, gives text:
    ask answer, answer is text:
        Hi.
    set n to 0
    for each answer in [\"x\"]:
        set n to n + 1
    finish with answer
";
    let project = temp_project("answer-name");
    std::fs::write(project.join("main.prom"), src).unwrap();
    let (_, diags, _) = checked(&project);
    let _ = std::fs::remove_dir_all(&project);
    let w: Vec<_> = diags.iter().map(|d| d.code).collect();
    assert_eq!(w, vec!["W0245"; 3], "{diags:?}");
}

fn diagnostics_of(name: &str, src: &str) -> Vec<String> {
    let project = temp_project(name);
    std::fs::write(project.join("main.prom"), src).unwrap();
    let (_, diags, _) = checked(&project);
    let _ = std::fs::remove_dir_all(&project);
    diags
        .iter()
        .map(|d| format!("{} {}", d.code, d.message))
        .collect()
}

/// A variable first set to `missing` takes the type of the first value set
/// later, as an optional value (core.md §5.2).
#[test]
fn a_variable_that_starts_missing_takes_its_first_value() {
    let ok = "\
flow f words as list of text, gives text:
    set found to missing
    set seen to missing
    set later to \"1\" as number
    for each w in words:
        if found is missing and w starts with \"a\":
            set found to w
        set seen to [w]
    set later to 2
    if found is not missing:
        finish with found + \"!\"
    if seen is not missing and count of seen > 0 and later is not missing:
        finish with later as text
    finish with \"none\"
";
    assert_eq!(
        diagnostics_of("starts-missing-ok", ok),
        Vec::<String>::new()
    );

    let unchecked = "\
flow f words as list of text, gives text:
    set found to missing
    for each w in words:
        set found to w
    finish with found
";
    let got = diagnostics_of("starts-missing-unchecked", unchecked);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(
        got[0].starts_with("E0250 expected text, found text (optional)"),
        "{got:?}"
    );

    let other_type = "\
flow f, gives integer:
    set n to missing
    set n to 1
    set n to \"one\"
    finish with 0
";
    let got = diagnostics_of("starts-missing-other", other_type);
    assert_eq!(
        got,
        vec!["E0250 expected integer (optional), found text"],
        "{got:?}"
    );
}

#[test]
fn integer_of_gives_an_optional_integer() {
    let src = "\
flow f t as text, gives integer:
    set n to t as integer
    if n is not missing:
        finish with n * 2
    finish with t as integer
";
    let got = diagnostics_of("integer-of", src);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(
        got[0].starts_with("E0250 expected integer, found integer (optional)"),
        "{got:?}"
    );
}

/// Quoted answers (`"needs reply"`) are used verbatim and shown in quotes.
#[test]
fn quoted_answers_are_shown_quoted() {
    let got = diagnostics_of(
        "quoted_answers",
        "\
flow f message as text, gives text:
    ask kind, answer is one of \"needs reply\", spam, \"follow up\":
        Sort it.
    when kind is \"needs reply\":
        finish with \"r\"
    when kind is \"unclear\":
        finish with \"?\"
    if kind is \"needs reply\" or kind is one of spam, \"follow up\":
        finish with \"x\"
    finish with \"y\"
",
    );
    // In the order `prom check` shows them, by place.
    assert_eq!(
        got,
        vec![
            "E0260 no `when` for `spam`, `\"follow up\"`",
            "E0261 `\"unclear\"` is not one of the answers (one of \"needs reply\", spam, \"follow up\")",
            "W0271 this line is never reached",
        ]
    );
}

/// A flow with `gives ..., optional` may end with a plain `finish`; its
/// result is optional for a flow that runs it.
#[test]
fn optional_results() {
    let got = diagnostics_of(
        "optional_results",
        "\
flow maybe message as text, gives text, optional:
    if message is \"\":
        finish
    finish with message

flow uses message as text, gives text:
    set r to run maybe
    if r is not missing:
        finish with r
    hand over to maybe
",
    );
    assert_eq!(
        got,
        vec!["E0250 this flow gives text, but `maybe` gives text (optional)"]
    );
}

/// Two branches that never both run may make the same name; tests name it
/// once (core.md §5.2).
#[test]
fn the_same_name_in_branches_that_exclude_each_other() {
    let got = diagnostics_of(
        "branch_names_ok",
        "\
flow f message as text, gives text:
    ask kind, answer is one of a, b, c:
        Sort it.
    when kind is a:
        ask reply, answer is text:
            A.
    when kind is b:
        ask reply, answer is text:
            B.
    otherwise:
        finish with \"none\"
    finish with reply

test \"b\":
    message: \"x\"
    pretend kind is b
    pretend reply is \"r\"
    expect steps: kind, reply
    expect result: \"r\"
",
    );
    assert!(got.is_empty(), "{got:?}");
}

/// After an `if` whose branch always ends the flow, what the other branch
/// knows holds for the rest of the block (core.md §5.3): the first fixture
/// is clean, and the second one still warns on exactly these lines.
#[test]
fn facts_after_an_early_exit() {
    let clean = root().join("tests/fixtures/errors/narrow_early_exit.prom");
    let got = diagnostics_of("early_exit", &std::fs::read_to_string(clean).unwrap());
    assert!(got.is_empty(), "{got:?}");

    let path = root().join("tests/fixtures/errors/narrow_early_exit_warns.prom");
    let src = std::fs::read_to_string(&path).unwrap();
    let project = temp_project("early_exit_warns");
    std::fs::write(project.join("main.prom"), &src).unwrap();
    let (_, diags, _) = checked(&project);
    let _ = std::fs::remove_dir_all(&project);
    let lines: Vec<(&str, usize)> = diags
        .iter()
        .map(|d| {
            let line = src[..d.span.start as usize].matches('\n').count() + 1;
            (d.code, line)
        })
        .collect();
    assert_eq!(
        lines,
        vec![
            ("W0280", 21), // no branch ends
            ("W0280", 26), // the branch that ends is the one with the value
            ("W0280", 31), // `and`: only one of them may be missing
            ("W0280", 38), // set again
            ("W0280", 44), // the check was inside a loop
            ("W0280", 50), // the check was inside one branch only
            ("W0280", 58), // set again later in the loop
            ("E0259", 65), // `and` of two `is not`: either option may be left
        ]
    );
}

/// Two documents of one name (E0206) are named in the order of their paths,
/// whatever order the file system lists their folders in: the same
/// document on every machine (spec/typed.md §6.60). On APFS these names are
/// listed as `zz`, `main`, `c`, `q`, `x`, `b`; on other file systems in
/// other orders.
#[test]
fn documents_of_one_name_are_named_in_order() {
    let project = temp_project("documents-order");
    for d in ["zz", "main", "c", "q", "x", "b"] {
        std::fs::create_dir_all(project.join(d)).unwrap();
        std::fs::write(project.join(d).join("faq.md"), "x\n").unwrap();
    }
    std::fs::write(
        project.join("m.prom"),
        "flow f q as text, gives text:\n    ask a, answer is text, with faq:\n        Hi.\n    finish with a\n",
    )
    .unwrap();
    let (_, diags, _) = checked(&project);
    let _ = std::fs::remove_dir_all(&project);
    let notes: Vec<&String> = diags
        .iter()
        .filter(|d| d.code == "E0206")
        .flat_map(|d| &d.notes)
        .collect();
    assert_eq!(
        notes,
        [
            "found b/faq.md, c/faq.md, main/faq.md, q/faq.md, x/faq.md, zz/faq.md; declare which one with `knowledge faq from \"...\"`"
        ],
        "{diags:?}"
    );
}
