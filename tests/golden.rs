//! `prom tokens` and `prom ast` on every `.prom` file of the repository
//! print what the Rust lexer and parser printed for it when they were the
//! reference (prom 0.16), byte for byte, with the same problems and exit
//! code: `tests/fixtures/golden/` keeps it (spec/typed.md §6.60). The
//! commands print what the lexer and parser written in prom read, so this
//! is what they are tested against now that the Rust ones are on their way
//! out.
//!
//! `tests/fixtures/golden/index.txt` has, for each file, the exit code and
//! a hash (FNV-1a, 128 bits) of stdout and of stderr of each command; an
//! output of 32 KB or less is kept whole next to it, so that a difference
//! can be shown. A `.prom` file added, changed or removed needs its entry
//! written again: `PROM_BLESS=1 cargo test --test golden` writes the index
//! and the files from what the commands print now (read the difference
//! before committing it).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Outputs this long or shorter are kept whole.
const KEPT: usize = 32 * 1024;

const COMMANDS: [&str; 2] = ["tokens", "ast"];

const HEADER: &str = "\
# The output of `prom tokens` and `prom ast` on every .prom file of the
# repository, as the Rust lexer and parser gave it (prom 0.16, PROM-142):
# path, then for `tokens` and for `ast` the exit code and an FNV-1a 128
# hash of stdout and of stderr. Each output of 32 KB or less is kept
# whole next to this file (<path>.tokens, <path>.ast; stderr in
# <path>.<command>.stderr when not empty). tests/golden.rs.
";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn golden() -> PathBuf {
    root().join("tests/fixtures/golden")
}

/// FNV-1a, 128 bits, as the index writes it.
fn fnv128(bytes: &[u8]) -> String {
    let mut h: u128 = 0x6c62272e07bb014262b821756295c58d;
    for &b in bytes {
        h ^= u128::from(b);
        h = h.wrapping_mul(0x0000000001000000000000000000013B);
    }
    format!("{h:032x}")
}

/// Every `.prom` file of the repository, relative to its root, with `/`:
/// the folders that hold them, not the goldens' own.
fn prom_files() -> BTreeSet<String> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if path.is_dir() {
                if path != golden() && name != "node_modules" && name != ".prom-cache" {
                    walk(&path, out);
                }
            } else if path.extension().is_some_and(|e| e == "prom") {
                out.push(path);
            }
        }
    }
    let mut files = vec![];
    for dir in ["bench", "editors", "examples", "selfhost", "tests/fixtures"] {
        walk(&root().join(dir), &mut files);
    }
    files
        .iter()
        .map(|f| {
            f.strip_prefix(root())
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect()
}

/// What `prom <command> <file>` prints, run from the repository's root.
struct Run {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run(command: &str, file: &str) -> Run {
    let out = Command::new(env!("CARGO_BIN_EXE_prom"))
        .args([command, file])
        .current_dir(root())
        .env("NO_COLOR", "1")
        .env_remove("PROM_FRONTEND")
        .output()
        .expect("run prom");
    Run {
        code: out.status.code().unwrap_or(-1),
        stdout: out.stdout,
        stderr: out.stderr,
    }
}

/// Each file's runs, on a few threads.
fn run_all(files: &[String]) -> Vec<[Run; 2]> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    let mut out: Vec<Option<[Run; 2]>> = (0..files.len()).map(|_| None).collect();
    let done = std::sync::Mutex::new(&mut out);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(f) = files.get(i) else { break };
                    let runs = COMMANDS.map(|c| run(c, f));
                    done.lock().unwrap()[i] = Some(runs);
                }
            });
        }
    });
    out.into_iter().map(|r| r.expect("run")).collect()
}

