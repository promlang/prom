//! Reusing AI answers during development (`--reuse-answers`) and estimating
//! a run (`--estimate`), with a stand-in provider: a shell script that logs
//! every call.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const APP: &str = "\
flow reply message as text, gives text:

    ask answer, answer is text, with faq:
        Answer the customer's message using the FAQ.

    finish with answer
";

/// A fresh project: `app.prom`, `faq.md`, and a `prom.toml` whose models
/// ask the stand-in provider `fake`.
fn project(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("prom-answers-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(
        dir.join("prom.toml"),
        "[models.default]\nprovider = \"fake\"\nmodel = \"m1\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("app.prom"), APP).unwrap();
    std::fs::write(dir.join("faq.md"), "Shipping takes 3 days.\n").unwrap();
    provider(&dir);
    dir
}

/// The stand-in provider. `ask` logs the call to `bin/calls` and answers
/// `"ok"`, unless `bin/fail-on-ask` exists: then it logs the call and
/// fails. `prices` gives a price table, and logs nothing.
fn provider(dir: &Path) {
    let bin = dir.join("bin");
    let script = format!(
        r#"#!/bin/sh
case "$1" in
  ready) exit 0;;
  prices) echo '{{"currency":"USD","per_tokens":1000000,"as_of":"2026-01-01","max_output_tokens":1000,"models":{{"m1":{{"input":2.0,"output":10.0}}}}}}'; exit 0;;
esac
cat > /dev/null
echo x >> '{calls}'
[ -e '{fail}' ] && exit 1
echo '{{"answer":"ok","usage":{{"input_tokens":100,"output_tokens":7}}}}'
"#,
        calls = bin.join("calls").display(),
        fail = bin.join("fail-on-ask").display(),
    );
    let exe = bin.join("prom-provider-fake");
    std::fs::write(&exe, script).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn calls(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("bin/calls"))
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

