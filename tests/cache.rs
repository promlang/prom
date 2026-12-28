//! The parse cache (`src/cache/`): what is kept in `.prom-cache/` and in
//! memory never changes a result.
//!
//! - an edit reads that file again and no other;
//! - another version of prom (another key) reads every file again;
//! - a corrupt, cut or unreadable entry is ignored and written again;
//! - `prom check --json` (and `--selfhost`) prints the same bytes with no
//!   cache, a cold one and a warm one, on every example and on `selfhost/`;
//! - several `prom` processes filling the same cache at once leave it whole.

use prom::cache::{ParseCache, SelfhostCache};
use prom::project::{self, Project};
use prom::selfhost::{self, Session};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;

mod common;
use common::TempDir;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A new, empty folder for one test.
fn scratch(name: &str) -> TempDir {
    TempDir::new(&format!("prom-cache-{name}"))
}

/// Copy a folder, without its hidden files (an old `.prom-cache/`).
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let name = e.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let (src, dst) = (e.path(), to.join(&name));
        if src.is_dir() {
            copy_dir(&src, &dst);
        } else {
            std::fs::copy(&src, &dst).unwrap();
        }
    }
}

/// The example `support` in a folder of its own.
fn support() -> TempDir {
    let dir = scratch("support");
    let support = dir.join("support");
    copy_dir(&root().join("examples/support"), &support);
    dir.at(support)
}

/// Everything about a loaded project that comes from its files: the trees
/// (with their spans) and the problems, as text.
fn shape(p: &Project, diags: &[prom::diag::Diagnostic]) -> String {
    let mut out = format!("{diags:#?}\n");
    for m in &p.modules {
        out.push_str(&format!("{} {:?} {:#?}\n", m.rel, m.file, m.ast));
    }
    out
}

fn load(dir: &Path, cache: &ParseCache) -> String {
    let (p, diags) = project::load_cached(dir, &|_| None, cache);
    shape(&p, &diags)
}

/// Every entry file of the cache under `dir`.
fn entries(dir: &Path) -> Vec<PathBuf> {
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else {
                out.push(p);
            }
        }
    }
    let mut out = vec![];
    walk(&dir.join(".prom-cache"), &mut out);
    out.sort();
    out
}

#[test]
fn an_edit_reads_again_only_the_file_edited() {
    let dir = support();
    let want = load(&dir, &ParseCache::off());

    let cold = ParseCache::disk();
    assert_eq!(load(&dir, &cold), want);
    assert_eq!(cold.stats(), (0, 3), "three modules, all read");
    // One entry for each file, and one for the trees of all of them.
    assert_eq!(entries(&dir).len(), 4);

    let warm = ParseCache::disk();
    assert_eq!(load(&dir, &warm), want);
    assert_eq!(warm.stats(), (3, 0), "all three from the cache");

    let billing = dir.join("billing.prom");
    let text = std::fs::read_to_string(&billing).unwrap();
    std::fs::write(&billing, text.replace("flow ", "flow  ")).unwrap();
    let want = load(&dir, &ParseCache::off());
    let edited = ParseCache::disk();
    assert_eq!(load(&dir, &edited), want);
    assert_eq!(edited.stats(), (2, 1), "only billing.prom is read again");
    assert_eq!(entries(&dir).len(), 6);

    // Back to the old text: its entry is still there.
    std::fs::write(&billing, &text).unwrap();
    let back = ParseCache::disk();
    load(&dir, &back);
    assert_eq!(back.stats(), (3, 0));
}

#[test]
fn a_file_moved_to_another_place_keeps_its_entry() {
    // The tree is kept without its file's id: a project where the file has
    // another id (here, a file added before it) reads it from the cache
    // with the right spans.
    let dir = support();
    load(&dir, &ParseCache::disk());
    std::fs::write(dir.join("aaa.prom"), "flow first:\n  finish\n").unwrap();
    let want = load(&dir, &ParseCache::off());
    let c = ParseCache::disk();
    assert_eq!(load(&dir, &c), want);
    assert_eq!(c.stats(), (3, 1));
}

#[test]
fn another_version_reads_every_file_again() {
    let dir = support();
    let want = load(&dir, &ParseCache::off());
    let v1 = ParseCache::disk_with_key("prom 0.5.0 sources a");
    load(&dir, &v1);
    assert_eq!(v1.stats(), (0, 3));
    let v2 = ParseCache::disk_with_key("prom 0.6.0 sources a");
    assert_eq!(load(&dir, &v2), want);
    assert_eq!(v2.stats(), (0, 3), "a new version reads every file");
    let build = ParseCache::disk_with_key("prom 0.5.0 sources b");
    load(&dir, &build);
    assert_eq!(
        build.stats(),
        (0, 3),
        "so does a new build of the same version"
    );
    // An entry whose key differs from the one wanted is never used, even
    // under the wanted entry's name.
    let v1_again = ParseCache::disk_with_key("prom 0.5.0 sources a");
    load(&dir, &v1_again);
    assert_eq!(v1_again.stats(), (3, 0));
}

