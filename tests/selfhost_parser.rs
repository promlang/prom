//! The prom parser written in prom (`selfhost/parser.prom`) gives exactly the
//! tree of the Rust parser (`src/parser.rs`), compared as JSON values in the
//! `prom ast` format (`spec/ast.md`).
//!
//! The prom parser runs in-process on the interpreter. It never asks the AI:
//! the `Ai` given to the runtime fails the test if it is ever called.

use prom::project::{self, Project};
use prom::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use prom::span::{FileId, SourceFile};
use prom::value::Value;
use prom::{ast_dump, lexer, parser};
use serde_json::Value as Json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Inputs on which the two parsers are known to disagree, by name. Each one
/// is explained in `selfhost/README.md`. The test fails if one of these
/// starts to match (so the entry can be removed) or if anything else stops
/// matching.
const KNOWN_MISMATCHES: &[&str] = &[];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

struct NoAi;

impl Ai for NoAi {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        panic!("the prom parser asked the AI ({})", req.key.step)
    }
}

fn load_parser() -> Project {
    let (p, mut diags) = project::load(&root().join("selfhost/parser.prom"));
    diags.extend(prom::check::check(&p).diagnostics);
    assert!(
        diags.is_empty(),
        "selfhost/parser.prom does not check: {diags:?}"
    );
    p
}

/// The tree of `src` from the Rust parser, as `prom ast` prints it.
fn rust_tree(src: &str) -> Json {
    let file = SourceFile::new(PathBuf::from("sample.prom"), src.to_string());
    let (tokens, _) = lexer::lex(FileId(0), &file.text);
    let (tree, _) = parser::parse(tokens.clone());
    serde_json::from_str(&ast_dump::json(&file, &tokens, &tree)).expect("prom ast gives JSON")
}

/// The tree of `src` from the prom parser.
fn prom_tree(p: &Project, src: &str) -> Result<Json, String> {
    let mut rt = Runtime::new(p, &NoAi);
    let m = p.entry.expect("the parser is the entry module");
    let flow = rt.flow(m, "tree_of").expect("flow tree_of");
    let inputs = HashMap::from([("source".to_string(), Value::text(src))]);
    let out = rt.run(m, flow, inputs).map_err(|h| format!("{h:?}"))?;
    Ok(out.to_json())
}

/// Where two JSON values first differ, as a path like
/// `declarations[0].body[2].value.left`, with both sides.
fn first_difference(want: &Json, got: &Json, path: &str) -> Option<String> {
    let show = |v: &Json| {
        let s = v.to_string();
        if s.chars().count() > 300 {
            format!("{}...", s.chars().take(300).collect::<String>())
        } else {
            s
        }
    };
    match (want, got) {
        (Json::Object(a), Json::Object(b)) => {
            for (k, v) in a {
                let at = format!("{path}.{k}");
                match b.get(k) {
                    Some(w) => {
                        if let Some(d) = first_difference(v, w, &at) {
                            return Some(d);
                        }
                    }
                    None => {
                        return Some(format!("{at}\n    rust: {}\n    prom: (no field)", show(v)));
                    }
                }
            }
            b.keys().find(|k| !a.contains_key(*k)).map(|k| {
                format!(
                    "{path}.{k}\n    rust: (no field)\n    prom: {}",
                    show(&b[k])
                )
            })
        }
        (Json::Array(a), Json::Array(b)) => {
            for (i, (v, w)) in a.iter().zip(b).enumerate() {
                if let Some(d) = first_difference(v, w, &format!("{path}[{i}]")) {
                    return Some(d);
                }
            }
            (a.len() != b.len()).then(|| {
                format!(
                    "{path}: {} items\n    rust: {}\n    prom: {}",
                    a.len().max(b.len()),
                    show(want),
                    show(got)
                )
            })
        }
        _ if want == got => None,
        _ => Some(format!(
            "{path}\n    rust: {}\n    prom: {}",
            show(want),
            show(got)
        )),
    }
}

/// `None` when both parsers agree, otherwise where and how they first differ.
fn compare(p: &Project, src: &str) -> Option<String> {
    let want = rust_tree(src);
    match prom_tree(p, src) {
        Ok(got) => first_difference(&want, &got, "file"),
        Err(e) => Some(format!("the prom parser failed: {e}")),
    }
}

fn prom_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            prom_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "prom") {
            out.push(path);
        }
    }
}

