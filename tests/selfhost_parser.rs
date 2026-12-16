//! The prom parser written in prom (`selfhost/parser.prom`) gives exactly the
//! tree of the Rust parser (`src/parser.rs`), compared as JSON values in the
//! `prom ast` format (`spec/ast.md`), and the same syntax errors: those of
//! the lexer and the parser, each with its code, message, label, notes and
//! range (`spec/diagnostics.md` §2.1).
//!
//! The prom parser runs in-process on the interpreter. It never asks the AI:
//! the `Ai` given to the runtime fails the test if it is ever called.

use prom::diag::Diagnostic;
use prom::project::{self, Project};
use prom::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use prom::span::{FileId, SourceFile};
use prom::value::Value;
use prom::{ast_dump, lexer, parser};
use serde_json::Value as Json;
use std::collections::{BTreeMap, HashMap};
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

/// The tree of `src` from the Rust parser, as `prom ast` prints it, and the
/// syntax errors of the Rust lexer and parser (see [`problem_lines`]).
fn rust_tree(src: &str) -> (Json, Vec<String>) {
    let file = SourceFile::new(PathBuf::from("sample.prom"), src.to_string());
    let (tokens, mut diags) = lexer::lex(FileId(0), &file.text);
    let (tree, mut pd) = parser::parse(tokens.clone());
    diags.append(&mut pd);
    let tree =
        serde_json::from_str(&ast_dump::json(&file, &tokens, &tree)).expect("prom ast gives JSON");
    (tree, rust_problems(&file, &diags))
}

/// Syntax errors from Rust, one line each, sorted.
fn rust_problems(file: &SourceFile, diags: &[Diagnostic]) -> Vec<String> {
    let mut out: Vec<String> = diags
        .iter()
        .map(|d| {
            let (line, col) = file.line_col(d.span.start as usize);
            let (end_line, end_col) = file.line_col(d.span.end as usize);
            serde_json::json!({
                "code": d.code,
                "line": line,
                "col": col,
                "end_line": end_line,
                "end_col": end_col,
                "message": d.message,
                "label": d.label,
                "notes": d.notes,
            })
            .to_string()
        })
        .collect();
    out.sort();
    out
}

/// Syntax errors from prom (`lexer.problem` records), one line each, in
/// the same format, sorted.
fn problem_lines(problems: &Json) -> Vec<String> {
    let mut out: Vec<String> = problems
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            serde_json::json!({
                "code": p["code"],
                "line": p["line"],
                "col": p["col"],
                "end_line": p["end_line"],
                "end_col": p["end_col"],
                "message": p["message"],
                "label": p["label"],
                "notes": p["notes"],
            })
            .to_string()
        })
        .collect();
    out.sort();
    out
}

/// The tree of `src` from the prom parser, and its syntax errors.
fn prom_tree(p: &Project, src: &str) -> Result<(Json, Vec<String>), String> {
    let mut rt = Runtime::new(p, &NoAi);
    let m = p.entry.expect("the parser is the entry module");
    let flow = rt.flow(m, "read_of").expect("flow read_of");
    let inputs = HashMap::from([("source".to_string(), Value::text(src))]);
    let out = rt.run(m, flow, inputs).map_err(|h| format!("{h:?}"))?;
    let out = out.to_json();
    Ok((out["tree"].clone(), problem_lines(&out["problems"])))
}