/// Ways to break an entry.
fn corrupt(path: &Path, how: usize) {
    let bytes = std::fs::read(path).unwrap();
    match how % 6 {
        0 => std::fs::write(path, b"").unwrap(),
        1 => std::fs::write(path, &bytes[..bytes.len() / 2]).unwrap(),
        2 => {
            let mut b = bytes;
            let at = b.len() - 3;
            b[at] ^= 0x40;
            std::fs::write(path, b).unwrap();
        }
        3 => std::fs::write(path, b"not a cache entry at all").unwrap(),
        4 => {
            // An unreadable entry: a folder in its place.
            std::fs::remove_file(path).unwrap();
            std::fs::create_dir(path).unwrap();
        }
        _ => {
            let mut b = bytes;
            b.extend_from_slice(b"trailing");
            std::fs::write(path, b).unwrap();
        }
    }
}

#[test]
fn corrupt_entries_are_ignored_and_written_again() {
    for how in 0..6 {
        let dir = support();
        let want = load(&dir, &ParseCache::off());
        load(&dir, &ParseCache::disk());
        for e in entries(&dir) {
            corrupt(&e, how);
        }
        let c = ParseCache::disk();
        assert_eq!(load(&dir, &c), want, "corrupted with {how}");
        assert_eq!(c.stats(), (0, 3), "corrupted with {how}");
        if how != 4 {
            let again = ParseCache::disk();
            assert_eq!(load(&dir, &again), want);
            assert_eq!(again.stats(), (3, 0), "written again after {how}");
        }
    }
    // A cache folder that is a file: nothing can be written, and nothing
    // changes.
    let dir = support();
    std::fs::write(dir.join(".prom-cache"), "x").unwrap();
    let want = load(&dir, &ParseCache::off());
    assert_eq!(load(&dir, &ParseCache::disk()), want);
}

/// The language server's session keeps what the prom parser read of each
/// text (`prom::lsp::analyze_selfhost`): a check after an edit reads only
/// the file edited again, and finds what a session of its own finds; the
/// old text is forgotten when the server keeps only the texts it has now.
#[test]
fn the_language_server_reads_again_only_the_file_edited() {
    // The server gives the loader canonical paths.
    let support = support();
    let dir = prom::project::canonicalize(&support).unwrap();
    let billing = dir.join("billing.prom");
    let text = std::fs::read_to_string(&billing).unwrap();
    let edited = text.replace("flow ", "flow x");
    let mut session = Session::new();
    let diags = |a: &prom::lsp::Analysis| format!("{:?}", a.diags);
    let mut check = |overlay: Option<String>| {
        let o = |p: &Path| (p == billing).then(|| overlay.clone()).flatten();
        let kept = prom::lsp::analyze_selfhost(&dir, &o, &mut session).unwrap();
        let fresh = prom::lsp::analyze_selfhost(&dir, &o, &mut Session::new()).unwrap();
        assert_eq!(diags(&kept), diags(&fresh));
        assert_eq!(
            shape(&kept.project, &[]),
            shape(&fresh.project, &[]),
            "the trees are the same"
        );
        session.kept()
    };
    assert_eq!(check(None), 3);
    assert_eq!(check(None), 3, "nothing is read again");
    assert_eq!(
        check(Some(edited.clone())),
        4,
        "only the edited file is read again"
    );
    session.retain(|source| source != text);
    assert_eq!(
        session.kept(),
        3,
        "the old text of billing.prom is forgotten"
    );
}

#[test]
fn the_prom_parser_is_run_only_on_files_not_seen_before() {
    let dir = support();
    let (p, earlier, _) = project::load_apart(&dir);
    let check = |key: &str| {
        let mut s = Session::with_cache(SelfhostCache::with_key(&p.root, key));
        let doc = selfhost::on_large_stack(|| s.check(&p, &earlier, "support")).unwrap();
        (doc, s.cache().unwrap().stats())
    };
    let want = selfhost::on_large_stack(|| Session::new().check(&p, &earlier, "support")).unwrap();
    assert_eq!(check("a"), (want.clone(), (0, 3)));
    assert_eq!(check("a"), (want.clone(), (3, 0)));
    assert_eq!(check("b"), (want.clone(), (0, 3)), "another key");
    let selfhost_entries = || {
        entries(&p.root)
            .into_iter()
            .filter(|e| e.to_string_lossy().contains("selfhost"))
            .collect::<Vec<_>>()
    };
    for (how, e) in selfhost_entries().iter().enumerate() {
        corrupt(e, how);
    }
    let (doc, (hits, misses)) = check("a");
    assert_eq!(doc, want);
    assert!(misses >= 3 && hits <= 3, "corrupt entries are read again");
}

/// Run `prom` in `dir`.
fn prom(dir: &Path, args: &[&str]) -> (Vec<u8>, Option<i32>) {
    let out = Command::new(env!("CARGO_BIN_EXE_prom"))
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    (out.stdout, out.status.code())
}

