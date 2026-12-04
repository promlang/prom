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
use std::sync::atomic::{AtomicUsize, Ordering};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A new, empty folder for one test.
fn scratch(name: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "prom-cache-{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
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
fn support() -> PathBuf {
    let dir = scratch("support").join("support");
    copy_dir(&root().join("examples/support"), &dir);
    dir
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
    assert_eq!(entries(&dir).len(), 3);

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
    assert_eq!(entries(&dir).len(), 4);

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

#[test]
fn the_language_server_reads_again_only_the_file_edited() {
    // The server gives the loader canonical paths.
    let dir = prom::project::canonicalize(&support()).unwrap();
    let billing = dir.join("billing.prom");
    let text = std::fs::read_to_string(&billing).unwrap();
    let cache = ParseCache::memory();
    let diags = |a: &prom::lsp::Analysis| format!("{:?}", a.diags);
    let check = |overlay: Option<String>| {
        let o = |p: &Path| (p == billing).then(|| overlay.clone()).flatten();
        let cached = prom::lsp::analyze_cached(&dir, &o, &cache);
        cache.sweep();
        let fresh = prom::lsp::analyze(&dir, &o);
        assert_eq!(diags(&cached), diags(&fresh));
        assert_eq!(
            shape(&cached.project, &[]),
            shape(&fresh.project, &[]),
            "the trees are the same"
        );
    };
    check(None);
    assert_eq!(cache.stats(), (0, 3));
    check(None);
    assert_eq!(cache.stats(), (3, 3));
    check(Some(text.replace("flow ", "flow x")));
    assert_eq!(cache.stats(), (5, 4), "only the edited file is read again");
    assert_eq!(cache.len(), 3, "the old text of billing.prom is forgotten");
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
fn copy_targets(name: &str) -> PathBuf {
    let dir = scratch(name);
    copy_dir(&root().join("examples"), &dir.join("examples"));
    copy_dir(&root().join("selfhost"), &dir.join("selfhost"));
    dir
}

#[test]
fn check_json_is_the_same_with_and_without_the_cache() {
    let dir = copy_targets("json");
    for target in TARGETS {
        let want = prom(&dir, &["check", "--json", "--no-cache", target]);
        assert!(
            !dir.join(target).join(".prom-cache").exists(),
            "--no-cache writes nothing"
        );
        let cold = prom(&dir, &["check", "--json", target]);
        let warm = prom(&dir, &["check", "--json", target]);
        assert_eq!(want, cold, "{target}, cold cache");
        assert_eq!(want, warm, "{target}, warm cache");
    }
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
        // And the same as the Rust checker's.
        let rust = prom(&dir, &["check", "--json", target]);
        assert_eq!(rust, warm, "{target}, the Rust checker");
    }
}

/// A cut, changed or old entry of `.prom-cache/selfhost/` (on the typed
/// engines, `.prom-cache/selfhost-typed/`) is a miss on every engine: the
/// file is read again by the prom parser, the report is the same as
/// without the cache, and the entry is written again. On the typed
/// engines, what is read from the cache is loaded typed and given to the
/// run as it is (spec/typed.md §6.11); a bad entry never gets that far.
#[test]
fn bad_selfhost_entries_are_misses_on_every_engine() {
    let dir = support();
    let args = ["check", "--selfhost", "--json", "."];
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
    let want = run(
        "vm-dyn",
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
    for engine in ["vm-dyn", "vm", "native"] {
        let _ = std::fs::remove_dir_all(dir.join(".prom-cache"));
        assert_eq!(run(engine, &args), want, "{engine}, cold");
        let good: Vec<(PathBuf, Vec<u8>)> = selfhost_entries()
            .into_iter()
            .map(|e| {
                let b = std::fs::read(&e).unwrap();
                (e, b)
            })
            .collect();
        assert_eq!(good.len(), 3, "an entry for each file");
        assert_eq!(run(engine, &args), want, "{engine}, warm");
        for how in 0..8 {
            for (e, bytes) in &good {
                match how {
                    6 => {
                        // An entry of the version before (`prom-cache 3`).
                        let mut b = bytes.clone();
                        b[11] = b'3';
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
                for (e, bytes) in &good {
                    assert_eq!(
                        &std::fs::read(e).unwrap(),
                        bytes,
                        "{engine}: written again after {how}"
                    );
                }
                assert_eq!(run(engine, &args), want, "{engine}, after {how}");
            } else {
                for (e, bytes) in &good {
                    std::fs::remove_dir(e).unwrap();
                    std::fs::write(e, bytes).unwrap();
                }
            }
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
                .map(|i| {
                    let mut args = vec!["check", "--json", target];
                    if i % 2 == 1 && target == "support" {
                        args.insert(1, "--selfhost");
                    }
                    Command::new(env!("CARGO_BIN_EXE_prom"))
                        .args(&args)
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
            let c = ParseCache::disk();
            let (p, _) = project::load_cached(&dir.join(target), &|_| None, &c);
            assert_eq!(c.stats(), (p.modules.len(), 0), "every entry is whole");
        }
    }
}

/// The selfhost programs' typed program in the user's cache (spec/typed.md
/// §6.10): a missing, cut, changed, old or another build's entry is a miss
/// on the typed engines, the report is the same as without it, and the
/// entry is written again, the same bytes; a good one is read.
#[test]
fn bad_typed_program_entries_are_misses() {
    let dir = support();
    let user = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("prom-typed-program-{}", std::process::id()));
    let run = |engine: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_prom"))
            .args(["check", "--selfhost", "--json", "--no-cache", "."])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("PROM_ENGINE", engine)
            .env("PROM_CACHE_DIR", &user)
            .env("PROM_TYPED_STATS", "1")
            .output()
            .unwrap();
        let read = String::from_utf8_lossy(&out.stderr)
            .contains("the flows kept with the program: read and verified");
        ((out.stdout, out.status.code()), read)
    };
    let typed = || {
        let mut e: Vec<PathBuf> = entries(&user)
            .into_iter()
            .filter(|e| {
                e.parent()
                    .and_then(|d| d.parent())
                    .is_some_and(|d| d.ends_with("typed"))
            })
            .collect();
        e.sort();
        e
    };
    let (want, _) = run("vm-dyn");
    for engine in ["vm", "native"] {
        let _ = std::fs::remove_dir_all(&user);
        assert_eq!(run(engine), (want.clone(), false), "{engine}, none kept");
        let e = typed();
        assert_eq!(e.len(), 1, "{engine}: one entry");
        let good = std::fs::read(&e[0]).unwrap();
        assert_eq!(run(engine), (want.clone(), true), "{engine}, kept");
        for how in 0..8 {
            match how {
                6 => {
                    let mut b = good.clone();
                    b[11] = b'3';
                    std::fs::write(&e[0], b).unwrap();
                }
                7 => {
                    // Another build of prom: another key, in the entry.
                    let mut b = good.clone();
                    let at = b.windows(7).position(|w| w == b"sources").unwrap();
                    b[at] = b'S';
                    std::fs::write(&e[0], b).unwrap();
                }
                _ => corrupt(&e[0], how),
            }
            assert_eq!(
                run(engine),
                (want.clone(), false),
                "{engine}, broken with {how}"
            );
            if how == 4 {
                std::fs::remove_dir(&e[0]).unwrap();
                std::fs::write(&e[0], &good).unwrap();
                continue;
            }
            assert_eq!(
                std::fs::read(&e[0]).unwrap(),
                good,
                "{engine}: written again after {how}"
            );
            assert_eq!(run(engine), (want.clone(), true), "{engine}, after {how}");
        }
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
    let user = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("prom-native-pack-{}", std::process::id()));
    let run = || {
        let out = Command::new(env!("CARGO_BIN_EXE_prom"))
            .args(["check", "--selfhost", "--json", "--no-cache", "."])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("PROM_ENGINE", "native")
            .env("PROM_NATIVE_BACKGROUND", "0")
            .env("PROM_CACHE_DIR", &user)
            .env("PROM_TYPED_STATS", "1")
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
            .env("PROM_ENGINE", "vm-dyn")
            .env("PROM_CACHE_DIR", "")
            .output()
            .unwrap();
        (out.stdout, out.status.code())
    };
    assert_eq!(run(), (want.clone(), false), "nothing kept");
    let e = pack();
    let good = std::fs::read(&e).unwrap();
    assert_eq!(run(), (want.clone(), true), "kept");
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