/// The first line where two outputs differ, with the lines around it.
fn first_difference(want: &[u8], got: &[u8]) -> String {
    let (w, g) = (String::from_utf8_lossy(want), String::from_utf8_lossy(got));
    let (w, g): (Vec<&str>, Vec<&str>) = (w.lines().collect(), g.lines().collect());
    let at = (0..w.len().max(g.len()))
        .find(|&i| w.get(i) != g.get(i))
        .unwrap_or(0);
    let around = |lines: &[&str]| {
        let from = at.saturating_sub(3).min(lines.len());
        lines[from..(at + 3).min(lines.len())].join("\n")
    };
    format!(
        "first at line {}\n--- want ---\n{}\n--- got ---\n{}",
        at + 1,
        around(&w),
        around(&g)
    )
}

/// Writes the index and the kept outputs from what the commands print now.
fn bless(files: &[String]) {
    let runs = run_all(files);
    let mut index = HEADER.to_string();
    for (f, runs) in files.iter().zip(&runs) {
        index.push_str(f);
        for (command, r) in COMMANDS.iter().zip(runs) {
            let base = golden().join(format!("{f}.{command}"));
            std::fs::create_dir_all(base.parent().unwrap()).unwrap();
            let stderr = PathBuf::from(format!("{}.stderr", base.display()));
            let _ = std::fs::remove_file(&base);
            let _ = std::fs::remove_file(&stderr);
            if r.stdout.len() <= KEPT {
                std::fs::write(&base, &r.stdout).unwrap();
            }
            if !r.stderr.is_empty() {
                std::fs::write(&stderr, &r.stderr).unwrap();
            }
            index.push_str(&format!(
                "\t{}\t{}\t{}",
                r.code,
                fnv128(&r.stdout),
                fnv128(&r.stderr)
            ));
        }
        index.push('\n');
    }
    std::fs::write(golden().join("index.txt"), index).unwrap();
}

#[test]
fn tokens_and_trees_are_the_golden_ones() {
    let files: Vec<String> = prom_files().into_iter().collect();
    if std::env::var_os("PROM_BLESS").is_some_and(|v| v == "1") {
        bless(&files);
        return;
    }
    let index = std::fs::read_to_string(golden().join("index.txt")).expect("the index");
    let rows: Vec<Vec<&str>> = index
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| l.split('\t').collect())
        .collect();
    let listed: BTreeSet<String> = rows.iter().map(|r| r[0].to_string()).collect();
    let on_disk: BTreeSet<String> = files.iter().cloned().collect();
    let missing: Vec<_> = on_disk.difference(&listed).collect();
    let gone: Vec<_> = listed.difference(&on_disk).collect();
    assert!(
        missing.is_empty() && gone.is_empty(),
        "the index does not list the .prom files of the repository (not listed: {missing:?}; \
         listed but gone: {gone:?}): `PROM_BLESS=1 cargo test --test golden` writes it again"
    );
    assert!(rows.len() > 150, "only {} files", rows.len());
    let names: Vec<String> = rows.iter().map(|r| r[0].to_string()).collect();
    let runs = run_all(&names);
    let mut failures = vec![];
    for (row, runs) in rows.iter().zip(&runs) {
        let f = row[0];
        for (k, (command, r)) in COMMANDS.iter().zip(runs).enumerate() {
            let [code, stdout, stderr] = [row[1 + 3 * k], row[2 + 3 * k], row[3 + 3 * k]];
            let base = golden().join(format!("{f}.{command}"));
            let mut why = vec![];
            if r.code.to_string() != code {
                why.push(format!("exit code {} (want {code})", r.code));
            }
            if fnv128(&r.stdout) != stdout {
                why.push(match std::fs::read(&base) {
                    Ok(want) => format!("stdout: {}", first_difference(&want, &r.stdout)),
                    Err(_) => "stdout (too long to be kept whole)".to_string(),
                });
            }
            if fnv128(&r.stderr) != stderr {
                let want = std::fs::read(format!("{}.stderr", base.display())).unwrap_or_default();
                why.push(format!("stderr: {}", first_difference(&want, &r.stderr)));
            }
            if !why.is_empty() {
                failures.push(format!("prom {command} {f}: {}", why.join("\n")));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} runs differ from tests/fixtures/golden/:\n\n{}",
        failures.len(),
        2 * rows.len(),
        failures.join("\n\n")
    );
}