/// The trees the prom parser gives for a project's files, kept as Rust
/// trees for `prom run` and `prom test` (`prom-asts`, spec/typed.md
/// §6.55): one entry, written by the first run, used by the next (which
/// prints the same), written again when it is damaged, and a new one for
/// a project whose files changed; each run prints what a run without the
/// cache prints.
#[test]
fn the_prom_parsers_trees_are_kept_for_runs() {
    let dir = support();
    let args = ["test", "--offline", "."];
    let uncached = |dir: &Path| prom(dir, &["test", "--offline", "--no-cache", "."]);
    let want = uncached(&dir);
    let kept = |dir: &Path| -> Vec<PathBuf> {
        entries(dir)
            .into_iter()
            .filter(|e| e.components().any(|c| c.as_os_str() == "prom-asts"))
            .collect()
    };
    assert_eq!(prom(&dir, &args), want, "cold");
    let [entry] = kept(&dir).try_into().expect("one entry of trees");
    let bytes = std::fs::read(&entry).unwrap();
    assert_eq!(prom(&dir, &args), want, "warm");
    assert_eq!(kept(&dir), std::slice::from_ref(&entry));
    for how in 0..6 {
        corrupt(&entry, how);
        assert_eq!(prom(&dir, &args), want, "damaged with {how}");
        if how == 4 {
            // A folder in its place: nothing can be written there.
            std::fs::remove_dir(&entry).unwrap();
            prom(&dir, &args);
        }
        assert_eq!(
            std::fs::read(&entry).unwrap(),
            bytes,
            "written again after {how}"
        );
    }
    let billing = dir.join("billing.prom");
    let text = std::fs::read_to_string(&billing).unwrap();
    std::fs::write(&billing, format!("{text}\n# edited\n")).unwrap();
    let want = uncached(&dir);
    assert_eq!(prom(&dir, &args), want, "edited, cold");
    assert_eq!(prom(&dir, &args), want, "edited, warm");
    assert_eq!(kept(&dir).len(), 2, "one entry for each set of texts");
}

/// What CI checks: every example and `selfhost/`.
const TARGETS: &[&str] = &[
    "examples/support",
    "examples/invoice",
    "examples/reply/reply.prom",
    "examples/shop/shop.prom",
    "examples/review/review.prom",
    "examples/email-triage/email-triage.prom",
    "examples/invoice-check/invoice-check.prom",
    "examples/moderation",
    "examples/faq-bot/faq-bot.prom",
    "selfhost",
];

/// A copy of the examples and `selfhost/`, with no cache in it.
fn copy_targets(name: &str) -> TempDir {
    let dir = scratch(name);
    copy_dir(&root().join("examples"), &dir.join("examples"));
    copy_dir(&root().join("selfhost"), &dir.join("selfhost"));
    dir
}

#[test]
fn check_selfhost_json_is_the_same_with_and_without_the_cache() {
    let dir = copy_targets("selfhost-json");
    for target in TARGETS {
        let want = prom(
            &dir,
            &["check", "--selfhost", "--json", "--no-cache", target],
        );
        let cold = prom(&dir, &["check", "--selfhost", "--json", target]);
        let warm = prom(&dir, &["check", "--selfhost", "--json", target]);
        assert_eq!(want, cold, "{target}, cold cache");
        assert_eq!(want, warm, "{target}, warm cache");
        // Without `--selfhost`, the same.
        assert_eq!(want, prom(&dir, &["check", "--json", target]), "{target}");
    }
}

/// A cut, changed or old entry of `.prom-cache/selfhost-typed/` is a miss
/// on every engine: the file is read again by the prom parser, the report
/// is the same as without the cache, and the entry is written again. What
/// is read from the cache is loaded typed and given to the run as it is (spec/typed.md §6.11); a bad entry never gets that far.
#[test]
fn bad_selfhost_entries_are_misses_on_every_engine() {
    let dir = support();
    let args = ["check", "--selfhost", "--json", "."];
    // The selfhost programs run on their machine code linked into prom
    // whatever the program's engine (spec/typed.md §6.55); with `vm-made`
    // they run on the typed VM with the program made when they run
    // (`PROM_SELFHOST_LINKED=0`).
    let run = |engine: &str, args: &[&str]| {
        let (engine, linked) = match engine {
            "vm-made" => ("vm", "0"),
            e => (e, "1"),
        };
        let out = Command::new(env!("CARGO_BIN_EXE_prom"))
            .args(args)
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("PROM_ENGINE", engine)
            .env("PROM_SELFHOST_LINKED", linked)
            .output()
            .unwrap();
        (out.stdout, out.status.code())
    };
    let want = run(
        "vm-made",
        &["check", "--selfhost", "--json", "--no-cache", "."],
    );
    let selfhost_entries = || {
        let mut e: Vec<PathBuf> = entries(&dir)
            .into_iter()
            .filter(|e| e.to_string_lossy().contains("selfhost"))
            .collect();
        e.sort();
        e
    };
    for engine in ["vm-made", "vm", "native"] {
        let _ = std::fs::remove_dir_all(dir.join(".prom-cache"));
        assert_eq!(run(engine, &args), want, "{engine}, cold");
        // The project's entry is written by the check after the one that
        // wrote each file's.
        assert_eq!(run(engine, &args), want, "{engine}, warm");
        let good: Vec<(PathBuf, Vec<u8>)> = selfhost_entries()
            .into_iter()
            .map(|e| {
                let b = std::fs::read(&e).unwrap();
                (e, b)
            })
            .collect();
        // The project's files are kept in one entry too, found by the
        // target checked (spec/typed.md §6.53, §6.54).
        assert_eq!(good.len(), 3 + 1, "an entry for each file");
        assert_eq!(run(engine, &args), want, "{engine}, warm");
        for how in 0..8 {
            for (e, bytes) in &good {
                match how {
                    6 => {
                        // An entry of the version before (`prom-cache 4`).
                        let mut b = bytes.clone();
                        b[11] = b'4';
                        std::fs::write(e, b).unwrap();
                    }
                    7 => {
                        // Cut in the middle of its payload.
                        std::fs::write(e, &bytes[..bytes.len() - bytes.len() / 4]).unwrap();
                    }
                    _ => corrupt(e, how),
                }
            }
            assert_eq!(run(engine, &args), want, "{engine}, corrupted with {how}");
            if how != 4 {
                // Each file's entry is written again by the check that
                // found it bad; the project's, by the next one, which finds
                // each file's (spec/typed.md §6.53).
                let whole = |e: &PathBuf| e.to_string_lossy().contains("selfhost-project");
                for (e, bytes) in good.iter().filter(|(e, _)| !whole(e)) {
                    assert_eq!(
                        &std::fs::read(e).unwrap(),
                        bytes,
                        "{engine}: written again after {how}"
                    );
                }
                assert_eq!(run(engine, &args), want, "{engine}, after {how}");
                for (e, bytes) in &good {
                    assert_eq!(
                        &std::fs::read(e).unwrap(),
                        bytes,
                        "{engine}: the project's written again after {how}"
                    );
                }
            } else {
                for (e, bytes) in &good {
                    std::fs::remove_dir(e).unwrap();
                    std::fs::write(e, bytes).unwrap();
                }
            }
        }
    }
}