fn prom(dir: &Path, args: &[&str]) -> (Output, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_prom"))
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .env("PROM_PROVIDERS", dir.join("bin"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    (out, stdout, stderr)
}

fn run(dir: &Path, message: &str, extra: &[&str]) -> String {
    let mut args = vec!["run", "app.prom", message];
    args.extend_from_slice(extra);
    let (out, stdout, stderr) = prom(dir, &args);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert_eq!(stdout, "ok\n");
    stderr
}

/// The newest trace of the project.
fn last_trace(dir: &Path) -> serde_json::Value {
    let mut all: Vec<PathBuf> = std::fs::read_dir(dir.join(".prom-traces"))
        .unwrap()
        .map(|f| f.unwrap().path())
        .collect();
    all.sort();
    serde_json::from_str(&std::fs::read_to_string(all.last().unwrap()).unwrap()).unwrap()
}

fn answers_dir(dir: &Path) -> PathBuf {
    dir.join(".prom-cache/answers")
}

#[test]
fn off_by_default() {
    let dir = project("off");
    run(&dir, "Hi", &[]);
    run(&dir, "Hi", &[]);
    assert_eq!(calls(&dir), 2);
    assert!(!answers_dir(&dir).exists());
    assert!(last_trace(&dir)["steps"][0].get("from").is_none());
}

#[test]
fn the_same_request_is_answered_again_from_the_cache() {
    let dir = project("hit");
    let first = run(&dir, "Hi", &["--reuse-answers"]);
    assert_eq!(calls(&dir), 1);
    assert!(
        first.contains("0 reused from the answer cache, 1 asked"),
        "{first}"
    );
    assert!(last_trace(&dir)["steps"][0].get("from").is_none());

    let second = run(&dir, "Hi", &["--reuse-answers"]);
    assert_eq!(calls(&dir), 1, "no new call to the provider");
    assert!(
        second.contains("1 reused from the answer cache, 0 asked"),
        "{second}"
    );
    assert!(second.contains("from the answer cache"), "{second}");
    let step = &last_trace(&dir)["steps"][0];
    assert_eq!(step["from"], "cache");
    assert_eq!(step["source"], "ai");
    assert_eq!(
        step["usage"],
        serde_json::Value::Null,
        "a reused answer cost nothing"
    );
    assert_eq!(step["answer"], "ok");

    // `prom trace` says so too.
    let mut all: Vec<PathBuf> = std::fs::read_dir(dir.join(".prom-traces"))
        .unwrap()
        .map(|f| f.unwrap().path())
        .collect();
    all.sort();
    let (_, shown, _) = prom(&dir, &["trace", all.last().unwrap().to_str().unwrap()]);
    assert!(shown.contains("reused from the answer cache"), "{shown}");

    // Without the flag, the AI is asked again.
    run(&dir, "Hi", &[]);
    assert_eq!(calls(&dir), 2);
}

#[test]
fn any_change_to_the_request_is_a_miss() {
    let dir = project("miss");
    let reuse = ["--reuse-answers"];
    run(&dir, "Hi", &reuse);
    assert_eq!(calls(&dir), 1);

    // Another value.
    run(&dir, "Hello", &reuse);
    assert_eq!(calls(&dir), 2);

    // Another prompt.
    std::fs::write(
        dir.join("app.prom"),
        APP.replace("using the FAQ", "from the FAQ"),
    )
    .unwrap();
    run(&dir, "Hi", &reuse);
    assert_eq!(calls(&dir), 3);

    // Another document.
    std::fs::write(dir.join("faq.md"), "Shipping takes 2 days.\n").unwrap();
    run(&dir, "Hi", &reuse);
    assert_eq!(calls(&dir), 4);

    // Another model.
    std::fs::write(
        dir.join("prom.toml"),
        "[models.default]\nprovider = \"fake\"\nmodel = \"m2\"\n",
    )
    .unwrap();
    run(&dir, "Hi", &reuse);
    assert_eq!(calls(&dir), 5);

    // Another shape of answer.
    let app = APP
        .replace(
            "ask answer, answer is text,",
            "ask answer, answer is one of ok, fine,",
        )
        .replace("gives text", "gives text, optional")
        .replace(
            "finish with answer",
            "when answer is ok:\n        finish with \"ok\"\n    otherwise:\n        finish",
        );
    std::fs::write(dir.join("app.prom"), app).unwrap();
    run(&dir, "Hi", &reuse);
    assert_eq!(calls(&dir), 6);

    // And the same again is a hit.
    run(&dir, "Hi", &reuse);
    assert_eq!(calls(&dir), 6);
}

#[test]
fn the_folder_is_private_and_can_be_cleared() {
    let dir = project("clear");
    run(&dir, "Hi", &["--reuse-answers"]);
    let mode = std::fs::metadata(answers_dir(&dir))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);

    let (out, stdout, stderr) = prom(&dir, &["cache", "clear-answers"]);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(stdout.contains("removed 1 saved answer"), "{stdout}");
    assert!(!answers_dir(&dir).exists());
    run(&dir, "Hi", &["--reuse-answers"]);
    assert_eq!(calls(&dir), 2);
}

#[test]
fn older_than_needs_reuse_and_an_age() {
    let dir = project("age");
    let (out, _, stderr) = prom(
        &dir,
        &["run", "app.prom", "Hi", "--answers-older-than", "7d"],
    );
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    let (out, _, stderr) = prom(
        &dir,
        &[
            "run",
            "app.prom",
            "Hi",
            "--reuse-answers",
            "--answers-older-than",
            "soon",
        ],
    );
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    run(
        &dir,
        "Hi",
        &["--reuse-answers", "--answers-older-than", "7d"],
    );
    run(
        &dir,
        "Hi",
        &["--reuse-answers", "--answers-older-than", "7d"],
    );
    assert_eq!(calls(&dir), 1);
}

#[test]
fn concurrent_runs_do_not_corrupt_the_cache() {
    let dir = project("concurrent");
    // 8 runs at the same time, each request asked by two of them.
    let started: Vec<_> = (0..8)
        .map(|i| {
            Command::new(env!("CARGO_BIN_EXE_prom"))
                .args([
                    "run",
                    "app.prom",
                    &format!("other {}", i % 4),
                    "--reuse-answers",
                    "--no-trace",
                ])
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("PROM_PROVIDERS", dir.join("bin"))
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for c in started {
        let out = c.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n");
    }
    // Every entry is whole, and no file was left half written.
    let mut entries = 0;
    for f in std::fs::read_dir(answers_dir(&dir)).unwrap() {
        let path = f.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        assert!(!name.starts_with(".tmp"), "left over: {name}");
        let entry: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(entry["response"]["answer"], "ok");
        entries += 1;
    }
    assert_eq!(entries, 4, "one entry per request");
    // Every request is now answered from the cache.
    let before = calls(&dir);
    for i in 0..4 {
        run(
            &dir,
            &format!("other {i}"),
            &["--reuse-answers", "--no-trace"],
        );
    }
    assert_eq!(calls(&dir), before);
}

#[test]
fn estimate_never_asks_the_provider() {
    let dir = project("estimate");
    std::fs::write(dir.join("bin/fail-on-ask"), "").unwrap();
    let (out, stdout, stderr) = prom(&dir, &["run", "app.prom", "Hi", "--estimate"]);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert_eq!(calls(&dir), 0, "the provider was asked: {stdout}{stderr}");
    assert!(stdout.starts_with("ESTIMATE"), "{stdout}");
    assert!(stdout.contains("characters / 4"), "{stdout}");
    assert!(stdout.contains("ask answer"), "{stdout}");
    assert!(stdout.contains("m1 via fake: 1 question"), "{stdout}");
    assert!(stdout.contains("to 1000 out"), "{stdout}");
    assert!(
        stdout.contains("prices from `fake` as of 2026-01-01"),
        "{stdout}"
    );
    assert!(stdout.contains("estimated total:"), "{stdout}");
    assert!(!dir.join(".prom-traces").exists(), "nothing was run");

    // A model the table does not know has no price.
    std::fs::write(
        dir.join("prom.toml"),
        "[models.default]\nprovider = \"fake\"\nmodel = \"m9\"\n",
    )
    .unwrap();
    let (_, stdout, _) = prom(&dir, &["run", "app.prom", "Hi", "--estimate"]);
    assert!(stdout.contains("no price known"), "{stdout}");
    assert_eq!(calls(&dir), 0);
}

#[test]
fn test_estimate_counts_only_questions_without_pretend() {
    let dir = project("test-estimate");
    std::fs::write(dir.join("bin/fail-on-ask"), "").unwrap();
    let tests = "\n\ntest \"pretended\":\n    message: \"Hi\"\n    pretend answer is \"ok\"\n    expect result: \"ok\"\n\ntest \"live\":\n    message: \"Hi\"\n    expect result: \"ok\"\n";
    std::fs::write(dir.join("app.prom"), format!("{APP}{tests}")).unwrap();
    let (out, stdout, stderr) = prom(&dir, &["test", "--estimate"]);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert_eq!(calls(&dir), 0, "the provider was asked: {stdout}{stderr}");
    assert!(stdout.contains("test \"live\""), "{stdout}");
    assert!(!stdout.contains("test \"pretended\""), "{stdout}");
    assert!(stdout.contains("1 other test pretend"), "{stdout}");
}
