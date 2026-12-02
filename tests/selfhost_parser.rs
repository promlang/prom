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
        "quoted answers, optional result, expect result",
        "m is one of:\n    \"a b\" \"desc\", c\nflow f x as text, gives text, optional:\n    ask k, answer is one of \"a b\", c, \"d\", with doc:\n        P\n    finish\ntest \"t\":\n    x: \"a\"\n    expect result: { a: 1 }\n    expect result:\n        a: 1\n    expect steps: k\n    expect result\n",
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
        "where tokens end: names, numbers and texts written longer than their text",
        "flow f:\n    set chu\u{309}_\u{111}e\u{300} to 1_000 + 2_5.0_1 + 1_\n    set b to \"a\\\"b\\\\c\\u{e9}\" + \"\u{e9}\"\n    set c to {k: (1), j: [x, (y)]}\n    finish with (c)\n",
    ),
    (
        "where blocks end: prompts, blank lines, comments, a block at the end of the file",
        "flow f:\n    ask a, answer is text:\n\n        Hi\n          there  \n\n    # a comment\n    if a:\n        finish with r:\n            k: (1)\n\n    else:\n        when a is b: set x to (1)\n        otherwise:\n            together:\n                set y to 2\n\n\n# the end",
    ),
    (
        "where blocks end: carriage returns and a byte order mark",
        "\u{feff}flow f:\r\n    ask a, answer is text:\r\n        Hi\r\n\r\n    finish\r\n",
    ),
    (
        "where blocks end: a prompt of white space, a prompt at the end of the file",
        "flow f:\n    ask a, answer is text:\n        \u{a0}\n    ask b, answer is text:\n        last",
    ),
    (
        "where blocks end: bad lines at the end of a block",
        "flow f:\n    if a:\n        finish\n        set x to\n    for each i in x:\n        when a is b: ask c, answer is text:\n            hi\n    finish with r:\n        k: 1\n        k k\n",
    ),
    (
        "table, remove and has as names",
        "table has:\n    remove: table\nflow f table as table and has as text:\n    set remove to table.remove\n    remove\n    remove + 1\n    remove(1)\n    remove.x\n    remove[1]\n    set table to has has has\n    set t to table\n    set t to table.of\n    set u to list of\n",
    ),
    (
        "options with fields, and bad ones",
        "s is one of:\n    a has:\n        x: text\n        y: list of s, optional \"why\"\n    b, c\n    \"d e\" \"desc\" has:\n        z: integer\n    f has:\n    g has: x\n        h: text\n    k has:\n        bad\n        m: text\n    n\n",
    ),
    (
        "records of a type on one line",
        "flow f:\n    set a to s.a { x: 1, y: [b.c {}] }\n    set b to reply { m: \"x\" }.m\n    set c to (s.a) { x: 1 }\n    set d to f(x) { y: 1 }\n    set e to s.a { x: 1 } { y: 2 }\n    add s.b { } to list\n    finish with s.a {\n",
    ),
    (
        "copies of records with `with`",
        "flow f:\n    set w to w with a: 1, b: c + 1\n    set w to (w with a: 1).b\n    finish with w.x with a: run g with b: 1\n    set y to -w with a: 1\n    set y to 1 + w with a: 1\n    if w with a: 1:\n        finish\n    set z to [(w with a: [1, 2]), w with a: 1]\n    stop with w with a: \"x\"\n    w with a: 1\n    add w with a: 1 to list\n    set q to w with\n    set q to w with a\n    set q to w with a:\n    set q to w with a: 1,\n    set q to run g with x: w with a: 1\n    pretend x is w with a: 1\n",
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

// ----- randomly broken inputs -----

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
                    '(', ')', '[', ']', '{', '}', '"', ':', ',', ' ', '\r', '\\', '_',
                ];
                let c = put[next(seed) % put.len()];
                let mut line: String = chars[..at].iter().collect();
                line.push(c);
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

/// Where a node starts and ends, as (line, column) pairs.
type Range = ((u64, u64), (u64, u64));

/// Every node ends at or after its start, inside the node that holds it
/// (`spec/ast.md` §2.2).
fn nested(v: &Json, parent: Option<Range>) -> Result<(), String> {
    match v {
        Json::Object(o) => {
            let n = |k: &str| o[k].as_u64().unwrap();
            let (start, end) = ((n("line"), n("col")), (n("end_line"), n("end_col")));
            let kind = &o["kind"];
            if start > end {
                return Err(format!("{kind} {start:?}..{end:?} ends before it starts"));
            }
            if let Some((p_start, p_end)) = parent
                && !(p_start <= start && end <= p_end)
            {
                return Err(format!(
                    "{kind} {start:?}..{end:?} is not inside {p_start:?}..{p_end:?}"
                ));
            }
            o.values().try_for_each(|c| nested(c, Some((start, end))))
        }
        Json::Array(items) => items.iter().try_for_each(|i| nested(i, parent)),
        _ => Ok(()),
    }
}

/// Randomly broken copies of the repository's files, compared the same way.
/// Slow, so not run by default:
///
/// ```sh
/// PROM_CASES=3000 PROM_SEED=7 cargo test --release --test selfhost_parser -- --ignored --nocapture
/// ```
#[test]
#[ignore]
fn the_prom_parser_matches_on_broken_inputs() {
    let run = std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(compare_broken)
        .unwrap();
    if let Err(e) = run.join() {
        std::panic::resume_unwind(e);
    }
}

fn compare_broken() {
    let parser = load_parser();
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
        prom_files(&root().join(dir), &mut files);
    }
    files.sort();
    // The parser itself is large and slow to parse; its pieces are in the
    // other files already.
    files.retain(|f| !f.ends_with("selfhost/parser.prom"));
    let mut failures = vec![];
    for k in 0..cases {
        let f = &files[next(&mut seed) % files.len()];
        let src = broken(&std::fs::read_to_string(f).unwrap(), &mut seed);
        if let Err(d) = nested(&rust_tree(&src), None) {
            failures.push(format!("case {k}: {d}\n--- input ---\n{src}"));
        }
        if let Some(d) = compare(&parser, &src) {
            failures.push(format!(
                "case {k}, from {}:\n{d}\n--- input ---\n{src}",
                f.strip_prefix(root()).unwrap().display()
            ));
        }
    }
    eprintln!("{cases} broken inputs, {} differ", failures.len());
    assert!(
        failures.is_empty(),
        "the prom parser differs from the Rust parser:\n\n{}",
        failures.join("\n\n")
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