/// The project's typed entry is read before its files are, by the target
/// checked (spec/typed.md §6.54): after a file is edited, it is not the
/// project's, and the check is the one without the cache; the entry is
/// written again for the new texts by the next check. Each target has its
/// own: `prom check` of one file of the project and of the whole project
/// both find theirs.
#[test]
fn the_project_entry_read_ahead_is_used_only_for_its_texts() {
    let dir = support();
    let run = |engine: &str, args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_prom"))
            .args(args)
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("PROM_ENGINE", engine)
            .output()
            .unwrap();
        (out.stdout, out.status.code())
    };
    let project_entries = || -> Vec<(PathBuf, Vec<u8>)> {
        entries(&dir)
            .into_iter()
            .filter(|e| e.to_string_lossy().contains("selfhost-project"))
            .map(|e| {
                let b = std::fs::read(&e).unwrap();
                (e, b)
            })
            .collect()
    };
    let original = std::fs::read_to_string(dir.join("bugs.prom")).unwrap();
    for engine in ["vm", "native"] {
        let _ = std::fs::remove_dir_all(dir.join(".prom-cache"));
        std::fs::write(dir.join("bugs.prom"), &original).unwrap();
        let whole = ["check", "--selfhost", "--json", "."];
        let one = ["check", "--selfhost", "--json", "billing.prom"];
        let whole_cold = ["check", "--selfhost", "--json", "--no-cache", "."];
        let one_cold = [
            "check",
            "--selfhost",
            "--json",
            "--no-cache",
            "billing.prom",
        ];
        let want = run(engine, &whole_cold);
        let want_one = run(engine, &one_cold);
        for _ in 0..3 {
            assert_eq!(run(engine, &whole), want, "{engine}");
            assert_eq!(run(engine, &one), want_one, "{engine}, one file");
        }
        assert_eq!(project_entries().len(), 2, "{engine}: one for each target");
        // An edit: the entry read ahead is not the project's.
        let edited = original.replace("flow handle", "flow handle_bug");
        assert_ne!(edited, original);
        std::fs::write(dir.join("bugs.prom"), &edited).unwrap();
        let want = run(engine, &whole_cold);
        let want_one = run(engine, &one_cold);
        let before = project_entries();
        assert_eq!(run(engine, &whole), want, "{engine}, edited");
        assert_eq!(run(engine, &whole), want, "{engine}, edited, again");
        assert_ne!(project_entries(), before, "{engine}: written again");
        assert_eq!(run(engine, &whole), want, "{engine}, edited, warm");
        assert_eq!(run(engine, &one), want_one, "{engine}, one file, edited");
    }
    std::fs::write(dir.join("bugs.prom"), &original).unwrap();
}

/// A check with every value `dyn` (`PROM_EVERY_FLOW_DYN=1`) on a cache
/// that keeps some files of the project typed and not others (an entry
/// removed by a sweep, spec/typed.md §6.80): each file it reads is kept
/// under its own text, so the checks after it, on every engine, print
/// what a check without the cache prints. Before PROM-166 the run read
/// the files kept typed again, and the file it was to read was kept with
/// the first file's tokens and tree: every later check of the project
/// failed or reported the wrong file.
#[test]
fn a_check_with_every_value_dyn_keeps_each_file_under_its_own_text() {
    let dir = support();
    let args = ["check", "--selfhost", "--json", "."];
    let run = |vars: &[(&str, &str)]| {
        let (out, err, code) = prom_with(&dir, &args, vars);
        (out, code, err)
    };
    let want = {
        let (out, err, code) = prom_with(
            &dir,
            &["check", "--selfhost", "--json", "--no-cache", "."],
            &[],
        );
        (out, code, err)
    };
    // The last file: the run reads it after the files kept typed, so a
    // read too many is paired with it.
    let last = std::fs::read(dir.join("support.prom")).unwrap();
    let holds = |e: &Path, text: &[u8]| {
        std::fs::read(e)
            .unwrap()
            .windows(text.len())
            .any(|w| w == text)
    };
    for engine in ["vm", "native"] {
        let _ = std::fs::remove_dir_all(dir.join(".prom-cache"));
        let typed = [("PROM_ENGINE", engine)];
        assert_eq!(run(&typed), want, "{engine}, cold");
        assert_eq!(run(&typed), want, "{engine}, warm");
        let build = prom::cache::gc::build_folder(&dir);
        let _ = std::fs::remove_dir_all(build.join("selfhost-project"));
        let kinds = ["selfhost-typed", "selfhost"].map(|k| build.join(k));
        let removed: Vec<PathBuf> = entries(&dir)
            .into_iter()
            .filter(|e| kinds.iter().any(|k| e.starts_with(k)) && holds(e, &last))
            .collect();
        assert!(!removed.is_empty(), "{engine}: the last file's entry");
        for e in &removed {
            std::fs::remove_file(e).unwrap();
        }
        let every_dyn = [("PROM_ENGINE", "vm"), ("PROM_EVERY_FLOW_DYN", "1")];
        assert_eq!(run(&every_dyn), want, "{engine}: every value dyn");
        assert!(
            front_entries(&dir).iter().any(|e| holds(e, &last)),
            "{engine}: the last file kept typed again"
        );
        for after in ["vm", "native"] {
            let typed = [("PROM_ENGINE", after)];
            assert_eq!(run(&typed), want, "{engine}, then {after}");
            assert_eq!(run(&typed), want, "{engine}, then {after}, warm");
        }
    }
}

