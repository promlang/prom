//! `prom check <file>` and `prom test <file>` with no `prom.toml` report on
//! that file and the modules it uses, not on every file in the folder
//! (spec §2.1).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn folder() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("prom-cli-{}", std::process::id()));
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
