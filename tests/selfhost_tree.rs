//! The tree the parser written in prom gives (`selfhost/parser.prom`), read
//! back into the Rust tree (`src/ast_read.rs`), is the tree the Rust parser
//! gave when it was the reference, span for span (each kept as a hash of
//! the tree written with `{:#?}` in `tests/fixtures/golden/trees.txt`,
//! spec/typed.md §6.60): what `prom run`, `prom test` and `prom serve` run.
//!
//! Inputs: every `.prom` file under `examples/`, `tests/fixtures/` and
//! `selfhost/` (the error fixtures and the lexer's broken samples included),
//! and short inline cases for the spans that are not in the `prom ast`
//! format: names, parts of dotted names, the last token of a node, prompts,
//! and records written as blocks. A second test, ignored by default, breaks
//! copies of those files at random (as `tests/selfhost_parser.rs` does), so
//! the trees recovered after syntax errors are compared too
//! (`trees-broken.txt`, for the cases and the seed by default):
//!
//! ```sh
//! PROM_CASES=3000 PROM_SEED=7 cargo test --release --test selfhost_tree -- --ignored --nocapture
//! ```

use prom::selfhost::{self, Session};
use prom::span::{FileId, SourceFile};

mod common;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn every_prom_file(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            every_prom_file(&p, out);
        } else if p.extension().is_some_and(|e| e == "prom") {
            out.push(p);
        }
    }
}

/// Inline cases: odd corners of where things start and end.
const CASES: &[(&str, &str)] = &[
    (
        "record blocks, nested, at the end of a file with no final newline",
        "flow f x as text, gives reply:\n    set r to reply:\n        a: 1\n        b:\n            c: x\n            d:\n                e: \"deep\"\n    finish with reply:\n        a: 2\n        b:\n            c: x",
    ),
    (
        "add blocks with and without a type",
        "flow f:\n    set found to []\n    add to found:\n        kind: \"x\"\n    add token to found:\n        kind: \"y\"\n        inner:\n            z: 1\n    add { a: 1 } to found\n    add billing.ticket { a: 1 } to found\n    finish\n",
    ),
    (
        "tests with blocks",
        "flow f t as ticket, gives reply:\n    finish with reply { a: 1 }\n\ntest \"blocks\" for f:\n    t:\n        a: 1\n        b:\n            c: 2\n    pretend s.x is reply:\n        a: 1\n    pretend y is 1 then 2 then \"three\"\n    expect steps: s.x, y, a.b.c\n    expect result:\n        a: 1\n        b:\n            c: \"d\"\n\ntest \"stop\":\n    expect stop: \"no\"\n    expect result: reply:\n        a: 1\n",
    ),
    (
        "names typed decomposed, escapes and numbers written long",
        "flow chu\u{0309}_\u{0111}e\u{0300} te\u{0302}n as text, gives text:\n    set x to \"a\\\"b\\u{1F600}\\n\" + te\u{0302}n\n    set n to 1_000 + 2_5.0_1\n    finish with x.ho\u{0300}a\n",
    ),
    (
        "ask lines",
        "flow f m as text, gives text:\n    ask topic about m and m.x, answer is one of billing, \"needs reply\", other, using fast, with a.b and c, with d:\n        Classify.\n\n          More.\n\n    ask mood, answer is text, with policy:\n        How?\n    ask empty, answer is text:\n    finish with topic\n",
    ),
    (
        "statements",
        "use /support/refund-policy-2/v2 as rp\nuse /a/007\nknowledge policy from \"docs/policy.md\"\n\nticket has:\n    a: text, optional \"the a\"\n    b: list of table of yes/no \"the b\"\n\nkind is one of:\n    a \"first\", \"b c\"\n    d has:\n        e: text\n\nflow f t as ticket and n, gives text, optional:\n    set p to table of number\n    set p[\"a\"] to 1\n    remove \"a\" from p\n    for each i in t.b:\n        set x to i\n    for each i from 1 to count of t.b:\n        set x to i\n    repeat while n < 3 and not (n is one of 1, 2):\n        set n to n + 1\n    if p has \"a\":\n        finish\n    else if n is not one of 4:\n        stop with \"x\" + n as text\n    else:\n        finish with \"y\"\n    when t.a is \"x\" or y:\n        finish with run g with a: 1, b: [1, -2, n * 3 / 4]\n    when t.a is z:\n        set h to run h\n        hand over to billing.g with a: h\n    otherwise:\n        together:\n            set q to run h\n            set r to t with a: \"b\", b: []\n    set w to node.question { name: \"x\" }\n    finish with t.b[1]\n",
    ),
    (
        "fields, items, comparisons and lists in words",
        "flow f o as order and l as list of text, gives text:\n    set a to name of customer of o\n    set b to item 2 of l + item (count of l) of l\n    if count of lines of o is more than 2 and a is not at most 3:\n        set c to \"x\", \"y\" and \"z\"\n    set d to an empty list\n    ask q about name of o and l, answer is text:\n        Hi.\n    for each x in 1, 2:\n        set e to kind of item x of l\n    finish with text of first of l\n",
    ),
    (
        "carriage returns and a byte order mark",
        "\u{feff}flow f:\r\n    set r to reply:\r\n        a: 1\r\n    ask q, answer is text:\r\n        Hi.\r\n    finish\r\n",
    ),
    (
        "syntax errors inside blocks",
        "flow f:\n    set r to reply:\n        a: 1 2\n            junk\n        b 3\n    finish with reply:\n        a: 1\n        b: )\n",
    ),
];