#[test]
fn processes_filling_one_cache_at_once_leave_it_whole() {
    let dir = scratch("concurrent");
    copy_dir(&root().join("selfhost"), &dir.join("selfhost"));
    copy_dir(&root().join("examples/support"), &dir.join("support"));
    for target in ["support", "selfhost"] {
        let want = prom(&dir, &["check", "--json", "--no-cache", target]);
        for _round in 0..3 {
            let _ = std::fs::remove_dir_all(dir.join(target).join(".prom-cache"));
            let children: Vec<_> = (0..8)
                .map(|_| {
                    Command::new(env!("CARGO_BIN_EXE_prom"))
                        .args(["check", "--json", target])
                        .current_dir(&dir)
                        .env("NO_COLOR", "1")
                        .output()
                        .unwrap()
                })
                .collect();
            for c in children {
                assert_eq!((c.stdout, c.status.code()), want, "{target}");
            }
            let all = entries(&dir.join(target));
            assert!(
                all.iter()
                    .all(|e| !e.file_name().unwrap().to_string_lossy().starts_with(".tmp")),
                "no file half written is left"
            );
            // Every entry is whole: a run that finds them all writes none
            // of them again.
            let kept = written(&dir.join(target));
            assert!(!kept.is_empty(), "{target}");
            assert_eq!(prom(&dir, &["check", "--json", target]), want, "{target}");
            assert_eq!(
                written(&dir.join(target)),
                kept,
                "{target}: every entry is whole"
            );
        }
    }
}

/// The selfhost programs' typed program and machine code, linked into prom
/// when it was built (spec/typed.md §6.50): `prom check --selfhost` reads
/// nothing from the user's cache and writes nothing to it, from its first
/// run, on `vm` and on `native`; its report is the dynamic engine's, and
/// the one of the program made and compiled when it runs
/// (`PROM_SELFHOST_LINKED=0`).
#[test]
fn the_selfhost_programs_linked_into_prom_need_no_cache() {
    let dir = support();
    let user = TempDir::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "prom-linked");
    let run = |engine: &str, linked: bool| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_prom"));
        c.args(["check", "--selfhost", "--json", "--no-cache", "."])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("PROM_ENGINE", engine)
            .env("PROM_CACHE_DIR", &user)
            .env("PROM_NATIVE_BACKGROUND", "0")
            .env("PROM_TYPED_STATS", "1");
        if !linked {
            c.env("PROM_SELFHOST_LINKED", "0");
        }
        let out = c.output().unwrap();
        let stats = String::from_utf8_lossy(&out.stderr).to_string();
        ((out.stdout, out.status.code()), stats)
    };
    let (want, _) = run("vm", false);
    for engine in ["vm", "native"] {
        let _ = std::fs::remove_dir_all(&user);
        let (got, stats) = run(engine, true);
        assert_eq!(got, want, "{engine}, linked");
        assert!(
            stats.contains("flows linked into prom"),
            "{engine}: {stats}"
        );
        if engine == "native" && cfg!(feature = "native") {
            assert!(stats.contains("linked into prom) in"), "{engine}: {stats}");
        }
        assert!(entries(&user).is_empty(), "{engine}: nothing kept");
        let (got, stats) = run(engine, false);
        assert_eq!(got, want, "{engine}, made when it runs");
        assert!(!stats.contains("linked into prom"), "{engine}: {stats}");
    }
    let _ = std::fs::remove_dir_all(&user);
}

