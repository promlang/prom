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
        .env("PROM_CACHE_DIR", store_of(dir).parent().unwrap())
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
        .env("PROM_CACHE_DIR", store_of(dir).parent().unwrap())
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

/// `prom check` (the checker written in prom) prints exactly what the Rust
/// checker printed (kept in `tests/fixtures/golden/cli/`), and exits the
/// same way, with `--json` too; `--selfhost`, still taken, changes nothing.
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
    for (name, target) in [
        ("all", "."),
        ("main", "main.prom"),
        ("broken", "broken.prom"),
    ] {
        kept(&dir, &format!("check-{name}"), &["check", target]);
        kept(
            &dir,
            &format!("check-{name}-json"),
            &["check", target, "--json"],
        );
    }
    let (_, _, stderr) = prom(&dir, &["check", "."]);
    for code in ["E0001", "E0004", "E0006", "E0116", "E0240"] {
        assert!(stderr.contains(code), "no {code} in:\n{stderr}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The store of the commands run in `dir` (spec/system.md §15): a user's
/// cache of their own, `.user/` in it.
fn store_of(dir: &Path) -> std::path::PathBuf {
    dir.join(".user").join("store")
}

/// The kinds of entries of a front end in the store of the project in
/// `dir` (`<build>/<kind>/`), sorted: not the typed program and machine
/// code of the project, which depend on the engine.
fn cache_kinds(dir: &Path) -> Vec<String> {
    let mut kinds = vec![];
    for build in std::fs::read_dir(store_of(dir))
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

/// What the front end written in prom keeps in the store
/// (spec/typed.md §6.55): what its parser read (`selfhost-typed`; for a
/// run, its trees too, `prom-asts`), whatever the engine, and in a binary
/// without the selfhost programs' machine code linked into it too, on the
/// typed virtual machine (spec/typed.md §6.60). `PROM_FRONTEND`, which
/// once chose the Rust front end, changes nothing.
#[test]
fn the_front_end_written_in_prom_is_the_only_one() {
    if !prom::selfhost::has_linked_code() {
        let dir = folder_named("prom-cli-default-unlinked");
        let (out, _, stderr) = prom(&dir, &["check", "main.prom"]);
        assert!(out.status.success(), "{stderr}");
        assert!(cache_kinds(&dir).iter().any(|k| k.starts_with("selfhost")));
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
            &["check", "main.prom"],
            &[("PROM_FRONTEND", "rust")],
            &["selfhost-typed"],
        ),
        // Whatever engine runs the program, the prom front end runs on its
        // machine code linked into prom.
        (
            &["check", "main.prom"],
            &[("PROM_ENGINE", "vm")],
            &["selfhost-typed"],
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
}

/// `--rust-frontend` and `--selfhost=compare` went with the Rust front end
/// (spec/typed.md §6.62): every command that took them refuses them, with
/// exit code 2, saying why, and does nothing else.
#[test]
fn the_flags_of_the_rust_front_end_are_refused() {
    let dir = folder_named("prom-cli-refused");
    for flag in ["--rust-frontend", "--selfhost=compare"] {
        for args in [
            &["check", "main.prom"][..],
            &["run", "helper.prom", "hi", "--no-trace"],
            &["test", "main.prom", "--offline"],
            &["tokens", "main.prom"],
            &["ast", "main.prom"],
            &["fmt", "--check", "main.prom"],
            &["build", "main.prom", "-o", "program"],
            &["serve", "main.prom"],
            &["replay", "trace.json"],
            &["lsp"],
        ] {
            let mut args = args.to_vec();
            args.push(flag);
            let (out, stdout, stderr) = prom(&dir, &args);
            assert_eq!(out.status.code(), Some(2), "{args:?}: {stdout}{stderr}");
            assert!(stdout.is_empty(), "{args:?}: {stdout}");
            assert_eq!(
                stderr,
                format!(
                    "prom {}: {flag} is no longer taken: the Rust lexer, parser and checker were removed after prom 0.16, and the front end written in prom reads every program\n",
                    args[0]
                ),
                "{args:?}"
            );
        }
    }
    assert!(!dir.join(".prom-cache").exists());
    assert!(!dir.join(".user").exists());
    assert!(!dir.join("program").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The tree interpreter (PROM-154) and the dynamic engines (PROM-157) were
/// removed after prom 0.17: `PROM_ENGINE=tree`, `PROM_INTERP=tree` that
/// also named it, `PROM_ENGINE=vm-dyn` and `PROM_ENGINE=native-dyn` are
/// refused by every command, with exit code 2 and a line naming the
/// engines there are, and nothing else is done.
#[test]
fn the_removed_engines_are_refused() {
    let dir = folder_named("prom-cli-no-tree");
    let tree = "the tree interpreter was removed after prom 0.17";
    let dynamic = "the dynamic engines were removed after prom 0.17";
    for (var, value, what) in [
        ("PROM_ENGINE", "tree", tree),
        ("PROM_INTERP", "tree", tree),
        ("PROM_ENGINE", "vm-dyn", dynamic),
        ("PROM_ENGINE", "native-dyn", dynamic),
    ] {
        for args in [
            &["check", "main.prom"][..],
            &["run", "helper.prom", "hi", "--no-trace"],
            &["test", "main.prom", "--offline"],
            &["build", "main.prom", "-o", "program"],
            &["serve", "main.prom"],
            &["replay", "trace.json"],
            &["lsp"],
            &["--version"],
        ] {
            let (out, stdout, stderr) = prom_env(&dir, args, &[(var, value)]);
            assert_eq!(
                out.status.code(),
                Some(2),
                "{var}={value} {args:?}: {stdout}{stderr}"
            );
            assert!(stdout.is_empty(), "{var}={value} {args:?}: {stdout}");
            assert_eq!(
                stderr,
                format!(
                    "prom: {var}={value} is no longer taken: {what}; PROM_ENGINE names native or vm\n"
                ),
                "{var}={value} {args:?}"
            );
        }
    }
    assert!(!dir.join(".prom-cache").exists());
    assert!(!dir.join(".user").exists());
    assert!(!dir.join(".prom-traces").exists());
    assert!(!dir.join("program").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `prom run` and `prom test` read and check the program with the front
/// end written in prom and run the trees of its parser: they print exactly
/// what they printed with the Rust front end, and exit the same way,
/// problems included.
#[test]
fn run_and_test_with_the_front_end_written_in_prom() {
    let dir = folder_named("prom-cli-front");
    std::fs::write(
        dir.join("counts.prom"),
        "item has:\n    name: text\n    count: integer\n\nflow total items as list of item, gives integer:\n    set sum to 0\n    for each i in items:\n        set sum to sum + i.count\n    finish with sum\n\nflow report items as list of item, gives text:\n    set lines to []\n    for each i in items:\n        add i.name + \": \" + i.count as text to lines\n    set s to run total with items: items\n    finish with lines joined with \", \" + \" (\" + s as text + \")\"\n\ntest \"total\" for total:\n    items: [item { name: \"a\", count: 2 }, item { name: \"b\", count: 3 }]\n    expect result: 5\n",
    )
    .unwrap();
    let input = r#"{"items": [{"name": "pens", "count": 3}, {"name": "ink", "count": 4}]}"#;
    let cases: Vec<(&str, Vec<&str>)> = vec![
        (
            "run-report",
            vec![
                "run",
                "counts.prom",
                "--flow",
                "report",
                "--input",
                input,
                "--no-trace",
            ],
        ),
        (
            "run-total",
            vec![
                "run",
                "counts.prom",
                "--flow",
                "total",
                "--input",
                "{}",
                "--no-trace",
            ],
        ),
        ("run-main", vec!["run", "main.prom", "hi", "--no-trace"]),
        ("run-broken", vec!["run", "broken.prom", "hi", "--no-trace"]),
        ("test-main", vec!["test", "main.prom"]),
        ("test-counts", vec!["test", "counts.prom", "--offline"]),
        ("test-all", vec!["test", "."]),
    ];
    for (name, args) in cases {
        kept(&dir, name, &args);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What `args` (a command of `prom`, run in `dir`) prints: exactly what
/// the Rust front end printed, kept in `tests/fixtures/golden/cli/<name>.txt`
/// (its exit code, stdout and stderr, with `dir` written `<dir>`), and the
/// same with `--selfhost` (the old name of the front end written in prom,
/// still taken). With no AI provider ([`bare`]), as the outputs were kept
/// (`prom test` says whether one can be called, `--estimate` gives prices
/// from one). Gives what it printed on stdout. With `PROM_BLESS=1`,
/// writes the file from what it prints now instead (read the difference
/// before committing it).
fn kept(dir: &Path, name: &str, args: &[&str]) -> String {
    kept_env(dir, name, args, &[])
}

/// [`kept`], with these variables in the environment.
fn kept_env(dir: &Path, name: &str, args: &[&str], env: &[(&str, &str)]) -> String {
    let shown = |out: &Output| {
        let text = format!(
            "exit {:?}\n--- stdout\n{}--- stderr\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        // The folder as made, canonical (with the `\\?\` prefix on
        // Windows) and as a project writes it; the longest first.
        let mut forms = vec![dir.display().to_string()];
        for c in [std::fs::canonicalize(dir), prom::project::canonicalize(dir)] {
            forms.extend(c.ok().map(|c| c.display().to_string()));
        }
        forms.sort_by_key(|f| std::cmp::Reverse(f.len()));
        forms
            .iter()
            .fold(text, |text, f| text.replace(f.as_str(), "<dir>"))
    };
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/golden/cli")
        .join(format!("{name}.txt"));
    let out = bare(dir, args, env);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if std::env::var_os("PROM_BLESS").is_some_and(|v| v == "1") {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, shown(&out)).unwrap();
        return stdout;
    }
    let want = std::fs::read_to_string(&file)
        .unwrap_or_else(|e| panic!("{}: {e} (PROM_BLESS=1 writes it)", file.display()));
    assert_eq!(
        shown(&out),
        want,
        "prom {args:?}, against {}",
        file.display()
    );
    let mut selfhost = args.to_vec();
    selfhost.push("--selfhost");
    let again = bare(dir, &selfhost, env);
    assert_eq!(shown(&again), want, "prom {selfhost:?}");
    stdout
}

/// `prom args` run in `dir` with no AI provider to find: a link to `prom`
/// in a folder of its own (`dir/.prom-bin/`, as providers are looked for
/// next to it), with no `PROM_PROVIDERS` and an empty `PATH`.
fn bare(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let bin = dir.join(".prom-bin");
    let exe = bin.join(Path::new(env!("CARGO_BIN_EXE_prom")).file_name().unwrap());
    if !exe.exists() {
        std::fs::create_dir_all(&bin).unwrap();
        if std::fs::hard_link(env!("CARGO_BIN_EXE_prom"), &exe).is_err() {
            std::fs::copy(env!("CARGO_BIN_EXE_prom"), &exe).unwrap();
        }
    }
    // Run in the folder as the project writes its root (canonical, without
    // the `\\?\` prefix on Windows): the one `prom` shows paths relative to.
    // A temporary folder may be named otherwise (`RUNNER~1` on Windows,
    // `/var` for `/private/var` on macOS), and then `prom` shows whole
    // paths, as it would to a person in that folder.
    let cwd = prom::project::canonicalize(dir).unwrap_or(dir.to_path_buf());
    Command::new(&exe)
        .args(args)
        .current_dir(&cwd)
        .env("NO_COLOR", "1")
        .env("PATH", "")
        .env_remove("PROM_PROVIDERS")
        .envs(env.iter().copied())
        .output()
        .unwrap()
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
/// to (found by the checker written in prom), as with the Rust one.
#[test]
fn estimates_with_the_front_end_written_in_prom() {
    let dir = example("support");
    let ticket = r#"{"ticket": {"subject": "Refund", "body": "I was charged twice"}}"#;
    for (name, args) in [
        (
            "estimate-support",
            vec!["run", "support.prom", "--estimate", "--input", ticket],
        ),
        (
            "estimate-billing",
            vec!["run", "billing.prom", "--estimate", "--input", ticket],
        ),
        ("estimate-tests", vec!["test", "--estimate"]),
        (
            "estimate-tests-support",
            vec!["test", "support.prom", "--estimate", "--no-cache"],
        ),
    ] {
        let out = kept(&dir, name, &args);
        assert!(out.contains("ESTIMATE"), "{out}");
    }
    // Through `hand over to`: the questions of billing.prom and bugs.prom.
    let out = kept(
        &dir,
        "estimate-support",
        &["run", "support.prom", "--estimate", "--input", ticket],
    );
    assert!(
        out.contains("ask billing.assess") && out.contains("ask bugs.summary"),
        "{out}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The front end written in prom gives lowering the types of the checker
/// written in prom (spec/typed.md §6.56): on every engine, with an empty
/// project cache, a filled one, a damaged typed program and no cache, `run`
/// and `test` print what they printed with the Rust front end (kept in
/// `tests/fixtures/golden/cli/`), with `PROM_TYPES_STRICT`.
#[test]
fn lowering_takes_the_prom_checkers_types() {
    let dir = example("shop");
    std::fs::write(
        dir.join("counts.prom"),
        "item has:\n    name: text\n    count: integer\n\nflow total items as list of item, gives integer:\n    set sum to 0\n    for each i in items:\n        set sum to sum + i.count\n    finish with sum\n\nflow report items as list of item, gives text:\n    set lines to []\n    for each i in items:\n        add i.name + \": \" + i.count as text to lines\n    set s to run total with items: items\n    set n to { first: first of items, total: s }\n    finish with lines joined with \", \" + \" (\" + n.total as text + \")\"\n",
    )
    .unwrap();
    let input = r#"{"items": [{"name": "pens", "count": 3}, {"name": "ink", "count": 4}]}"#;
    let cases: Vec<(&str, Vec<&str>)> = vec![
        ("lowering-test", vec!["test", "--offline"]),
        (
            "lowering-run",
            vec![
                "run",
                "counts.prom",
                "--flow",
                "report",
                "--input",
                input,
                "--no-trace",
            ],
        ),
    ];
    let strict = [("PROM_TYPES_STRICT", "1")];
    for engine in ["native", "vm"] {
        for (name, case) in &cases {
            let _ = std::fs::remove_dir_all(store_of(&dir));
            kept_env(&dir, name, case, &[("PROM_ENGINE", engine)]);
            let (want, want_out, want_err) = prom_env(&dir, case, &[("PROM_ENGINE", engine)]);
            let mut no_cache = case.clone();
            no_cache.push("--no-cache");
            let _ = std::fs::remove_dir_all(store_of(&dir));
            for (what, args) in [
                ("empty cache", case.clone()),
                ("filled cache", case.clone()),
                ("no cache", no_cache),
            ] {
                let env = [strict[0], ("PROM_ENGINE", engine)];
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
            for e in walk(&store_of(&dir)) {
                if e.to_string_lossy().contains("typed")
                    && !e.to_string_lossy().contains("selfhost")
                {
                    std::fs::write(&e, "damaged").unwrap();
                    damaged += 1;
                }
            }
            let env = [strict[0], ("PROM_ENGINE", engine)];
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
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Lowering's types, and the TIR of the flows it lowers, worked out by
/// `selfhost/lower.prom` (`PROM_LOWER`, spec/typed.md §6.82, §6.87 and
/// §6.91): unset (`prom`, the default), `prom` and `compare`, on both
/// engines, `test` and `build` of the examples print what they print when
/// lowered in Rust (`rust`), `compare` finds no difference, and lower.prom
/// did run and lower flows; a value that is not a mode is refused.
#[test]
fn lowering_s_types_worked_out_in_prom_are_rusts() {
    // `prom build` links against the runtime library: give it one, the way
    // the other tests that build do (tests/common/mod.rs).
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_prom"));
    // As the other tests that build, only where the library is `libprom_rt.a`.
    let rt = if cfg!(unix) {
        common::runtime_lib(&exe).unwrap()
    } else {
        None
    };
    let rt_lib = rt
        .as_ref()
        .map(|r| r.path.to_string_lossy().to_string())
        .unwrap_or_default();
    for (name, file) in [("shop", "shop.prom"), ("support", "support.prom")] {
        let dir = example(name);
        let mut cases: Vec<Vec<&str>> = vec![vec!["test", "--offline"]];
        if rt.is_some() {
            cases.push(vec!["build", file, "-o", "made"]);
        }
        for engine in ["native", "vm"] {
            for case in &cases {
                let _ = std::fs::remove_dir_all(store_of(&dir));
                let (want, want_out, want_err) = prom_env(
                    &dir,
                    case,
                    &[
                        ("PROM_ENGINE", engine),
                        ("PROM_LOWER", "rust"),
                        ("PROM_RT_LIB", rt_lib.as_str()),
                    ],
                );
                // "" is `PROM_LOWER` empty: the default, `prom`.
                for mode in ["", "prom", "compare"] {
                    let _ = std::fs::remove_dir_all(store_of(&dir));
                    let env = [
                        ("PROM_ENGINE", engine),
                        ("PROM_LOWER", mode),
                        ("PROM_TYPED_STATS", "1"),
                        ("PROM_RT_LIB", rt_lib.as_str()),
                    ];
                    let (got, got_out, got_err) = prom_env(&dir, case, &env);
                    let what = format!("{case:?} in {name} on {engine}, PROM_LOWER={mode}");
                    assert!(
                        got_err.contains("worked out by lower.prom"),
                        "{what}: {got_err}"
                    );
                    // lower.prom lowers every flow, `ask` too: none is
                    // left to the Rust lowering (§6.89).
                    assert!(
                        got_err.contains(" by lower.prom\n") && !got_err.contains(" in Rust for "),
                        "{what}: {got_err}"
                    );
                    assert_eq!(want_out, got_out, "stdout of {what}");
                    let kept: String = got_err
                        .lines()
                        .filter(|l| !l.starts_with("typed"))
                        .map(|l| format!("{l}\n"))
                        .collect();
                    let want_kept: String = want_err
                        .lines()
                        .filter(|l| !l.starts_with("typed"))
                        .map(|l| format!("{l}\n"))
                        .collect();
                    assert_eq!(want_kept, kept, "stderr of {what}");
                    assert_eq!(want.status.code(), got.status.code(), "{what}");
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    // Outcomes and system problems (spec/system.md §6), files, folders,
    // streams and locks (§8), programs, the environment and the standard
    // streams (§9), child processes (§10), tasks, channels and shared
    // cells (§12) and sockets (§13), lowered by lower.prom since §6.93:
    // their types too, on both engines, typed and with every value `dyn`.
    let fixtures: [(&str, &[&str]); 6] = [
        ("outcomes", &["main.prom", "prom.toml", "data/note.txt"]),
        ("files", &["main.prom", "prom.toml", "data/lines.txt"]),
        ("program", &["main.prom", "prom.toml"]),
        ("processes", &["main.prom", "prom.toml", "child.prom"]),
        ("tasks", &["main.prom", "prom.toml"]),
        ("sockets", &["main.prom", "prom.toml"]),
    ];
    for (name, files) in fixtures {
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/offline")
            .join(name);
        for (engine, dynamic) in [("native", ""), ("vm", ""), ("native", "1"), ("vm", "1")] {
            let dir = TempDir::new(&format!("prom-cli-lower-{name}-{engine}-{dynamic}"));
            std::fs::create_dir_all(dir.join("data")).unwrap();
            for f in files {
                std::fs::copy(from.join(f), dir.join(f)).unwrap();
            }
            let args = ["test", "--offline", "--no-cache"];
            let (want, want_out, _) = prom_env(
                &dir,
                &args,
                &[
                    ("PROM_ENGINE", engine),
                    ("PROM_LOWER", "rust"),
                    ("PROM_EVERY_FLOW_DYN", dynamic),
                ],
            );
            let env = [
                ("PROM_ENGINE", engine),
                ("PROM_LOWER", "compare"),
                ("PROM_EVERY_FLOW_DYN", dynamic),
                ("PROM_TYPED_STATS", "1"),
            ];
            let (got, got_out, got_err) = prom_env(&dir, &args, &env);
            let what = format!("{name} on {engine}, PROM_EVERY_FLOW_DYN={dynamic}");
            // No flow is left to the Rust lowering (§6.93).
            assert!(!got_err.contains(" in Rust for "), "{what}: {got_err}");
            // With every value `dyn`, lower.prom lowered them, compared
            // with Rust's (§6.93).
            if dynamic == "1" {
                assert!(
                    got_err.contains("lowered with every value `dyn` by lower.prom"),
                    "{what}: {got_err}"
                );
            }
            assert!(
                got_err.contains("worked out by lower.prom"),
                "{what}: {got_err}"
            );
            // lower.prom lowered flows itself, compared byte for byte with
            // the Rust lowering's (§6.87).
            let by_prom: usize = got_err
                .lines()
                .filter_map(|l| {
                    let (_, rest) = l.split_once(" us: ")?;
                    rest.split_once(" by lower.prom")?.0.parse::<usize>().ok()
                })
                .sum();
            assert!(by_prom > 0, "{what}: {got_err}");
            assert_eq!(want_out, got_out, "{what}");
            assert_eq!(want.status.code(), got.status.code(), "{what}: {got_err}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
    let dir = example("shop");
    let (out, _, err) = prom_env(
        &dir,
        &["test", "--offline", "--no-cache"],
        &[("PROM_LOWER", "python")],
    );
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("PROM_LOWER is `python`"), "{err}");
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
/// prom reads it, with the output it had with the Rust front end.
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
    // Under a name of its own, which the output says.
    let trace = {
        let named = ".prom-traces/shout.json";
        std::fs::rename(dir.join(trace), dir.join(named)).unwrap();
        named
    };
    let out = kept(&dir, "replay", &["replay", trace, "--no-trace"]);
    assert!(out.contains("hi!"), "{out}");
    kept(&dir, "replay-to-test", &["replay", trace, "--to-test"]);
    // A change to the program since the trace is seen the same way.
    std::fs::write(
        dir.join("helper.prom"),
        "flow shout message as text, gives text:\n    finish with message + \"?\"\n",
    )
    .unwrap();
    let out = kept(&dir, "replay-changed", &["replay", trace, "--no-trace"]);
    assert!(out.contains("hi?"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `prom build` compiles the flows of the trees of the parser written in
/// prom, and the executable does what `prom run` does; `--selfhost`, still
/// taken, changes nothing.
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
        // An executable carries its trees, calls and types, and runs no
        // checker at start (spec/typed.md §6.58, §6.60).
        let strict: &[(&str, &str)] = &[("PROM_TYPES_STRICT", "1")];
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
    {
        let front = "--selfhost";
        let (got_code, got_out, got_err, got_ran) = built(&[front]);
        assert_eq!(code, got_code, "{front}: {got_err}");
        assert_eq!(stdout, got_out, "{front}");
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
    // A program with errors is not built, with the messages the Rust front
    // end gave.
    kept(
        &dir,
        "build-broken",
        &["build", "broken.prom", "-o", "program"],
    );
    assert!(!dir.join("program").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file whose flows lowering would find not sound if it lowered them: two
/// branches of `together` make `summary` (E0302). It is never run.
const UNSOUND: &str = "flow f message as text, gives text:\n    together:\n        ask summary, answer is text:\n            Summarize.\n        set summary to \"again\"\n    finish with summary\n";

/// [`shouting`] with [`UNSOUND`] beside it, as `unsound.prom`, which
/// `shout.prom` does not use.
fn beside_unsound(name: &str) -> TempDir {
    let dir = shouting(name);
    std::fs::write(dir.join("unsound.prom"), UNSOUND).unwrap();
    dir
}

/// The engines a run can be asked for (`PROM_ENGINE`): the native ones
/// only in a build that has them.
fn every_engine() -> Vec<&'static str> {
    let mut engines = vec!["vm"];
    if cfg!(feature = "native") {
        engines.push("native");
    }
    engines
}

/// Without `prom.toml`, errors in files a file does not use do not block
/// `prom run` of it (spec/core.md §2.1): on every engine, with `--flow`
/// too, and again from the project's cache, it runs without lowering
/// those files, which may not be sound (spec/typed.md §6.64). `prom check
/// --json` does not print how many errors they have.
#[test]
fn a_lone_file_runs_beside_files_with_errors_on_every_engine() {
    let dir = beside_unsound("prom-cli-beside-run");
    for engine in every_engine() {
        for args in [
            &["run", "shout.prom", "hi", "--no-trace"][..],
            &["run", "shout.prom", "--flow", "main", "hi", "--no-trace"][..],
            &["run", "helper.prom", "hi", "--no-trace"][..],
        ] {
            // The second time from what the first kept in the cache.
            for round in 0..2 {
                let (out, stdout, stderr) = prom_env(&dir, args, &[("PROM_ENGINE", engine)]);
                assert!(
                    out.status.success(),
                    "{engine} {args:?} ({round}): {stdout}{stderr}"
                );
                assert_eq!(stdout, "hi!\n", "{engine} {args:?} ({round}): {stderr}");
                assert!(!stderr.contains("panicked"), "{engine} {args:?}: {stderr}");
            }
        }
    }
    let (out, stdout, stderr) = prom(&dir, &["check", "--json", "shout.prom"]);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(!stdout.contains("errors_elsewhere"), "{stdout}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `prom test` of a file beside files with errors it does not use runs its
/// tests on every engine (spec/typed.md §6.64).
#[test]
fn a_lone_file_is_tested_beside_files_with_errors_on_every_engine() {
    let dir = beside_unsound("prom-cli-beside-test");
    std::fs::write(
        dir.join("shout.prom"),
        "flow main message as text, gives text:\n    set r to run helper.shout\n    finish with r\n\ntest \"main shouts\":\n    message: \"hi\"\n    expect result: \"hi!\"\n",
    )
    .unwrap();
    for engine in every_engine() {
        let args = ["test", "shout.prom", "--offline"];
        let (out, stdout, stderr) = prom_env(&dir, &args, &[("PROM_ENGINE", engine)]);
        assert!(out.status.success(), "{engine}: {stdout}{stderr}");
        assert!(stdout.contains("1 passed, 0 failed"), "{engine}: {stdout}");
        assert!(!stderr.contains("panicked"), "{engine}: {stderr}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `prom replay` of a trace of a file beside files with errors it does not
/// use replays it on every engine (spec/typed.md §6.64).
#[test]
fn a_lone_file_is_replayed_beside_files_with_errors_on_every_engine() {
    let dir = beside_unsound("prom-cli-beside-replay");
    let (out, _, stderr) = prom_env(&dir, &["run", "shout.prom", "hi"], &[("PROM_ENGINE", "vm")]);
    assert!(out.status.success(), "{stderr}");
    let traces: Vec<String> = std::fs::read_dir(dir.join(".prom-traces"))
        .unwrap()
        .flatten()
        .map(|e| format!(".prom-traces/{}", e.file_name().to_string_lossy()))
        .collect();
    let [trace] = traces.as_slice() else {
        panic!("{traces:?}")
    };
    for engine in every_engine() {
        let args = ["replay", trace, "--no-trace"];
        let (out, stdout, stderr) = prom_env(&dir, &args, &[("PROM_ENGINE", engine)]);
        assert!(out.status.success(), "{engine}: {stdout}{stderr}");
        assert!(stdout.contains("hi!"), "{engine}: {stdout}");
        assert!(!stderr.contains("panicked"), "{engine}: {stderr}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `prom build` of a file beside files with errors it does not use builds
/// it, and the executable runs (it lowers what `prom run` lowers,
/// spec/typed.md §6.64). `PROM_BUILD_DYN=1`, which compiled the dynamic IR
/// instead until prom 0.17, is refused with exit code 2 (PROM-157); and the
/// executable refuses the engines removed, as `prom` does.
#[cfg(unix)]
#[test]
fn a_lone_file_is_built_beside_files_with_errors() {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_prom"));
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    if Command::new(&cc).arg("--version").output().is_err() {
        eprintln!("skipped: no C compiler (`{cc}`) to link with");
        return;
    }
    let Some(rt) = common::runtime_lib(&exe).unwrap() else {
        return;
    };
    let dir = beside_unsound("prom-cli-beside-build");
    let rt_lib = rt.path.to_string_lossy().to_string();
    let args = ["build", "shout.prom", "-o", "program"];
    let (out, stdout, stderr) = prom_env(
        &dir,
        &args,
        &[("PROM_RT_LIB", rt_lib.as_str()), ("PROM_BUILD_DYN", "1")],
    );
    assert_eq!(out.status.code(), Some(2), "{stdout}{stderr}");
    assert_eq!(
        stderr,
        "prom build: PROM_BUILD_DYN=1 is no longer taken: the dynamic engines were removed after prom 0.17; prom build compiles the typed IR\n"
    );
    assert!(!dir.join("program").exists());
    let (out, stdout, stderr) = prom_env(&dir, &args, &[("PROM_RT_LIB", rt_lib.as_str())]);
    if stderr.contains("no native engine") {
        eprintln!("skipped: {stderr}");
        return;
    }
    assert!(out.status.success(), "{stdout}{stderr}");
    let ran = Command::new(dir.join("program"))
        .args(["hi", "--no-trace"])
        .current_dir(&dir)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "{err}");
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "hi!\n", "{err}");
    // The engines removed are refused there too, as by `prom`.
    for (engine, what) in [
        ("tree", "the tree interpreter was"),
        ("vm-dyn", "the dynamic engines were"),
        ("native-dyn", "the dynamic engines were"),
    ] {
        let refused = Command::new(dir.join("program"))
            .args(["hi", "--no-trace"])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("PROM_ENGINE", engine)
            .output()
            .unwrap();
        assert_eq!(refused.status.code(), Some(2), "{engine}: {refused:?}");
        assert_eq!(
            String::from_utf8_lossy(&refused.stderr),
            format!(
                "program: PROM_ENGINE={engine} is no longer taken: {what} removed after prom 0.17; PROM_ENGINE names native or vm\n"
            ),
        );
    }
    let _ = std::fs::remove_file(dir.join("program"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file with errors never runs: `prom run`, `test`, `build` (not on
/// Windows, which it does not support yet) and `replay` stop with the errors `prom check` shows and `cannot run`, on every
/// engine, and nothing panics (spec/typed.md §6.64).
#[test]
fn a_file_with_errors_stops_before_it_is_lowered_on_every_engine() {
    let dir = beside_unsound("prom-cli-errors");
    let (out, _, stderr) = prom_env(&dir, &["run", "shout.prom", "hi"], &[("PROM_ENGINE", "vm")]);
    assert!(out.status.success(), "{stderr}");
    let traces: Vec<String> = std::fs::read_dir(dir.join(".prom-traces"))
        .unwrap()
        .flatten()
        .map(|e| format!(".prom-traces/{}", e.file_name().to_string_lossy()))
        .collect();
    let [trace] = traces.as_slice() else {
        panic!("{traces:?}")
    };
    // The file the trace ran, now with the errors of `unsound.prom`.
    let shout = std::fs::read_to_string(dir.join("shout.prom")).unwrap();
    std::fs::write(
        dir.join("shout.prom"),
        format!("{shout}\n{}", UNSOUND.replace("flow f ", "flow g ")),
    )
    .unwrap();
    for engine in every_engine() {
        for args in [
            &["run", "unsound.prom", "hi", "--no-trace"][..],
            &["run", "unsound.prom", "--flow", "f", "hi", "--no-trace"][..],
            &["run", "shout.prom", "--flow", "main", "hi", "--no-trace"][..],
            &["test", "unsound.prom", "--offline"][..],
            // `prom build` is not supported on Windows yet.
            #[cfg(unix)]
            &["build", "unsound.prom", "-o", "program"][..],
            &["replay", trace, "--no-trace"][..],
        ] {
            let (out, stdout, stderr) = prom_env(&dir, args, &[("PROM_ENGINE", engine)]);
            assert_eq!(
                out.status.code(),
                Some(1),
                "{engine} {args:?}: {stdout}{stderr}"
            );
            assert!(
                stderr.contains("error[E0302]")
                    && stderr.contains("cannot run: 1 error(s); fix them first"),
                "{engine} {args:?}: {stderr}"
            );
            assert!(!stderr.contains("panicked"), "{engine} {args:?}: {stderr}");
            assert!(!dir.join("program").exists(), "{engine} {args:?}");
        }
    }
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

/// `prom fmt` on a file, a folder and stdin, and `--check` on a file and a
/// folder, with the front end written in prom (spec/typed.md §6.61): the
/// text, the lines printed and the exit codes the Rust front end gave.
#[test]
fn fmt_rewrites_files_folders_and_stdin_alike() {
    let dir = TempDir::new("prom-cli-fmt-alike");
    let old = "flow main words as list of text, gives text:\n    if count(words) > 0 and (run size with w: words[1]) > 2:\n        finish with part(words[1], 1, 2)\n    finish with value_or(\"\", \"x\")\n\nflow size w as text, gives integer:\n    finish with length(w)\n";
    let new = "flow main words as list of text, gives text:\n    if count of words is more than 0:\n        set size to run size with w: item 1 of words\n        if size is more than 2:\n            finish with characters 1 to 2 of item 1 of words\n    finish with \"\" otherwise \"x\"\n\nflow size w as text, gives integer:\n    finish with length of w\n";
    let out = {
        use std::io::Write as _;
        let mut child = Command::new(env!("CARGO_BIN_EXE_prom"))
            .args(["fmt", "-"])
            .current_dir(&dir)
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
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), new);
    assert!(out.stderr.is_empty(), "{out:?}");
    // As a project writes its paths: canonical, without the `\\?\` prefix
    // on Windows.
    let file = prom::project::canonicalize(&dir).unwrap().join("main.prom");
    let file = file.display();
    for (args, code, said, text) in [
        (
            &["fmt", "--check", "main.prom"][..],
            1,
            "would rewrite main.prom\n".to_string(),
            old,
        ),
        (
            &["fmt", "--check", "."],
            1,
            format!("would rewrite {file}\n"),
            old,
        ),
        (
            &["fmt", "main.prom"],
            0,
            "rewrote main.prom\n".to_string(),
            new,
        ),
        (&["fmt", "."], 0, format!("rewrote {file}\n"), new),
    ] {
        std::fs::write(dir.join("main.prom"), old).unwrap();
        let (out, stdout, stderr) = prom(&dir, args);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {stderr}");
        assert_eq!(stdout, said, "{args:?}");
        assert!(stderr.is_empty(), "{args:?}: {stderr}");
        assert_eq!(
            std::fs::read_to_string(dir.join("main.prom")).unwrap(),
            text,
            "{args:?}"
        );
    }
}

/// `prom fmt` tells a list from text (`part`, `l[i]`) with the types of the
/// checker written in prom (spec/typed.md §6.58): on a project and on
/// stdin. Before, `prom fmt -` had no types and wrote `characters` for a
/// list.
#[test]
fn fmt_takes_the_prom_checkers_types() {
    let dir = TempDir::new("prom-cli-fmt-types");
    let old = "flow main words as list of text, gives text:\n    set some to part(words, 1, 2)\n    set w to words[1]\n    set t to part(w, 1, 2)\n    finish with t + some[2]\n";
    let new = "flow main words as list of text, gives text:\n    set some to items 1 to 2 of words\n    set w to item 1 of words\n    set t to characters 1 to 2 of w\n    finish with t + item 2 of some\n";
    let strict = [("PROM_TYPES_STRICT", "1")];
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
    for (args, env) in [
        (vec!["fmt", "main.prom"], &strict[..]),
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
}
