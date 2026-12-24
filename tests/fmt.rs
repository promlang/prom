//! `prom fmt` reads with the front end written in prom (spec/typed.md
//! §6.61): its lexer's tokens, its parser's trees (read leniently where a
//! `run` is inside a larger value, `parser.lenient_read_of`) and its
//! checker's types. These tests say it rewrites every `.prom` file of the
//! repository, and programs in the forms prom 0.16 retired, exactly as the
//! Rust front end does (`prom fmt --rust-frontend`, the output `prom fmt`
//! had before): on stdin, file by file, and folder by folder.

use prom::fmt::{Front, Outcome, format_target, format_text, format_text_typed};
use std::path::{Path, PathBuf};

mod common;
use common::TempDir;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The folders of the repository that hold `.prom` files.
const FOLDERS: [&str; 5] = ["bench", "editors", "examples", "selfhost", "tests/fixtures"];

/// Every `.prom` file under `dir`, in order.
fn prom_files(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if path.is_dir() {
                if name != "node_modules" && name != ".prom-cache" {
                    walk(&path, out);
                }
            } else if path.extension().is_some_and(|e| e == "prom") {
                out.push(path);
            }
        }
    }
    let mut out = vec![];
    walk(dir, &mut out);
    out.sort();
    out
}

/// A copy of `from` (its files, not `.prom-cache` or `node_modules`) at
/// `to`.
fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let name = entry.file_name();
        if name == ".prom-cache" || name == "node_modules" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            copy(&path, &to.join(&name));
        } else {
            std::fs::copy(&path, to.join(&name)).unwrap();
        }
    }
}

/// What `format_target` gave, as text to compare.
fn shown(outcome: Result<Outcome, String>) -> String {
    match outcome {
        Ok(o) => {
            let mut s = String::new();
            for (path, text) in &o.changed {
                s.push_str(&format!("changed {}\n{text}\n", path.display()));
            }
            for l in &o.left {
                s.push_str(&format!("left {l}\n"));
            }
            s
        }
        Err(e) => format!("error {e}\n"),
    }
}

/// Programs in the forms prom 0.16 retired, each with what `prom fmt`
/// leaves for a person: a `run` inside a value (after `and` and `or`, in
/// `repeat while`, nested, in a one-line body, in `else if`, on the right
/// of `otherwise`, in `together`), calls of built-ins, symbols, `part` and
/// `l[i]` on a list and on text, and a file with syntax errors.
const OLD: [&str; 6] = [
    "flow main words as list of text, gives text:\n    # the first word, or nothing\n    if count(words) > 0 and (run size with w: first(words)) > 2:\n        finish with text_of(count(words))\n    finish with value_or(\"\", \"x\")\n\nflow size w as text, gives integer:\n    finish with length(w)\n",
    "flow f x as integer, gives integer:\n    set ok to x > 1 or (run g with n: x) > 2\n    repeat while (run g with n: x) < 3:\n        set x to x + 1\n    if x > 9:\n        set x to 1\n    else if (run g with n: x) > 4:\n        set x to 2\n    set y to x otherwise (run g with n: 1)\n    finish with 1 + (run g with n: (run g with n: x))\n\nflow g n as integer, gives integer:\n    finish with n\n",
    "flow f c as text, gives integer:\n    set d to 0\n    when c is \"(\": set d to d + (run g)\n    otherwise: set d to 1\n    together:\n        set a to (run g) + 1\n        set b to 2\n    finish with d\n\nflow g, gives integer:\n    finish with 1\n",
    "flow main words as list of text, gives text:\n    set some to part(words, 1, 2)\n    set w to words[1]\n    set t to part(w, 1, 2)\n    set n to [1, 2, 3]\n    if n[1] >= 2 and t != \"\":\n        finish with t + some[2]\n    finish with join(split(trim(w), \",\"), \" \")\n\ntest \"t\":\n    words: [\"a\", \"b\"]\n    expect result: \"a\"\n",
    "record point has:\n    x: integer\n    y: integer\n\nflow f p as point and l as list of point, gives integer:\n    set a to p.x + first(l).y\n    set t to {}\n    finish with a + max(p.x, (run g with q: p))\n\nflow g q as point, gives integer:\n    finish with q.y\n",
    "flow f x as integer, gives integer:\n    set y to (run g with n: x\n    finish with y +\n",
];