/// The code of the selfhost programs kept whole, in one entry of the
/// user's cache (spec/typed.md §6.12): written once their code is in place,
/// then read whole; a missing, cut, changed, old or another build's entry
/// is a miss (the code of each flow is found as before), the report is the
/// same as without it, and the entry is written again, the same bytes.
#[cfg(feature = "native")]
#[test]
fn bad_native_code_packs_are_misses() {
    let dir = support();
    let user = TempDir::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "prom-native-pack");
    let run = || {
        let out = Command::new(env!("CARGO_BIN_EXE_prom"))
            .args(["check", "--selfhost", "--json", "--no-cache", "."])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("PROM_ENGINE", "native")
            .env("PROM_NATIVE_BACKGROUND", "0")
            .env("PROM_CACHE_DIR", &user)
            .env("PROM_TYPED_STATS", "1")
            // Their code compiled when they run, not the code linked into
            // prom (spec/typed.md §6.50).
            .env("PROM_SELFHOST_LINKED", "0")
            .output()
            .unwrap();
        let whole = String::from_utf8_lossy(&out.stderr).contains("the program's code read whole");
        ((out.stdout, out.status.code()), whole)
    };
    let pack = || {
        let e: Vec<PathBuf> = entries(&user)
            .into_iter()
            .filter(|e| {
                std::fs::read(e)
                    .is_ok_and(|b| b.windows(23).any(|w| w == b"the code of the program"))
            })
            .collect();
        assert_eq!(e.len(), 1, "one pack");
        e[0].clone()
    };
    let _ = std::fs::remove_dir_all(&user);
    let want = {
        let out = Command::new(env!("CARGO_BIN_EXE_prom"))
            .args(["check", "--selfhost", "--json", "--no-cache", "."])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("PROM_ENGINE", "vm")
            .env("PROM_CACHE_DIR", "")
            .output()
            .unwrap();
        (out.stdout, out.status.code())
    };
    assert_eq!(run(), (want.clone(), false), "nothing kept");
    let e = pack();
    // The first run made the typed program; the next reads it, and binds
    // the pack to it (spec/typed.md §6.36): the pack as it stays.
    assert_eq!(run(), (want.clone(), true), "kept");
    let good = std::fs::read(&e).unwrap();
    assert_eq!(run(), (want.clone(), true), "kept, bound");
    assert_eq!(std::fs::read(&e).unwrap(), good, "bound once");
    for how in 0..8 {
        match how {
            6 => {
                let mut b = good.clone();
                b[11] = b'3';
                std::fs::write(&e, b).unwrap();
            }
            7 => {
                // Another build of prom: another key, in the entry.
                let mut b = good.clone();
                let at = b.windows(7).position(|w| w == b"sources").unwrap();
                b[at] = b'S';
                std::fs::write(&e, b).unwrap();
            }
            _ => corrupt(&e, how),
        }
        assert_eq!(run(), (want.clone(), false), "broken with {how}");
        if how == 4 {
            std::fs::remove_dir(&e).unwrap();
            std::fs::write(&e, &good).unwrap();
            continue;
        }
        assert_eq!(
            std::fs::read(&e).unwrap(),
            good,
            "written again after {how}"
        );
        assert_eq!(run(), (want.clone(), true), "after {how}");
    }
    let _ = std::fs::remove_dir_all(&user);
}

/// The first `prom check --selfhost` with an empty user cache, its code
/// compiled meanwhile on a thread of its own (the default), keeps the code
/// of the whole program before it ends, however soon its check is done
/// (spec/typed.md §6.49): the next command reads it whole and runs on it
/// from its first flow, and the report is the same.
#[cfg(feature = "native")]
#[test]
fn the_first_selfhost_check_keeps_the_whole_code() {
    let dir = support();
    let user = TempDir::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "prom-first-check");
    let run = || {
        let out = Command::new(env!("CARGO_BIN_EXE_prom"))
            .args(["check", "--selfhost", "--json", "."])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("PROM_ENGINE", "native")
            .env_remove("PROM_NATIVE_BACKGROUND")
            .env("PROM_CACHE_DIR", &user)
            .env("PROM_TYPED_STATS", "1")
            // Their code compiled when they run, not the code linked into
            // prom (spec/typed.md §6.50).
            .env("PROM_SELFHOST_LINKED", "0")
            .output()
            .unwrap();
        let stats = String::from_utf8_lossy(&out.stderr).to_string();
        ((out.stdout, out.status.code()), stats)
    };
    let _ = std::fs::remove_dir_all(&user);
    let (first, _) = run();
    let packs = entries(&user)
        .into_iter()
        .filter(|e| {
            std::fs::read(e).is_ok_and(|b| b.windows(23).any(|w| w == b"the code of the program"))
        })
        .count();
    assert_eq!(packs, 1, "the first command keeps the program's code");
    let (second, stats) = run();
    assert_eq!(second, first);
    assert!(
        stats.contains("the program's code read whole"),
        "the next command reads it whole: {stats}"
    );
    let _ = std::fs::remove_dir_all(&user);
}

// Keeping the cache clean and small (`src/cache/gc.rs`).

/// Each entry file of the cache under `dir`, with when it was written and
/// its size: an entry written again (a new file renamed into place) is
/// seen.
fn written(dir: &Path) -> Vec<(PathBuf, std::time::SystemTime, u64)> {
    entries(dir)
        .into_iter()
        .filter(|e| e.file_name().is_some_and(|n| n != "sweep"))
        .map(|e| {
            let m = std::fs::metadata(&e).unwrap();
            (e, m.modified().unwrap(), m.len())
        })
        .collect()
}

/// The entries of this build of prom of what the front end written in prom
/// read of each file of the project in `dir` (`selfhost-typed`).
fn front_entries(dir: &Path) -> Vec<PathBuf> {
    let build = prom::cache::gc::build_folder(dir);
    entries(dir)
        .into_iter()
        .filter(|e| e.starts_with(&build))
        .filter(|e| {
            e.strip_prefix(&build)
                .unwrap()
                .components()
                .next()
                .is_some_and(|c| c.as_os_str() == "selfhost-typed")
        })
        .collect()
}

/// Run `prom` in `dir` with more variables: its output, stderr and status.
fn prom_with(dir: &Path, args: &[&str], vars: &[(&str, &str)]) -> (String, String, Option<i32>) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_prom"));
    c.args(args).current_dir(dir).env("NO_COLOR", "1");
    for (k, v) in vars {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
    )
}

/// A file of `bytes` bytes at `path` (and its folders), last used `ago`.
fn fake_entry(path: &Path, bytes: usize, ago: std::time::Duration) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, vec![7u8; bytes]).unwrap();
    set_used(path, ago);
}

