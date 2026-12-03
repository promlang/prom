//! `prom check <file>` and `prom test <file>` with no `prom.toml` report on
//! that file and the modules it uses, not on every file in the folder
//! (spec §2.1).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn folder() -> PathBuf {
    folder_named("prom-cli")
}

/// The files of [`folder`] in a folder of their own, so tests running at
/// the same time do not share one.
fn folder_named(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let files = [
        (
            "main.prom",
            "flow main message as text, gives text:\n    set r to run helper.shout\n    stop with r\n\ntest \"main works\":\n    message: \"hi\"\n    expect stop: \"hi!\"\n",
        ),
        (
            "helper.prom",
            "flow shout message as text, gives text:\n    finish with message + \"!\"\n\ntest \"helper works\":\n    message: \"hi\"\n    expect stop: \"hi!\"\n",
        ),
        // Broken, and not used by main.prom.
        (
            "broken.prom",
            "flow broken message as text, gives text:\n    finish with nothing_here\n",
        ),
        (
            "other.prom",
            "flow other answer as text, gives text:\n    stop with answer\n\ntest \"other works\":\n    answer: \"hi\"\n    expect stop: \"hi\"\n",
        ),
    ];
    for (name, text) in files {
        std::fs::write(dir.join(name), text).unwrap();
    }
    dir
}

fn prom(dir: &Path, args: &[&str]) -> (Output, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_prom"))
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    (out, stdout, stderr)
}

#[test]
fn a_lone_file_is_checked_with_what_it_uses() {
    let dir = folder();

    let (out, stdout, stderr) = prom(&dir, &["check", "main.prom"]);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(
        stdout.contains("/main\n") && stdout.contains("/helper\n"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("/broken") && !stdout.contains("/other"),
        "{stdout}"
    );
    assert!(stderr.is_empty(), "{stderr}");
    assert!(stdout.contains("ok: 0 errors, 0 warnings"), "{stdout}");

    // The folder as a whole still reports everything.
    let (out, stdout, stderr) = prom(&dir, &["check", "."]);
    assert!(!out.status.success(), "{stdout}");
    assert!(
        stderr.contains("broken.prom") && stderr.contains("W0245"),
        "{stderr}"
    );

    // Tests: only the named file's.
    let (out, stdout, _) = prom(&dir, &["test", "main.prom", "--offline"]);
    assert!(out.status.success(), "{stdout}");
    assert!(stdout.contains("main works"), "{stdout}");
    assert!(
        !stdout.contains("helper works") && !stdout.contains("other works"),
        "{stdout}"
    );
    assert!(stdout.contains("1 passed"), "{stdout}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// `prom check --selfhost` prints exactly what `prom check` prints, and
/// exits the same way, with `--json` too; `--selfhost=compare` finds that
/// the two checkers agree.
#[test]
fn the_checker_written_in_prom_prints_the_same() {
    let dir = std::env::temp_dir().join(format!("prom-cli-selfhost-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let files = [
        (
            "main.prom",
            "flow main message as text, gives text:\n    set r to run helper.shout\n    finish with r\n",
        ),
        (
            "helper.prom",
            "flow shout message as text, gives text:\n    finish with message + \"!\" @\n\ntest \"helper works\":\n    message: \"hi\"\n    expect result: \"hi!\"\n",
        ),
        (
            "broken.prom",
            "flow broken message as text, gives text:\n    when message + 1 is 2:\n        finish with nothing_here\n  set x to \"open\n",
        ),
    ];
    for (name, text) in files {
        std::fs::write(dir.join(name), text).unwrap();
    }
    for target in [".", "main.prom", "broken.prom"] {
        for json in [false, true] {
            let mut rust = vec!["check", target];
            if json {
                rust.push("--json");
            }
            let mut selfhost = rust.clone();
            selfhost.push("--selfhost");
            let (want, want_out, want_err) = prom(&dir, &rust);
            let (got, got_out, got_err) = prom(&dir, &selfhost);
            assert_eq!(want_out, got_out, "stdout of {selfhost:?}");
            assert_eq!(want_err, got_err, "stderr of {selfhost:?}");
            assert_eq!(want.status.code(), got.status.code(), "{selfhost:?}");
        }
        let (out, stdout, _) = prom(&dir, &["check", target, "--selfhost=compare"]);
        assert!(out.status.success(), "{stdout}");
        assert!(stdout.starts_with("same: "), "{stdout}");
    }
    let (_, _, stderr) = prom(&dir, &["check", "."]);
    for code in ["E0001", "E0004", "E0006", "E0116", "E0240"] {
        assert!(stderr.contains(code), "no {code} in:\n{stderr}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `prom run --selfhost` and `prom test --selfhost` read and check the
/// program with the front end written in prom and run the trees of its
/// parser: they print exactly what `prom run` and `prom test` print, and
/// exit the same way, problems included. `--selfhost=compare` prints the
/// same too, after a line on stderr saying that both front ends agree.
#[test]
fn run_and_test_with_the_front_end_written_in_prom() {
    let dir = folder_named("prom-cli-front");
    std::fs::write(
        dir.join("counts.prom"),
        "item has:\n    name: text\n    count: integer\n\nflow total items as list of item, gives integer:\n    set sum to 0\n    for each i in items:\n        set sum to sum + i.count\n    finish with sum\n\nflow report items as list of item, gives text:\n    set lines to []\n    for each i in items:\n        add i.name + \": \" + text_of(i.count) to lines\n    set s to run total with items: items\n    finish with join(lines, \", \") + \" (\" + text_of(s) + \")\"\n\ntest \"total\" for total:\n    items: [item { name: \"a\", count: 2 }, item { name: \"b\", count: 3 }]\n    expect result: 5\n",
    )
    .unwrap();
    let input = r#"{"items": [{"name": "pens", "count": 3}, {"name": "ink", "count": 4}]}"#;
    let cases: Vec<Vec<&str>> = vec![
        vec![
            "run",
            "counts.prom",
            "--flow",
            "report",
            "--input",
            input,
            "--no-trace",
        ],
        vec![
            "run",
            "counts.prom",
            "--flow",
            "total",
            "--input",
            "{}",
            "--no-trace",
        ],
        vec!["run", "main.prom", "hi", "--no-trace"],
        vec!["run", "broken.prom", "hi", "--no-trace"],
        vec!["test", "main.prom"],
        vec!["test", "counts.prom", "--offline"],
        vec!["test", "."],
    ];
    for rust in cases {
        let (want, want_out, want_err) = prom(&dir, &rust);
        let mut selfhost = rust.clone();
        selfhost.push("--selfhost");
        let (got, got_out, got_err) = prom(&dir, &selfhost);
        assert_eq!(want_out, got_out, "stdout of {selfhost:?}");
        assert_eq!(want_err, got_err, "stderr of {selfhost:?}");
        assert_eq!(want.status.code(), got.status.code(), "{selfhost:?}");

        let mut compare = rust.clone();
        compare.push("--selfhost=compare");
        let (got, got_out, got_err) = prom(&dir, &compare);
        assert_eq!(want_out, got_out, "stdout of {compare:?}: {got_err}");
        let (first, rest) = got_err.split_once('\n').unwrap_or_default();
        assert!(first.starts_with("same: "), "{got_err}");
        assert_eq!(want_err, rest, "stderr of {compare:?}");
        assert_eq!(want.status.code(), got.status.code(), "{compare:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
