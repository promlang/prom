//! `prom check <file>` and `prom test <file>` with no `prom.toml` report on
//! that file and the modules it uses, not on every file in the folder
//! (spec §2.1).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod common;
use common::TempDir;

fn folder() -> TempDir {
    folder_named("prom-cli")
}

/// The files of [`folder`] in a folder of their own, so tests running at
/// the same time do not share one.
fn folder_named(name: &str) -> TempDir {
    let dir = TempDir::new(name);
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

/// [`prom`], with these variables (texts) in its environment.
fn prom_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (Output, String, String) {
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

/// `prom check` (the checker written in prom, the default) prints exactly
/// what `prom check --rust-frontend` and `PROM_FRONTEND=rust prom check`
/// print, and exits the same way, with `--json` too; `--selfhost`, still
/// taken, changes nothing; `--selfhost=compare` finds that the two
/// checkers agree.
#[test]
fn the_checker_written_in_prom_prints_the_same() {
    let dir = TempDir::new("prom-cli-selfhost");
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
            let mut default = vec!["check", target];
            if json {
                default.push("--json");
            }
            same_with_each_front_end_but_compare(&dir, &default);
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

/// The kinds of entries of a front end in the cache of the project in
/// `dir` (`.prom-cache/<build>/<kind>/`), sorted: not the typed program
/// and machine code of the project, which depend on the engine.
fn cache_kinds(dir: &Path) -> Vec<String> {
    let mut kinds = vec![];
    for build in std::fs::read_dir(dir.join(".prom-cache"))
        .into_iter()
        .flatten()
        .flatten()
    {
        for kind in std::fs::read_dir(build.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let front = ["ast", "asts", "selfhost", "selfhost-typed", "prom-asts"];
            if kind.path().is_dir() && front.contains(&&*kind.file_name().to_string_lossy()) {
                kinds.push(kind.file_name().to_string_lossy().into_owned());
            }
        }
    }
    kinds.sort();
    kinds.dedup();
    kinds
}

/// Which front end a command uses (spec/typed.md §6.55), seen in what it
/// keeps in the project's cache: the one written in prom by default
/// (what its parser read, `selfhost-typed`; for a run, its trees too,
/// `prom-asts`), the Rust one (`ast`) with `--rust-frontend` or
/// `PROM_FRONTEND=rust`, whatever the engine; a flag wins over the
/// variable. In a binary without the selfhost programs' machine code
/// linked into it, the one written in prom is the default too, on the
/// typed virtual machine (spec/typed.md §6.60).
#[test]
fn the_front_end_written_in_prom_is_the_default() {
    if !prom::selfhost::has_linked_code() {
        let dir = folder_named("prom-cli-default-unlinked");
        let (out, _, stderr) = prom(&dir, &["check", "main.prom"]);
        assert!(out.status.success(), "{stderr}");
        assert!(cache_kinds(&dir).iter().any(|k| k.starts_with("selfhost")));
        let _ = std::fs::remove_dir_all(dir.join(".prom-cache"));
        let (out, _, stderr) =
            prom_env(&dir, &["check", "main.prom"], &[("PROM_FRONTEND", "rust")]);
        assert!(out.status.success(), "{stderr}");
        assert_eq!(cache_kinds(&dir), ["ast", "asts"]);
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    // The arguments, the environment, and the kinds of entries kept.
    type Case<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)], &'a [&'a str]);
    let cases: &[Case] = &[
        (&["check", "main.prom"], &[], &["selfhost-typed"]),
        (
            &["check", "main.prom", "--selfhost"],
            &[],
            &["selfhost-typed"],
        ),
        (
            &["run", "helper.prom", "hi", "--no-trace"],
            &[],
            &["prom-asts", "selfhost"],
        ),
        (
            &["test", "main.prom", "--offline"],
            &[],
            &["prom-asts", "selfhost"],
        ),
        (
            &["check", "main.prom", "--rust-frontend"],
            &[],
            &["ast", "asts"],
        ),
        (
            &["check", "main.prom"],
            &[("PROM_FRONTEND", "rust")],
            &["ast", "asts"],
        ),
        (
            &["check", "main.prom", "--selfhost"],
            &[("PROM_FRONTEND", "rust")],
            &["selfhost-typed"],
        ),
        (
            &["check", "main.prom", "--rust-frontend"],
            &[("PROM_FRONTEND", "prom")],
            &["ast", "asts"],
        ),
        // Whatever engine runs the program, the prom front end runs on its
        // machine code linked into prom.
        (
            &["check", "main.prom"],
            &[("PROM_ENGINE", "vm")],
            &["selfhost-typed"],
        ),
        (
            &["check", "main.prom"],
            &[("PROM_ENGINE", "tree")],
            &["selfhost-typed"],
        ),
        (
            &["run", "helper.prom", "hi", "--no-trace"],
            &[("PROM_ENGINE", "vm-dyn")],
            &["prom-asts", "selfhost"],
        ),
        (
            &["check", "main.prom"],
            &[("PROM_ENGINE", "tree"), ("PROM_FRONTEND", "rust")],
            &["ast", "asts"],
        ),
    ];
    for (i, (args, env, want)) in cases.iter().enumerate() {
        let dir = folder_named(&format!("prom-cli-default-{i}"));
        let (out, stdout, stderr) = prom_env(&dir, args, env);
        assert!(out.status.success(), "{args:?} {env:?}: {stdout}{stderr}");
        assert!(stderr.is_empty(), "{args:?} {env:?}: {stderr}");
        assert_eq!(cache_kinds(&dir), *want, "{args:?} {env:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
    // A value of `PROM_FRONTEND` that names no front end is said once, and
    // the default used.
    let dir = folder_named("prom-cli-default-bad");
    let (out, _, stderr) = prom_env(&dir, &["check", "main.prom"], &[("PROM_FRONTEND", "go")]);
    assert!(out.status.success(), "{stderr}");
    assert_eq!(
        stderr,
        "prom: PROM_FRONTEND=go is not a front end (`prom` or `rust`); the default is used\n"
    );
    assert_eq!(cache_kinds(&dir), ["selfhost-typed"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `prom run` and `prom test` read and check the program with the front
/// end written in prom and run the trees of its parser: they print exactly
/// what they print with `--rust-frontend`, and exit the same way, problems
/// included. `--selfhost=compare` prints the
/// same too, after a line on stderr saying that both front ends agree.
#[test]
fn run_and_test_with_the_front_end_written_in_prom() {
    let dir = folder_named("prom-cli-front");
    std::fs::write(
        dir.join("counts.prom"),
        "item has:\n    name: text\n    count: integer\n\nflow total items as list of item, gives integer:\n    set sum to 0\n    for each i in items:\n        set sum to sum + i.count\n    finish with sum\n\nflow report items as list of item, gives text:\n    set lines to []\n    for each i in items:\n        add i.name + \": \" + i.count as text to lines\n    set s to run total with items: items\n    finish with lines joined with \", \" + \" (\" + s as text + \")\"\n\ntest \"total\" for total:\n    items: [item { name: \"a\", count: 2 }, item { name: \"b\", count: 3 }]\n    expect result: 5\n",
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

/// `default` (a command of `prom`, run in `dir`, with the front end written
/// in prom) prints exactly what it prints with the Rust front end
/// (`--rust-frontend`, or `PROM_FRONTEND=rust`), and exits the same way;
/// and the same with `--selfhost`, the default named. Gives what the
/// Rust front end printed on stdout and stderr, and its exit code.
fn same_with_each_front_end_but_compare(
    dir: &Path,
    default: &[&str],
) -> (Option<i32>, String, String) {
    let mut rust = default.to_vec();
    rust.push("--rust-frontend");
    let (want, want_out, want_err) = prom(dir, &rust);
    let (by_env, env_out, env_err) = prom_env(dir, default, &[("PROM_FRONTEND", "rust")]);
    assert_eq!(
        want_out, env_out,
        "stdout of PROM_FRONTEND=rust {default:?}"
    );
    assert_eq!(
        want_err, env_err,
        "stderr of PROM_FRONTEND=rust {default:?}"
    );
    assert_eq!(want.status.code(), by_env.status.code(), "{default:?}");
    let mut selfhost = default.to_vec();
    selfhost.push("--selfhost");
    for args in [default.to_vec(), selfhost] {
        let (got, got_out, got_err) = prom(dir, &args);
        assert_eq!(want_out, got_out, "stdout of {args:?}");
        assert_eq!(want_err, got_err, "stderr of {args:?}");
        assert_eq!(want.status.code(), got.status.code(), "{args:?}");
    }
    (want.status.code(), want_out, want_err)
}

/// [`same_with_each_front_end_but_compare`]; with `--selfhost=compare` too,
/// after a line on stderr saying that both front ends agree. Gives what
/// it printed on stdout.
fn same_with_each_front_end(dir: &Path, rust: &[&str]) -> String {
    let (code, want_out, want_err) = same_with_each_front_end_but_compare(dir, rust);
    let mut compare = rust.to_vec();
    compare.push("--selfhost=compare");
    let (got, got_out, got_err) = prom(dir, &compare);
    assert_eq!(want_out, got_out, "stdout of {compare:?}: {got_err}");
    let (first, rest) = got_err.split_once('\n').unwrap_or_default();
    assert!(first.starts_with("same: "), "{got_err}");
    assert_eq!(want_err, rest, "stderr of {compare:?}");
    assert_eq!(code, got.status.code(), "{compare:?}");
    want_out
}

/// A copy of the example `name`, in a folder of its own.
fn example(name: &str) -> TempDir {
    let from = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join(name);
    let dir = TempDir::new(&format!("prom-cli-{name}"));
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

/// The front end written in prom gives lowering the types of the checker
/// written in prom, and the Rust checker is never run (spec/typed.md
/// §6.56). `PROM_NO_RUST_CHECKER` makes the Rust checker stop the process
/// when it is asked for the types of a project: with it, on every engine,
/// with an empty project cache, a filled one, a damaged typed program and
/// no cache, `run` and `test` print what they print with `--rust-frontend`
/// without it; `--rust-frontend` itself stops; and `--selfhost=compare`
/// finds the same types and the same code made with them.
#[test]
fn lowering_takes_the_prom_checkers_types() {
    let dir = example("shop");
    std::fs::write(
        dir.join("counts.prom"),
        "item has:\n    name: text\n    count: integer\n\nflow total items as list of item, gives integer:\n    set sum to 0\n    for each i in items:\n        set sum to sum + i.count\n    finish with sum\n\nflow report items as list of item, gives text:\n    set lines to []\n    for each i in items:\n        add i.name + \": \" + i.count as text to lines\n    set s to run total with items: items\n    set n to { first: first of items, total: s }\n    finish with lines joined with \", \" + \" (\" + n.total as text + \")\"\n",
    )
    .unwrap();
    let input = r#"{"items": [{"name": "pens", "count": 3}, {"name": "ink", "count": 4}]}"#;
    let cases: Vec<Vec<&str>> = vec![
        vec!["test", "--offline"],
        vec![
            "run",
            "counts.prom",
            "--flow",
            "report",
            "--input",
            input,
            "--no-trace",
        ],
    ];
    let strict = [("PROM_NO_RUST_CHECKER", "1"), ("PROM_TYPES_STRICT", "1")];
    for engine in ["native", "vm", "vm-dyn", "native-dyn", "tree"] {
        for case in &cases {
            let mut rust = case.clone();
            rust.push("--rust-frontend");
            let (want, want_out, want_err) = prom_env(&dir, &rust, &[("PROM_ENGINE", engine)]);
            assert!(want.status.success(), "{rust:?} on {engine}: {want_err}");
            let mut no_cache = case.clone();
            no_cache.push("--no-cache");
            let _ = std::fs::remove_dir_all(dir.join(".prom-cache"));
            for (what, args) in [
                ("empty cache", case.clone()),
                ("filled cache", case.clone()),
                ("no cache", no_cache),
            ] {
                let env = [strict[0], strict[1], ("PROM_ENGINE", engine)];
                let (got, got_out, got_err) = prom_env(&dir, &args, &env);
                assert_eq!(want_out, got_out, "stdout of {args:?} on {engine}, {what}");
                assert_eq!(want_err, got_err, "stderr of {args:?} on {engine}, {what}");
                assert_eq!(
                    want.status.code(),
                    got.status.code(),
                    "{args:?} on {engine}"
                );
            }
            // The typed program kept damaged: read, found wanting, and made
            // again, with types the prom checker then works out.
            let mut damaged = 0;
            for e in walk(&dir.join(".prom-cache")) {
                if e.to_string_lossy().contains("typed")
                    && !e.to_string_lossy().contains("selfhost")
                {
                    std::fs::write(&e, "damaged").unwrap();
                    damaged += 1;
                }
            }
            let env = [strict[0], strict[1], ("PROM_ENGINE", engine)];
            let (got, got_out, got_err) = prom_env(&dir, case, &env);
            assert_eq!(
                want_out, got_out,
                "stdout of {case:?} on {engine}, {damaged} damaged"
            );
            assert_eq!(
                want_err, got_err,
                "stderr of {case:?} on {engine}, {damaged} damaged"
            );
            assert_eq!(
                want.status.code(),
                got.status.code(),
                "{case:?} on {engine}"
            );
            let mut compare = case.clone();
            compare.push("--selfhost=compare");
            let (_, _, got_err) = prom_env(&dir, &compare, &[("PROM_ENGINE", engine)]);
            assert!(
                got_err.contains("and lowering the same types and code"),
                "{compare:?} on {engine}: {got_err}"
            );
        }
    }
    // The Rust front end runs the Rust checker, which stops.
    let (out, _, stderr) = prom_env(
        &dir,
        &["test", "--offline", "--rust-frontend", "--no-cache"],
        &[strict[0]],
    );
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("PROM_NO_RUST_CHECKER"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every file under `dir`, at any depth.
fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// [`folder_named`], with `shout.prom`: a flow that runs another one and
/// finishes with what it gives.
fn shouting(name: &str) -> TempDir {
    let dir = folder_named(name);
    std::fs::write(
        dir.join("shout.prom"),
        "flow main message as text, gives text:\n    set r to run helper.shout\n    finish with r\n",
    )
    .unwrap();
    dir
}

/// `prom replay` replays a trace on the program as the front end written in
/// prom reads it, with the same output as `prom replay --rust-frontend`.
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

/// `prom build` compiles the flows of the trees of the parser written in
/// prom: it says the same as `prom build --rust-frontend` (which reads the
/// project with the front end written in prom all the same, spec/typed.md
/// §6.60), and the executable does what the one that makes does.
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
        // An executable carries its trees, calls and types, whatever front
        // end it was built with, and runs no checker at start
        // (spec/typed.md §6.58, §6.60): the Rust one stops the process if
        // asked.
        let strict: &[(&str, &str)] = &[("PROM_NO_RUST_CHECKER", "1"), ("PROM_TYPES_STRICT", "1")];
        let run = |more: &[&str]| {
            Command::new(dir.join("program"))
                .args(more)
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .envs(strict.iter().copied())
                .output()
                .unwrap_or_else(|e| panic!("cannot run the program built ({e}): {stderr}"))
        };
        let ran = run(&["hi", "--no-trace"]);
        let estimate = run(&["hi", "--estimate"]);
        let _ = std::fs::remove_file(dir.join("program"));
        (out.status.code(), stdout, stderr, (ran, estimate))
    };
    let (code, stdout, stderr, ran) = built(&[]);
    if stderr.contains("no native engine") {
        eprintln!("skipped: {stderr}");
        return;
    }
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stderr.starts_with("built program"), "{stderr}");
    let (ran, estimate) = ran;
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "hi!\n");
    // `--estimate` in the executable says what `prom run --estimate` says.
    let (_, want_estimate, _) = prom(&dir, &["run", "shout.prom", "hi", "--estimate"]);
    assert_eq!(String::from_utf8_lossy(&estimate.stdout), want_estimate);
    assert!(estimate.status.success(), "{estimate:?}");
    for front in ["--rust-frontend", "--selfhost", "--selfhost=compare"] {
        let (got_code, got_out, got_err, got_ran) = built(&[front]);
        assert_eq!(code, got_code, "{front}: {got_err}");
        assert_eq!(stdout, got_out, "{front}");
        let got_err = match front {
            "--rust-frontend" | "--selfhost" => got_err.as_str(),
            _ => {
                let (first, rest) = got_err.split_once('\n').unwrap_or_default();
                assert!(first.starts_with("same: "), "{got_err}");
                rest
            }
        };
        assert_eq!(stderr, got_err, "{front}");
        let (got_ran, got_estimate) = got_ran;
        assert_eq!(ran.stdout, got_ran.stdout, "{front}");
        assert_eq!(ran.stderr, got_ran.stderr, "{front}");
        assert_eq!(ran.status.code(), got_ran.status.code(), "{front}");
        assert_eq!(estimate.stdout, got_estimate.stdout, "{front}");
        assert_eq!(estimate.stderr, got_estimate.stderr, "{front}");
        assert_eq!(
            estimate.status.code(),
            got_estimate.status.code(),
            "{front}"
        );
    }
    // A program with errors is not built, with the same messages.
    same_with_each_front_end(&dir, &["build", "broken.prom", "-o", "program"]);
    assert!(!dir.join("program").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `prom fmt` rewrites old calls of built-ins as phrases, moves a `run`
/// inside a value to a line of its own and writes symbols in words;
/// `--check` only says what it would
/// rewrite (core.md §10).
#[test]
fn fmt_rewrites_old_forms() {
    let dir = TempDir::new("prom-cli-fmt");
    let old = "flow main words as list of text, gives text:\n    # the first word, or nothing\n    if count(words) > 0 and (run size with w: first(words)) > 2:\n        finish with text_of(count(words))\n    finish with value_or(\"\", \"x\")\n\nflow size w as text, gives integer:\n    finish with length(w)\n";
    std::fs::write(dir.join("main.prom"), old).unwrap();

    let (out, stdout, _) = prom(&dir, &["fmt", "--check", "main.prom"]);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("would rewrite"), "{stdout}");
    assert_eq!(std::fs::read_to_string(dir.join("main.prom")).unwrap(), old);

    let (out, stdout, stderr) = prom(&dir, &["fmt", "main.prom"]);
    assert!(out.status.success(), "{stdout}{stderr}");
    let new = std::fs::read_to_string(dir.join("main.prom")).unwrap();
    assert_eq!(
        new,
        "flow main words as list of text, gives text:\n    # the first word, or nothing\n    if count of words is more than 0:\n        set size to run size with w: first of words\n        if size is more than 2:\n            finish with count of words as text\n    finish with \"\" otherwise \"x\"\n\nflow size w as text, gives integer:\n    finish with length of w\n"
    );
    let (out, stdout, stderr) = prom(&dir, &["check", "main.prom"]);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(stdout.contains("0 errors, 0 warnings"), "{stdout}");

    // Nothing left to do.
    let (out, stdout, _) = prom(&dir, &["fmt", "--check", "main.prom"]);
    assert!(out.status.success(), "{stdout}");
}

/// `prom fmt` never reaches the Rust lexer, parser or checker (spec/typed.md
/// §6.61): with `PROM_NO_RUST_FRONTEND`, which stops the process if one of
/// them runs, it rewrites a file, a folder and stdin, and checks them, as
/// `--rust-frontend` does without it; `--rust-frontend` with it stops.
#[test]
fn fmt_never_reaches_the_rust_front_end() {
    let dir = TempDir::new("prom-cli-fmt-guard");
    let old = "flow main words as list of text, gives text:\n    if count(words) > 0 and (run size with w: words[1]) > 2:\n        finish with part(words[1], 1, 2)\n    finish with value_or(\"\", \"x\")\n\nflow size w as text, gives integer:\n    finish with length(w)\n";
    let guard = [("PROM_NO_RUST_FRONTEND", "1")];
    let stdin = |args: &[&str], env: &[(&str, &str)]| {
        use std::io::Write as _;
        let mut child = Command::new(env!("CARGO_BIN_EXE_prom"))
            .args(args)
            .current_dir(&dir)
            .envs(env.iter().copied())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(old.as_bytes()).unwrap();
        drop(input);
        child.wait_with_output().unwrap()
    };
    let prom_out = stdin(&["fmt", "-"], &guard);
    let rust_out = stdin(&["fmt", "-", "--rust-frontend"], &[]);
    assert!(prom_out.status.success(), "{prom_out:?}");
    assert_eq!(prom_out.stdout, rust_out.stdout);
    assert_eq!(prom_out.stderr, rust_out.stderr);
    assert_ne!(prom_out.stdout, old.as_bytes());
    for args in [
        &["fmt", "--check", "main.prom"][..],
        &["fmt", "--check", "."],
        &["fmt", "main.prom"],
        &["fmt", "."],
    ] {
        let mut outs = vec![];
        for (front, env) in [(None, &guard[..]), (Some("--rust-frontend"), &[][..])] {
            std::fs::write(dir.join("main.prom"), old).unwrap();
            let mut args = args.to_vec();
            args.extend(front);
            let (out, stdout, stderr) = prom_env(&dir, &args, env);
            assert!(!stderr.contains("panicked"), "{args:?}: {stderr}");
            let text = std::fs::read_to_string(dir.join("main.prom")).unwrap();
            outs.push((out.status.code(), stdout, stderr, text));
        }
        assert_eq!(outs[0], outs[1], "{args:?}");
    }
    // The guard stops the Rust front end when it is asked for.
    std::fs::write(dir.join("main.prom"), old).unwrap();
    let (out, _, stderr) = prom_env(&dir, &["fmt", "main.prom", "--rust-frontend"], &guard);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("PROM_NO_RUST_FRONTEND"), "{stderr}");
    assert_eq!(std::fs::read_to_string(dir.join("main.prom")).unwrap(), old);
}

/// `prom fmt` tells a list from text (`part`, `l[i]`) with the types of the
/// checker written in prom, and never runs the Rust one (spec/typed.md
/// §6.58): on a project and on stdin, the same text as `--rust-frontend`.
/// Before, `prom fmt -` had no types and wrote `characters` for a list.
#[test]
fn fmt_takes_the_prom_checkers_types() {
    let dir = TempDir::new("prom-cli-fmt-types");
    let old = "flow main words as list of text, gives text:\n    set some to part(words, 1, 2)\n    set w to words[1]\n    set t to part(w, 1, 2)\n    finish with t + some[2]\n";
    let new = "flow main words as list of text, gives text:\n    set some to items 1 to 2 of words\n    set w to item 1 of words\n    set t to characters 1 to 2 of w\n    finish with t + item 2 of some\n";
    let strict = [("PROM_NO_RUST_CHECKER", "1"), ("PROM_TYPES_STRICT", "1")];
    let stdin = |args: &[&str], env: &[(&str, &str)]| {
        use std::io::Write as _;
        let mut child = Command::new(env!("CARGO_BIN_EXE_prom"))
            .args(args)
            .current_dir(&dir)
            .envs(env.iter().copied())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(old.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    assert_eq!(stdin(&["fmt", "-"], &strict), new);
    assert_eq!(stdin(&["fmt", "-", "--rust-frontend"], &[]), new);
    for (args, env) in [
        (vec!["fmt", "main.prom"], &strict[..]),
        (vec!["fmt", "main.prom", "--rust-frontend"], &[][..]),
        (vec!["fmt", "."], &strict[..]),
    ] {
        std::fs::write(dir.join("main.prom"), old).unwrap();
        let (out, stdout, stderr) = prom_env(&dir, &args, env);
        assert!(out.status.success(), "{args:?}: {stdout}{stderr}");
        assert_eq!(
            std::fs::read_to_string(dir.join("main.prom")).unwrap(),
            new,
            "{args:?}"
        );
    }
    // The Rust checker stops the process when `--rust-frontend` asks for it.
    std::fs::write(dir.join("main.prom"), old).unwrap();
    let (out, _, stderr) = prom_env(&dir, &["fmt", "main.prom", "--rust-frontend"], &strict);
    assert!(!out.status.success(), "{stderr}");
}