/// Short inputs for the parser's recovery after errors (`spec/ast.md` §6)
/// and other corners that no file in the repository shows.
const INLINE: &[(&str, &str)] = &[
    ("empty file", ""),
    (
        "flow line with no block, then another flow",
        "flow f:\nflow g:\n    finish\nflow h:\n    finish\n",
    ),
    (
        "record with no block, then a flow",
        "ticket has:\nflow g:\n    finish\n",
    ),
    (
        "bad line inside a block",
        "flow f x as text, gives text:\n    set a to 1 +\n    finish with x\n\nflow g:\n    finish\n",
    ),
    (
        "bad else line drops the whole if",
        "flow f:\n    if a:\n        finish\n    else b:\n        finish\n    finish\n",
    ),
    (
        "when groups on different subjects",
        "flow f:\n    when a is x: finish\n    when a.b is y: finish\n    when a.b is z:\n        finish\n    otherwise: finish\n",
    ),
    (
        "when on something that is not a name",
        "flow f:\n    when a + 1 is 2: finish\n    when a + 1 is 3: finish\n    when c is 3: finish\n",
    ),
    (
        "ask on the same line as a colon",
        "flow f:\n    when a is x: ask b, answer is text:\n    finish\n",
    ),
    (
        "ask with no prompt",
        "flow f:\n    ask a, answer is text:\n    finish\n",
    ),
    (
        "run needs parentheses",
        "flow f:\n    if run g with a: x <= 1:\n        finish\n    set r to 1 + run g with a: x\n    set r to run g with a: x <= 1\n    if (run g with a: x) <= l: finish\n",
    ),
    (
        "is one of inside a call",
        "flow f:\n    set r to g(c is one of 1, 2)\n    set r to g((c is one of 1, 2))\n    set r to c is not one of 1, 2 + 3\n",
    ),
    (
        "chained comparisons",
        "flow f:\n    set r to a < b < c\n    set r to a is one of 1 is 2\n    finish\n",
    ),
    (
        "statements outside a flow",
        "set x to 1\nask a, answer is text:\n    hi\nfinish\nflow f:\n    finish\n",
    ),
    (
        "indentation at the top level",
        "    set x to 1\n        y\nflow f:\n    finish\n",
    ),
    (
        "unmatched indentation",
        "flow f:\n        set a to 1\n    set b to 2\n  set c to 3\nflow g:\n    finish\n",
    ),
    (
        "test lines in any order, two expects",
        "test \"t\" for f:\n    expect steps: a\n    x: 1\n    pretend a is b then c\n    expect stop: \"no\"\n    y:\n        k: 1\n",
    ),
    (
        "use paths",
        "use /v/007/refund - policy as p\nuse /a-1\nuse support\n",
    ),
    (
        "numbers",
        "flow f:\n    set a to [0, 007, 1.50, 2.0, 99999999999999999999, 9223372036854775807, 9223372036854775808]\n",
    ),
    (
        "field descriptions",
        "t has:\n    a: text \"one\", optional\n    b: text, optional \"two\"\n    c: list of list of t.u\n    d: one of a, b\n    e: yes/no\n",
    ),
    (
        "add blocks",
        "flow f:\n    add to found:\n        a: 1\n    add token to found:\n        b:\n            c: 2\n    add to found\n    add x to\n",
    ),
    (
        "tables",
        "t has:\n    a: table of list of table of t\nflow f p as table of number, gives table of text:\n    set x to table of t.u\n    set x[k + \"a\"] to y:\n        a: 1\n    set x[1 to 2\n    set x[1] 2\n    set x[run g with a: b] to 1\n    remove k.a + \"b\" from x\n    remove \"a\" from\n    remove \"a\" x\n    remove run g with a: b from x\n    if x has \"a\" and not (x has \"b\") or x has k is yes:\n        finish\n    set r to g(x has \"a\", table of number) + [table of one of a, b]\n    set r to x has\n    set r to table of\n",
    ),
    (
        "table, remove and has as names",
        "table has:\n    remove: table\nflow f table as table and has as text:\n    set remove to table.remove\n    remove\n    remove + 1\n    remove(1)\n    remove.x\n    remove[1]\n    set table to has has has\n    set t to table\n    set t to table.of\n    set u to list of\n",
    ),
];

#[test]
fn the_prom_parser_matches_the_rust_parser() {
    // The parser is recursive; give the interpreter room.
    let run = std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(compare_all)
        .unwrap();
    if let Err(e) = run.join() {
        std::panic::resume_unwind(e);
    }
}

fn compare_all() {
    let parser = load_parser();
    let started = Instant::now();

    let mut cases: Vec<(String, String)> = vec![];
    let mut files = vec![];
    for dir in ["examples", "tests/fixtures", "selfhost"] {
        prom_files(&root().join(dir), &mut files);
    }
    files.sort();
    assert!(files.len() > 30, "found only {} files", files.len());
    for f in &files {
        let name = f.strip_prefix(root()).unwrap().display().to_string();
        cases.push((name, std::fs::read_to_string(f).unwrap()));
    }
    for (name, src) in INLINE {
        cases.push((format!("inline: {name}"), src.to_string()));
    }

    let mut mismatched = vec![];
    let mut reports = vec![];
    for (name, src) in &cases {
        let one = Instant::now();
        let diff = compare(&parser, src);
        eprintln!(
            "{:>7} ms  {:>6} bytes  {name}",
            one.elapsed().as_millis(),
            src.len()
        );
        if let Some(d) = diff {
            mismatched.push(name.clone());
            if !KNOWN_MISMATCHES.contains(&name.as_str()) {
                reports.push(format!("{name}: {d}"));
            }
        }
    }
    eprintln!(
        "{} inputs, {} matched, in {:.1} s",
        cases.len(),
        cases.len() - mismatched.len(),
        started.elapsed().as_secs_f64()
    );

    assert!(
        reports.is_empty(),
        "the prom parser differs from the Rust parser:\n\n{}",
        reports.join("\n\n")
    );
    let fixed: Vec<&&str> = KNOWN_MISMATCHES
        .iter()
        .filter(|k| !mismatched.iter().any(|m| m == **k))
        .collect();
    assert!(
        fixed.is_empty(),
        "these known mismatches match now; remove them from KNOWN_MISMATCHES and selfhost/README.md: {fixed:?}"
    );
}

/// The prom parser is a deterministic program: it has no question to the
/// AI, and it checks cleanly with the project's own settings.
#[test]
fn the_prom_parser_never_asks_the_ai() {
    let text = std::fs::read_to_string(root().join("selfhost/parser.prom")).unwrap();
    let (tokens, diags) = lexer::lex(FileId(0), &text);
    assert!(diags.is_empty(), "{diags:?}");
    assert!(
        !tokens
            .iter()
            .any(|t| prom::tokens::kind(&t.tok) == "prompt"),
        "selfhost/parser.prom has a prompt block"
    );
    load_parser();
}