/// A tree read back as kept in the golden file: written with `{:#?}`, spans
/// and all; or why it could not be read back.
fn shown(tree: Result<prom::ast::File, String>) -> String {
    match tree {
        Ok(t) => format!("{t:#?}"),
        Err(e) => format!("not read back: {e}"),
    }
}

#[test]
fn prom_trees_read_back_are_the_kept_trees() {
    let mut inputs: Vec<(String, String)> = vec![];
    let mut files = vec![];
    for dir in ["examples", "tests/fixtures", "selfhost"] {
        every_prom_file(&root().join(dir), &mut files);
    }
    for f in files {
        let name = f.strip_prefix(root()).unwrap().display().to_string();
        inputs.push((name, std::fs::read_to_string(&f).unwrap()));
    }
    for (name, src) in CASES {
        inputs.push((name.to_string(), src.to_string()));
    }
    let outputs = selfhost::on_large_stack(|| {
        let mut session = Session::new();
        let mut outputs = vec![];
        for (name, src) in &inputs {
            let started = Instant::now();
            let id = FileId(0);
            let file = SourceFile::new(PathBuf::from(name), src.clone());
            let read = session.read(src);
            let errors = read.as_ref().map_or(0, |r| {
                r.to_json()["problems"].as_array().map_or(0, Vec::len)
            });
            let parsed = started.elapsed();
            let started = Instant::now();
            let got = read.and_then(|read| selfhost::tree_of(&file, id, &read));
            let read_back = started.elapsed();
            println!(
                "{name} ({errors} syntax errors; prom parser {:.3} s, read back {:.2} ms)",
                parsed.as_secs_f64(),
                read_back.as_secs_f64() * 1000.0
            );
            outputs.push((name.replace('\\', "/"), shown(got)));
        }
        println!("{} inputs", inputs.len());
        outputs
    });
    let failures = common::golden_hashes("trees.txt", &outputs);
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

// ----- randomly broken inputs (as in tests/selfhost_parser.rs) -----

/// A small deterministic random number generator, so a failing case can be
/// found again from its seed.
fn next(seed: &mut u64) -> usize {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (*seed >> 33) as usize
}

/// `src` broken in one to three places: a line deleted, repeated, copied
/// from elsewhere, indented or dedented, a word replaced by another word of
/// the file, or a character that matters to the parser (a bracket, a quote,
/// a `:`, white space) put in or taken out.
fn broken(src: &str, seed: &mut u64) -> String {
    let words: Vec<&str> = src
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    let mut lines: Vec<String> = src.lines().map(String::from).collect();
    for _ in 0..1 + next(seed) % 3 {
        if lines.is_empty() {
            break;
        }
        let i = next(seed) % lines.len();
        match next(seed) % 8 {
            0 => {
                lines.remove(i);
            }
            1 => lines.insert(i, lines[i].clone()),
            2 => {
                let j = next(seed) % lines.len();
                lines.insert(i, lines[j].clone());
            }
            3 => lines[i] = format!("    {}", lines[i]),
            4 => {
                if let Some(rest) = lines[i].strip_prefix("    ") {
                    lines[i] = rest.to_string();
                }
            }
            5 => {
                let mine: Vec<&str> = lines[i]
                    .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .filter(|w| !w.is_empty())
                    .collect();
                if !mine.is_empty() && !words.is_empty() {
                    let from = mine[next(seed) % mine.len()].to_string();
                    let to = words[next(seed) % words.len()];
                    lines[i] = lines[i].replacen(&from, to, 1);
                }
            }
            6 => {
                let chars: Vec<char> = lines[i].chars().collect();
                let at = next(seed) % (chars.len() + 1);
                let put = [
                    "(",
                    ")",
                    "[",
                    "]",
                    "{",
                    "}",
                    "\"",
                    ":",
                    ",",
                    " ",
                    "\r",
                    "\\",
                    "_",
                    "\t",
                    "!",
                    "@",
                    "#",
                    "\u{a0}",
                    "\\u{",
                    "\\q",
                    "99999999999999999999",
                    "-",
                ];
                let c = put[next(seed) % put.len()];
                let mut line: String = chars[..at].iter().collect();
                line.push_str(c);
                line.extend(&chars[at..]);
                lines[i] = line;
            }
            _ => {
                let mut chars: Vec<char> = lines[i].chars().collect();
                if !chars.is_empty() {
                    chars.remove(next(seed) % chars.len());
                    lines[i] = chars.into_iter().collect();
                }
            }
        }
    }
    lines.join("\n") + "\n"
}

#[test]
#[ignore]
fn prom_trees_read_back_are_the_kept_trees_on_broken_inputs() {
    let setting = |name: &str, default: u64| {
        std::env::var(name)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(default)
    };
    let cases = setting("PROM_CASES", 300) as usize;
    let mut seed = setting("PROM_SEED", 7);
    let mut files = vec![];
    for dir in ["examples", "tests/fixtures", "selfhost"] {
        every_prom_file(&root().join(dir), &mut files);
    }
    files.retain(|f| !f.ends_with("selfhost/parser.prom"));
    let kept = cases == 300 && seed == 7;
    let outputs = selfhost::on_large_stack(|| {
        let mut session = Session::new();
        let mut outputs = vec![];
        for k in 0..cases {
            let f = &files[next(&mut seed) % files.len()];
            let src = broken(&std::fs::read_to_string(f).unwrap(), &mut seed);
            let id = FileId(0);
            let file = SourceFile::new(PathBuf::from("broken.prom"), src.clone());
            let got = session
                .read(&src)
                .and_then(|read| selfhost::tree_of(&file, id, &read));
            let from = f.strip_prefix(root()).unwrap().display().to_string();
            outputs.push((
                format!("case {k}, from {}", from.replace('\\', "/")),
                shown(got),
            ));
        }
        outputs
    });
    let failures = match kept {
        true => common::golden_hashes("trees-broken.txt", &outputs),
        false => vec![],
    };
    eprintln!("{cases} broken inputs, {} differ", failures.len());
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}