/// What differs between two lists of syntax errors.
fn problem_difference(want: &[String], got: &[String]) -> Option<String> {
    if want == got {
        return None;
    }
    let mut out = vec![];
    for w in want {
        if want.iter().filter(|x| *x == w).count() > got.iter().filter(|x| *x == w).count() {
            out.push(format!("    missing: {w}"));
        }
    }
    for g in got {
        if got.iter().filter(|x| *x == g).count() > want.iter().filter(|x| *x == g).count() {
            out.push(format!("    extra:   {g}"));
        }
    }
    out.dedup();
    Some(format!("syntax errors differ:\n{}", out.join("\n")))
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

/// `None` when both parsers agree, otherwise where and how they first
/// differ. Counts the syntax errors compared, by code.
fn compare_counting(p: &Project, src: &str, codes: &mut BTreeMap<String, usize>) -> Option<String> {
    let (want, want_problems) = rust_tree(src);
    for w in &want_problems {
        let code: Json = serde_json::from_str(w).unwrap();
        *codes
            .entry(code["code"].as_str().unwrap_or("").to_string())
            .or_insert(0) += 1;
    }
    match prom_tree(p, src) {
        Ok((got, got_problems)) => first_difference(&want, &got, "file")
            .or_else(|| problem_difference(&want_problems, &got_problems)),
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
    // Syntax errors (E0100 to E0118): code, message, label, notes and range.
    (
        "errors: what was expected, and what was found",
        "flow f x as, gives:\n    set 1 to 2\n    set x 2\n    for each n of y:\n        finish\n    ask a b:\n        hi\n    ask a, answer is text, using:\n        hi\n    ask a, answer is text, nope:\n        hi\n    finish with (1\n    finish with [1, 2\n    finish with f(1\n    finish with { a 1 }\n    finish with x.\n    finish with x[1\n    remove x to y\n    stop x\n    hand over g\n    repeat x:\n        finish\n    1 2\n",
    ),
    (
        "errors: declarations",
        "use support\nuse /a/-b\nuse /a-\nuse /a as\nknowledge k\nknowledge k from x\ntest x:\n    finish\ntest \"t\" for:\n    x: 1\ntest \"t\":\n    set x to 1\n    expect nothing\n    expect steps a\nt has\nt is one of\nc is one of:\n    a b\n42\n\"text\"\n",
    ),
    (
        "errors: keywords and reserved words",
        "flow set:\n    finish\nflow f:\n    set if to 1\n    set x to wait\n    ensure x\n    finish with break\nbreak\nset x to 1\nask a:\n    hi\nwhen x is a:\n    finish\nif x:\n    finish\nfinish\nstop with 1\n",
    ),
    (
        "errors: lines out of place",
        "flow f:\n    otherwise:\n        finish\n    else:\n        finish\n    test \"t\":\n        x: 1\n    pretend a is b\n    expect steps: a\n    flow g:\n        finish\n    if x: ask a, answer is text:\n        hi\n    when x is a: ask b, answer is text:\n        hi\n    finish\n",
    ),
    (
        "errors: indentation",
        "    flow f:\n        finish\nflow g:\n    finish\n  flow h:\n      finish\n",
    ),
    (
        "errors: an ask with no prompt",
        "flow f:\n    ask a, answer is text:\n    ask b, answer is text:\n\n    ask c, answer is text:\n        \n    finish\n",
    ),
    (
        "errors: an ask with no prompt at the end of the file",
        "flow f:\n    ask a, answer is text:",
    ),
    (
        "errors: two expect lines",
        "test \"t\" for f:\n    expect steps: a\n    expect stop: \"x\"\n    expect result: 1\n    expect result: 2\n    expect steps: b\n",
    ),
    (
        "errors: chained comparisons",
        "flow f:\n    if a < b < c:\n        finish\n    if a has b is c:\n        finish\n    if a is one of 1, 2 is c:\n        finish\n    if a is not b == c:\n        finish\n",
    ),
    (
        "errors: one of",
        "t has:\n    a: one of x, y\nflow f x as one of a, b:\n    finish\n",
    ),
    (
        "errors: when on a value that is not a name",
        "flow f:\n    when x + 1 is 2:\n        finish\n    when count(x) is 2:\n        finish\n    when count(x) is 3:\n        finish\n    when \"a\" is b:\n        finish\n",
    ),
    (
        "errors: run with arguments and copies in parentheses",
        "flow f:\n    if run g with a: x <= 1:\n        finish\n    set r to 1 + run g.h with a: x, b: [1]\n    set r to [run g with a: \"x\"]\n    set r to 1 + w.x with a: 1\n    set r to [f(x) with a: 1]\n    set r to [(x) with a: 1]\n    finish\n",
    ),
    ("errors: what is found at the end", "flow f:\n    set x to"),
    ("errors: a flow line at the end of the file", "flow f:"),
    (
        "errors: found an indented block, the end of a block, a prompt",
        "flow f:\n    set x to (\n        1\n    )\n    finish with\n        1\nt has:\n    a:\nflow g:\n    ask a, answer is text, with:\n        hi\n",
    ),
    (
        "errors: a bad line before the block of a flow",
        "flow f:\n@\n    finish\nflow g:\n\n    finish\n",
    ),
    (
        "errors: a bad line before blocks that match no indentation",
        "set x\n    a\n  b\n    c\nflow g:\n    finish\n",
    ),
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
        "phrases for built-ins",
        "flow f:\n    set a to count of l + 1\n    set b to sum of amount in order.lines\n    set c to t trimmed split by \" \" joined with \", \"\n    set d to characters 2 to length of t - 1 of t\n    set e to items (i + 1) to count of l of l\n    set g to n div 2 + n mod 3 * -k div (2)\n    set h to \"n = \" + n as text + x as number + y as integer\n    set i to l sorted by name\n    set j to (l sorted)[1] + first of l + last of keys of t\n    set k to t[\"a\"] otherwise u otherwise 0\n    set m to read file \"a.txt\" + read file p lowercased uppercased normalized decomposed\n    set o to character of 65 + lines of t + characters of t\n    if t starts with \"x\" and not t ends with y + z or t contains \"y\":\n        finish\n    if c is a letter or c is not a digit or c is a mark and c is not a mark:\n        finish\n    set p to (first of l).name + count of (a + b)\n    set q to not x otherwise no\n",
    ),
    (
        "phrase words as names",
        "flow f:\n    set items to [1]\n    set characters to items\n    set count to items - 1 + items[1] + characters(x) + items(2)\n    set read to file\n    set a to x is a\n    set b to x is a letter\n    set c to sorted + trimmed\n    set d to count + first + last\n    set e to items to\n    set f to read file to\n    set g to x as y\n    set h to x split y\n    set i to x joined y\n    set j to x starts y\n",
    ),
    (
        "errors: phrases",
        "flow f:\n    set a to sum of 1 in x\n    set b to sum of x on y\n    set c to characters 1 of t\n    set d to characters 1 to 2 t\n    set e to x sorted by 1\n    set g to x split by\n    set h to count of\n    set i to a starts with b is c\n    set j to x is a letter is y\n    set k to x is not a mark < 2\n    set m to a contains\n    set n to x otherwise\n    set o to items 1 to of l\n    set p to read file\n",
    ),
    (
        "old calls of built-ins",
        "flow f:\n    set a to count(x) + value_or(a, b) + shout(x) + part(t, 1)\n    set b to count(first(l))\n    set c to x.count(1)\n    set d to (count)(x)\n",
    ),
    (
        "run inside a value",
        "flow f:\n    set x to (run g)\n    set x to run g + 1\n    set x to run g.h with a: 1, b: 2\n    if (run g) and x:\n        finish\n    if run g with a: 1:\n        finish\n    finish with [run g]\n    set y to count of run g\n    set z to (run g with a: 1).b\n    add run g with a: 1 to l\n    for each i in run g:\n        finish\n    stop with run g\n    run g with a: (run h)\n",
    ),
    (
        "fields, items and lists in words",
        "flow f:\n    set a to name of customer of order + count of lines of t\n    set b to item 2 of l + item n - 1 of items of x + item (pos of p) of toks of p\n    set c to characters 1 to count of x of t + characters (a of r) to b of text of r\n    set d to kind of item i of tokens + item \"k\" of prices + item 1.5 of l\n    set e to \"red\", \"green\" and \"blue\"\n    set g to 1, -2, not x, (a and b)\n    set h to an empty list\n    set i to [an empty list, a, (x is one of 1, 2)]\n    set j to x is one of 1, 2\n    set k to total of (first of orders) + name of x.y + n of t as text\n    set m to sum of amount in lines of invoice\n    ask q about vendor of invoice and t, answer is text:\n        hi\n    when kind of t is a: finish\n    when kind of t is b: finish\n    otherwise: finish\n    for each c in \"a\", \"b\":\n        finish\n    finish with x, y and z\ntest \"t\":\n    tags: \"a\", \"b\"\n    r:\n        k: 1, 2\n    expect result: 1, 2\n",
    ),
    (
        "comparisons in words",
        "flow f:\n    if a is more than b and a is less than c or a is at least 1 + d and count of l is at most 3:\n        finish\n    set x to a is not more than b\n    set y to x is more\n    set z to x is at\n    set w to a is at most b is c\n    set v to a is not at least b == c\n    set u to a is more than\n",
    ),
    (
        "item, empty and of as names",
        "flow f:\n    add item to l\n    set item to item - 1 + item[1]\n    set x to item(l, 1)\n    set y to table of number\n    set an to empty\n    set z to an empty\n    set t to x of\n    set u to item of x\n    set v to an empty list of\n    set w to steps of w + gives of d + list of s + one of x + run of y\n    set w to with of x\n",
    ),
    (
        "errors: lists and items in words",
        "flow f:\n    set a to 1, 2 or 3\n    set b to 1, 2 and 3 and 4\n    add 1, 2 to l\n    stop with 1, 2\n    set c to item 1 l\n    set d to (1, 2)\n    set e to run g, 1\n    set f to 1,\n    set g to a and b, c\n    set h to item (1) to\n    set i to x, run g\n",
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
    let mut codes = BTreeMap::new();
    for (name, src) in &cases {
        let one = Instant::now();
        let diff = compare_counting(&parser, src, &mut codes);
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
    let counted: Vec<String> = codes.iter().map(|(c, n)| format!("{c} {n}")).collect();
    eprintln!("syntax errors compared, by code: {}", counted.join(", "));
    // Every code of the lexer and the parser is compared at least once.
    for code in [
        "E0001", "E0003", "E0004", "E0005", "E0006", "E0007", "E0100", "E0102", "E0103", "E0104",
        "E0107", "E0108", "E0109", "E0110", "E0112", "E0113", "E0114", "E0115", "E0116", "E0117",
        "E0118", "W0120",
    ] {
        assert!(codes.contains_key(code), "no input has {code}");
    }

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
    let mut codes = BTreeMap::new();
    for k in 0..cases {
        let f = &files[next(&mut seed) % files.len()];
        let src = broken(&std::fs::read_to_string(f).unwrap(), &mut seed);
        if let Err(d) = nested(&rust_tree(&src).0, None) {
            failures.push(format!("case {k}: {d}\n--- input ---\n{src}"));
        }
        if let Some(d) = compare_counting(&parser, &src, &mut codes) {
            failures.push(format!(
                "case {k}, from {}:\n{d}\n--- input ---\n{src}",
                f.strip_prefix(root()).unwrap().display()
            ));
        }
    }
    let counted: Vec<String> = codes.iter().map(|(c, n)| format!("{c} {n}")).collect();
    eprintln!("syntax errors compared, by code: {}", counted.join(", "));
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