fn set_used(path: &Path, ago: std::time::Duration) {
    let f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    f.set_modified(std::time::SystemTime::now() - ago).unwrap();
}

const HOUR: std::time::Duration = std::time::Duration::from_secs(3600);
const NOW: std::time::Duration = std::time::Duration::ZERO;

// The sweeps below are seen in the entries of what the prom parser read of
// each file (`selfhost-typed`, three for `support`) and of the project
// (`selfhost-project`, written by the second run), which they count.

/// Another build's folder is removed by the first sweep once it has not
/// been used for an hour, at once (a folder of entries of that build);
/// one used recently is kept (two builds used side by side). The layout
/// before the folders of builds is removed, `answers/` is never touched,
/// and the result is the same.
#[test]
fn a_sweep_removes_other_builds_and_the_layout_before() {
    let dir = support();
    let cache = dir.join(".prom-cache");
    let want = prom(&dir, &["check", "--json", "--no-cache", "."]);
    let old = cache.join("v0.1.0-0123456789abcdef");
    let recent = cache.join("v0.2.0-0123456789abcdef");
    for i in 0..20 {
        fake_entry(&old.join(format!("ast/{i:02}/e")), 1000, 30 * 24 * HOUR);
        fake_entry(&recent.join(format!("ast/{i:02}/e")), 1000, HOUR / 6);
    }
    fake_entry(&cache.join("ast/00/e"), 1000, NOW);
    fake_entry(&cache.join("selfhost-typed/00/e"), 1000, NOW);
    fake_entry(&cache.join("answers/a.json"), 10, 30 * 24 * HOUR);

    assert_eq!(prom(&dir, &["check", "--json", "."]), want, "cold");
    assert!(!old.exists(), "a build unused for a month is removed");
    assert!(recent.exists(), "a build used ten minutes ago is kept");
    assert!(!cache.join("ast").exists() && !cache.join("selfhost-typed").exists());
    assert!(
        cache.join("answers/a.json").exists(),
        "answers are the user's"
    );
    assert_eq!(prom(&dir, &["check", "--json", "."]), want, "warm");
    assert_eq!(
        front_entries(&dir).len(),
        3,
        "this build's entries are all there"
    );
}

/// A run that only reads the cache never sweeps it: nothing is removed
/// and the note of the last sweep is not written again. A read sets an
/// entry's time of last use when it is old.
#[test]
fn a_warm_run_does_not_sweep() {
    let dir = support();
    let cache = dir.join(".prom-cache");
    prom(&dir, &["check", "--json", "."]);
    assert!(
        cache.join("sweep").exists(),
        "the first run that writes sweeps"
    );
    // The second writes the entry of the whole project.
    prom(&dir, &["check", "--json", "."]);
    std::fs::write(cache.join("sweep"), "1 0\n").unwrap();
    let old = cache.join("v0.1.0-0123456789abcdef/ast/00/e");
    fake_entry(&old, 1000, 30 * 24 * HOUR);
    let build = prom::cache::gc::build_folder(&dir);
    let mine: Vec<PathBuf> = entries(&dir)
        .into_iter()
        .filter(|e| e.starts_with(&build))
        .collect();
    assert_eq!(mine.len(), 4, "{mine:?}");
    for e in &mine {
        set_used(e, 24 * HOUR);
    }
    prom(&dir, &["check", "--json", "."]);
    assert!(old.exists(), "no sweep in a warm run");
    assert_eq!(std::fs::read(cache.join("sweep")).unwrap(), b"1 0\n");
    // The warm run reads the entry of the whole project, not each file's
    // own (spec/typed.md §6.53).
    let read: Vec<&PathBuf> = mine
        .iter()
        .filter(|e| e.components().any(|c| c.as_os_str() == "selfhost-project"))
        .collect();
    assert_eq!(read.len(), 1);
    for e in read {
        let used = std::fs::metadata(e).unwrap().modified().unwrap();
        assert!(
            used.elapsed().unwrap() < HOUR,
            "a read marks an old entry used"
        );
    }
}

/// Over the size limit (`PROM_CACHE_LIMIT`), a run that writes removes the
/// entries used least recently, down to four fifths of the limit; the
/// result is the same, and the entries it just wrote are kept.
#[test]
fn over_the_limit_the_least_recently_used_entries_are_removed() {
    let dir = support();
    let want = prom(&dir, &["check", "--json", "--no-cache", "."]);
    let build = prom::cache::gc::build_folder(&dir);
    let fakes: Vec<PathBuf> = (0..30)
        .map(|i| build.join(format!("selfhost/{i:02}/e")))
        .collect();
    for (i, f) in fakes.iter().enumerate() {
        // The first ones are the least recently used.
        fake_entry(f, 10_000, HOUR * (40 - i as u32));
    }
    let limit = [("PROM_CACHE_LIMIT", "200KB")];
    let (out, _, code) = prom_with(&dir, &["check", "--json", "."], &limit);
    assert_eq!((out.into_bytes(), code), want);
    let left: Vec<bool> = fakes.iter().map(|f| f.exists()).collect();
    let kept = left.iter().filter(|&&k| k).count();
    assert!(kept > 0 && kept < 30, "{left:?}");
    assert!(
        left.windows(2).all(|w| w[0] <= w[1]),
        "the oldest go first: {left:?}"
    );
    let size: u64 = entries(&dir)
        .iter()
        .filter(|e| e.starts_with(&build))
        .map(|e| std::fs::metadata(e).unwrap().len())
        .sum();
    assert!(size <= 200 * 1024 * 4 / 5, "{size} bytes left");
    assert_eq!(front_entries(&dir).len(), 3, "what the run wrote is kept");
    // Under the limit and swept less than an hour ago: no sweep.
    fake_entry(&build.join("selfhost/zz/e"), 10_000, 400 * HOUR);
    std::fs::write(dir.join("new.prom"), "flow new:\n  finish\n").unwrap();
    prom_with(&dir, &["check", "--json", "."], &limit);
    assert!(build.join("selfhost/zz/e").exists());
    // A note of the last sweep that cannot be read: a sweep is due.
    std::fs::write(dir.join(".prom-cache/sweep"), "not a note").unwrap();
    std::fs::write(dir.join("new.prom"), "flow new2:\n  finish\n").unwrap();
    prom_with(&dir, &["check", "--json", "."], &[]);
    assert!(build.join("selfhost/zz/e").exists(), "under the limit");
    let note = std::fs::read_to_string(dir.join(".prom-cache/sweep")).unwrap();
    assert_eq!(note.split_whitespace().count(), 3, "{note}");
}