/// `prom fmt -` (and pass 2 alone, without types) gives the same text and
/// says the same with each front end, on every `.prom` file of the
/// repository and on the old programs.
#[test]
fn every_text_is_formatted_the_same_with_each_front_end() {
    let mut texts: Vec<(String, String)> = OLD
        .iter()
        .enumerate()
        .map(|(i, t)| (format!("old program {i}"), t.to_string()))
        .collect();
    for dir in FOLDERS {
        for f in prom_files(&root().join(dir)) {
            let text = std::fs::read_to_string(&f).unwrap();
            texts.push((f.display().to_string(), text));
        }
    }
    let mut differ = vec![];
    let mut rewritten = 0;
    for (name, text) in &texts {
        let prom = format_text_typed(text, Front::Prom);
        if prom != format_text_typed(text, Front::Rust) {
            differ.push(format!("{name} (typed)"));
        }
        if format_text(text, Front::Prom) != format_text(text, Front::Rust) {
            differ.push(format!("{name} (without types)"));
        }
        rewritten += usize::from(prom.0 != *text);
    }
    assert!(differ.is_empty(), "differ: {differ:#?}");
    // The old programs are rewritten; so are some files of the repository
    // (old forms kept on purpose in fixtures).
    assert!(rewritten > OLD.len(), "{rewritten} rewritten");
}

/// `format_target` on each folder of the repository (a copy) and on each
/// file of all but `tests/fixtures` gives the same with each front end: the same
/// files changed, to the same text, and the same left for a person.
#[test]
fn every_folder_and_file_is_formatted_the_same_with_each_front_end() {
    let dir = TempDir::new("prom-fmt-fronts");
    for f in FOLDERS {
        copy(&root().join(f), &dir.join(f));
    }
    // The old programs as a project of their own, each file seeing the
    // others' types.
    let old = dir.join("old");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("prom.toml"), "[project]\nname = \"old\"\n").unwrap();
    for (i, t) in OLD.iter().enumerate() {
        std::fs::write(old.join(format!("old_{i}.prom")), t).unwrap();
    }
    let mut targets: Vec<PathBuf> = FOLDERS.iter().map(|f| dir.join(f)).collect();
    targets.push(old.clone());
    // Each file of the other folders, alone (a file of `tests/fixtures`
    // without `prom.toml` brings its whole folder into its project, over a
    // hundred files: those are formatted folder by folder above).
    for f in ["bench", "editors", "examples", "selfhost", "old"] {
        targets.extend(prom_files(&dir.join(f)));
    }
    let mut differ = vec![];
    for t in &targets {
        let prom = shown(format_target(t, Front::Prom));
        let rust = shown(format_target(t, Front::Rust));
        if prom != rust {
            differ.push(format!(
                "{}:\n--- prom\n{prom}\n--- rust\n{rust}",
                t.display()
            ));
        }
    }
    assert!(differ.is_empty(), "{}", differ.join("\n"));
}

/// What `prom fmt` reads of a text with the front end written in prom
/// (`selfhost::fmt_read`: tokens, tree, errors), strictly and leniently, is
/// what the Rust lexer and parser read (`parser::parse`, `parse_lenient`),
/// span for span, on every `.prom` file of the repository and on the old
/// programs.
#[test]
fn the_prom_front_end_reads_what_fmt_takes_as_the_rust_one_did() {
    use prom::span::FileId;
    let mut texts: Vec<(String, String)> = OLD
        .iter()
        .enumerate()
        .map(|(i, t)| (format!("old program {i}"), t.to_string()))
        .collect();
    for dir in FOLDERS {
        for f in prom_files(&root().join(dir)) {
            let text = std::fs::read_to_string(&f).unwrap();
            texts.push((f.display().to_string(), text));
        }
    }
    let id = FileId(3);
    let mut differ = vec![];
    let mut lenient_differs = 0;
    for (name, text) in &texts {
        for lenient in [false, true] {
            let (tokens, tree, diags) = prom::selfhost::fmt_read(id, text, lenient);
            let (want_tokens, mut want_diags) = prom::lexer::lex(id, text);
            let (want_tree, more) = match lenient {
                true => prom::parser::parse_lenient(want_tokens.clone()),
                false => prom::parser::parse(want_tokens.clone()),
            };
            want_diags.extend(more);
            if format!("{tokens:?}") != format!("{want_tokens:?}") {
                differ.push(format!("{name} (lenient: {lenient}): tokens"));
            }
            if let Some(d) = prom::selfhost::tree_differences(id, &want_tree, &tree) {
                differ.push(format!("{name} (lenient: {lenient}): tree\n{d}"));
            }
            let shown = |ds: &[prom::diag::Diagnostic]| {
                let mut v: Vec<String> = ds.iter().map(|d| format!("{d:?}")).collect();
                v.sort();
                v
            };
            if shown(&diags) != shown(&want_diags) {
                differ.push(format!(
                    "{name} (lenient: {lenient}): errors\n{:#?}\n{:#?}",
                    shown(&want_diags),
                    shown(&diags)
                ));
            }
            if lenient {
                let strict = prom::selfhost::fmt_read(id, text, false);
                lenient_differs += usize::from(format!("{:?}", strict.1) != format!("{tree:?}"));
            }
        }
    }
    assert!(differ.is_empty(), "{}", differ.join("\n\n"));
    // The old programs with a `run` inside a value read differently
    // leniently.
    assert!(lenient_differs >= 3, "{lenient_differs}");
}
