//! `prom check <file>` and `prom test <file>` with no `prom.toml` report on
//! that file and the modules it uses, not on every file in the folder
//! (spec §2.1).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[cfg(unix)]
mod common;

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
    prom_with(dir, args, &[])
}

/// [`prom`], with these variables in its environment.
fn prom_with(dir: &Path, args: &[&str], env: &[(&str, &Path)]) -> (Output, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_prom"))
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .envs(env.iter().copied())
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
        same_with_each_front_end(&dir, &rust);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `rust` (a command of `prom`, run in `dir`) prints exactly the same, and
/// exits the same way, with `--selfhost`; with `--selfhost=compare` too,
/// after a line on stderr saying that both front ends agree. Gives what
/// `rust` printed on stdout.
fn same_with_each_front_end(dir: &Path, rust: &[&str]) -> String {
    let (want, want_out, want_err) = prom(dir, rust);
    let mut selfhost = rust.to_vec();
    selfhost.push("--selfhost");
    let (got, got_out, got_err) = prom(dir, &selfhost);
    assert_eq!(want_out, got_out, "stdout of {selfhost:?}");
    assert_eq!(want_err, got_err, "stderr of {selfhost:?}");
    assert_eq!(want.status.code(), got.status.code(), "{selfhost:?}");

    let mut compare = rust.to_vec();
    compare.push("--selfhost=compare");
    let (got, got_out, got_err) = prom(dir, &compare);
    assert_eq!(want_out, got_out, "stdout of {compare:?}: {got_err}");
    let (first, rest) = got_err.split_once('\n').unwrap_or_default();
    assert!(first.starts_with("same: "), "{got_err}");
    assert_eq!(want_err, rest, "stderr of {compare:?}");
    assert_eq!(want.status.code(), got.status.code(), "{compare:?}");
    want_out
}

/// A copy of the example `name`, in a folder of its own.
fn example(name: &str) -> PathBuf {
    let from = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join(name);
    let dir = std::env::temp_dir().join(format!("prom-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        if e.path().is_file() {
            std::fs::copy(e.path(), dir.join(e.file_name())).unwrap();
        }
    }
    dir
}

/// `--estimate` on `prom run` and `prom test` with the front end written in
/// prom: the questions a flow could ask, through the flows it hands over
/// to (found by the checker written in prom), as with the Rust one; and
/// `--selfhost=compare` compares the flows each flow runs too.
#[test]
fn estimates_with_the_front_end_written_in_prom() {
    let dir = example("support");
    let ticket = r#"{"ticket": {"subject": "Refund", "body": "I was charged twice"}}"#;
    for rust in [
        vec!["run", "support.prom", "--estimate", "--input", ticket],
        vec!["run", "billing.prom", "--estimate", "--input", ticket],
        vec!["test", "--estimate"],
        vec!["test", "support.prom", "--estimate", "--no-cache"],
    ] {
        let out = same_with_each_front_end(&dir, &rust);
        assert!(out.contains("ESTIMATE"), "{out}");
    }
    // Through `hand over to`: the questions of billing.prom and bugs.prom.
    let out = same_with_each_front_end(
        &dir,
        &["run", "support.prom", "--estimate", "--input", ticket],
    );
    assert!(
        out.contains("ask billing.assess") && out.contains("ask bugs.summary"),
        "{out}"
    );
    let (_, _, stderr) = prom(&dir, &["test", "--estimate", "--selfhost=compare"]);
    assert!(
        stderr.starts_with("same: both front ends give the same trees, calls and document"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// [`folder_named`], with `shout.prom`: a flow that runs another one and
/// finishes with what it gives.
fn shouting(name: &str) -> PathBuf {
    let dir = folder_named(name);
    std::fs::write(
        dir.join("shout.prom"),
        "flow main message as text, gives text:\n    set r to run helper.shout\n    finish with r\n",
    )
    .unwrap();
    dir
}

/// `prom replay --selfhost` replays a trace on the program as the front end
/// written in prom reads it, with the same output as `prom replay`.
#[test]
fn replay_with_the_front_end_written_in_prom() {
    let dir = shouting("prom-cli-replay");
    let (out, _, stderr) = prom(&dir, &["run", "shout.prom", "hi"]);
    assert!(out.status.success(), "{stderr}");
    let traces: Vec<String> = std::fs::read_dir(dir.join(".prom-traces"))
        .unwrap()
        .flatten()
        .map(|e| format!(".prom-traces/{}", e.file_name().to_string_lossy()))
        .collect();
    let [trace] = traces.as_slice() else {
        panic!("{traces:?}")
    };
    let out = same_with_each_front_end(&dir, &["replay", trace, "--no-trace"]);
    assert!(out.contains("hi!"), "{out}");
    same_with_each_front_end(&dir, &["replay", trace, "--to-test"]);
    // A change to the program since the trace is seen the same way.
    std::fs::write(
        dir.join("helper.prom"),
        "flow shout message as text, gives text:\n    finish with message + \"?\"\n",
    )
    .unwrap();
    let out = same_with_each_front_end(&dir, &["replay", trace, "--no-trace"]);
    assert!(out.contains("hi?"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `prom build --selfhost` compiles the flows of the trees of the parser
/// written in prom: it says the same as `prom build`, and the executable
/// does what the one `prom build` makes does.
#[cfg(unix)]
#[test]
fn build_with_the_front_end_written_in_prom() {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_prom"));
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    if Command::new(&cc).arg("--version").output().is_err() {
        eprintln!("skipped: no C compiler (`{cc}`) to link with");
        return;
    }
    // The runtime library the executable links against.
    let Some(rt) = common::runtime_lib(&exe).unwrap() else {
        return;
    };

    let dir = shouting("prom-cli-build");
    let built = |args: &[&str]| {
        let mut all = vec!["build", "shout.prom", "-o", "program"];
        all.extend(args);
        let (out, stdout, stderr) = prom_with(&dir, &all, &[("PROM_RT_LIB", &rt.path)]);
        let ran = Command::new(dir.join("program"))
            .args(["hi", "--no-trace"])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .output()
            .unwrap_or_else(|e| panic!("cannot run the program built ({e}): {stderr}"));
        let _ = std::fs::remove_file(dir.join("program"));
        (out.status.code(), stdout, stderr, ran)
    };
    let (code, stdout, stderr, ran) = built(&[]);
    if stderr.contains("no native engine") {
        eprintln!("skipped: {stderr}");
        return;
    }
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stderr.starts_with("built program"), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "hi!\n");
    for front in ["--selfhost", "--selfhost=compare"] {
        let (got_code, got_out, got_err, got_ran) = built(&[front]);
        assert_eq!(code, got_code, "{front}: {got_err}");
        assert_eq!(stdout, got_out, "{front}");
        let got_err = match front {
            "--selfhost" => got_err.as_str(),
            _ => {
                let (first, rest) = got_err.split_once('\n').unwrap_or_default();
                assert!(first.starts_with("same: "), "{got_err}");
                rest
            }
        };
        assert_eq!(stderr, got_err, "{front}");
        assert_eq!(ran.stdout, got_ran.stdout, "{front}");
        assert_eq!(ran.stderr, got_ran.stderr, "{front}");
        assert_eq!(ran.status.code(), got_ran.status.code(), "{front}");
    }
    // A program with errors is not built, with the same messages.
    same_with_each_front_end(&dir, &["build", "broken.prom", "-o", "program"]);
    assert!(!dir.join("program").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