/// `prom cache size` shows what is kept by kind; `prom cache clear` removes
/// everything but the answers, `--all` those too.
#[test]
fn cache_size_and_clear() {
    let dir = support();
    let cache = dir.join(".prom-cache");
    let (out, _, code) = prom_with(&dir, &["cache", "size"], &[]);
    assert_eq!(code, Some(0));
    assert!(out.contains("total") && out.contains("0 B"), "{out}");
    prom(&dir, &["check", "."]);
    fake_entry(&cache.join("answers/a.json"), 10, HOUR);
    fake_entry(&cache.join("v0.1.0-0123456789abcdef/ast/00/e"), 2048, NOW);
    let (out, _, code) = prom_with(&dir, &["cache", "size", "."], &[]);
    assert_eq!(code, Some(0));
    for want in [
        "3 files",
        "selfhost-typed",
        "other builds",
        "2.0 KB",
        "answers",
        "limit 100.0 MB",
    ] {
        assert!(out.contains(want), "{want} in {out}");
    }
    let (out, _, _) = prom_with(&dir, &["cache", "size"], &[("PROM_CACHE_LIMIT", "none")]);
    assert!(out.contains("no limit"), "{out}");
    let (_, err, _) = prom_with(&dir, &["cache", "size"], &[("PROM_CACHE_LIMIT", "lots")]);
    assert!(err.contains("PROM_CACHE_LIMIT"), "{err}");

    let (out, _, code) = prom_with(&dir, &["cache", "clear"], &[]);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("answers kept"), "{out}");
    let left: Vec<_> = std::fs::read_dir(&cache)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["answers"]);
    let c = ParseCache::disk();
    load(&dir, &c);
    assert_eq!(c.stats(), (0, 3), "read again after a clear");
    let (_, _, code) = prom_with(&dir, &["cache", "clear", "--all", "."], &[]);
    assert_eq!(code, Some(0));
    assert!(!cache.exists());
    let (_, _, code) = prom_with(&dir, &["cache", "clear", "--all"], &[]);
    assert_eq!(code, Some(0), "nothing to clear");
    let (_, _, code) = prom_with(&dir, &["cache", "size", "--bad"], &[]);
    assert_eq!(code, Some(2));
    let (_, _, code) = prom_with(&dir, &["cache", "clear", "nowhere"], &[]);
    assert_eq!(code, Some(2));
    // `clear-answers` still works.
    fake_entry(&cache.join("answers/a.json"), 10, HOUR);
    let (out, _, code) = prom_with(&dir, &["cache", "clear-answers"], &[]);
    assert_eq!(code, Some(0));
    assert!(out.contains("1 saved answer"), "{out}");
}

/// Readers and writers of one cache while it is swept down to nothing, at
/// the same time: every read is a whole entry or a miss, and every tree is
/// the one read without the cache.
#[test]
fn reading_and_writing_while_a_sweep_removes_entries() {
    use std::sync::atomic::AtomicBool;
    let dir = support();
    let want = load(&dir, &ParseCache::off());
    let cache = dir.join(".prom-cache");
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        let sweeper = s.spawn(|| {
            let mut n = 0;
            while !stop.load(Ordering::Relaxed) {
                prom::cache::gc::sweep(&cache, Some(0));
                n += 1;
            }
            n
        });
        let workers: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    for _ in 0..40 {
                        assert_eq!(load(&dir, &ParseCache::disk()), want);
                    }
                })
            })
            .collect();
        for w in workers {
            w.join().unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        assert!(sweeper.join().unwrap() > 0);
    });
    // And processes: checks with a limit of nothing, so each one that
    // writes sweeps, while the others read.
    let want = prom(&dir, &["check", "--json", "--no-cache", "."]);
    for _round in 0..3 {
        let children: Vec<_> = (0..6)
            .map(|_| {
                Command::new(env!("CARGO_BIN_EXE_prom"))
                    .args(["check", "--json", "."])
                    .current_dir(&dir)
                    .env("NO_COLOR", "1")
                    .env("PROM_CACHE_LIMIT", "0")
                    .stdout(std::process::Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for c in children {
            let out = c.wait_with_output().unwrap();
            assert_eq!((out.stdout, out.status.code()), want);
        }
    }
}
