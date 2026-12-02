//! The prom lexer written in prom (`selfhost/lexer.prom`) gives exactly the
//! tokens of the Rust lexer (`src/lexer.rs`), compared token by token in the
//! `prom tokens` format (`spec/tokens.md`), and the same errors (E0001 to
//! E0007), each with its code, message, label, notes and range.
//!
//! The prom lexer runs in-process on the interpreter. It never asks the AI:
//! the `Ai` given to the runtime fails the test if it is ever called.

use prom::lexer;
use prom::project::{self, Project};
use prom::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use prom::span::{FileId, SourceFile};
use prom::tokens::json_line;
use prom::value::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Inputs on which the two lexers are known to disagree, by name. Each one is
/// explained in `selfhost/README.md`. The test fails if one of these starts to
/// match (so the entry can be removed) or if anything else stops matching.
const KNOWN_MISMATCHES: &[&str] = &[];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

struct NoAi;

impl Ai for NoAi {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        panic!("the prom lexer asked the AI ({})", req.key.step)
    }
}

fn load_lexer() -> Project {
    let (p, mut diags) = project::load(&root().join("selfhost/lexer.prom"));
    diags.extend(prom::check::check(&p).diagnostics);
    assert!(
        diags.is_empty(),
        "selfhost/lexer.prom does not check: {diags:?}"
    );
    p
}

/// The tokens of `src` from the Rust lexer, one `prom tokens` line each,
/// and its errors, one line each, sorted.
fn rust_tokens(src: &str) -> (Vec<String>, Vec<String>) {
    let file = SourceFile::new(PathBuf::from("sample.prom"), src.to_string());
    let (tokens, diags) = lexer::lex(FileId(0), &file.text);
    let mut problems: Vec<String> = diags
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
    problems.sort();
    (
        tokens.iter().map(|t| json_line(&file, t)).collect(),
        problems,
    )
}

/// The tokens and the errors of `src` from the prom lexer, in the same
/// format.
fn prom_tokens(p: &Project, src: &str) -> Result<(Vec<String>, Vec<String>), String> {
    let mut rt = Runtime::new(p, &NoAi);
    let m = p.entry.expect("the lexer is the entry module");
    let flow = rt.flow(m, "lexed_of").expect("flow lexed_of");
    let inputs = HashMap::from([("source".to_string(), Value::text(src))]);
    let out = rt.run(m, flow, inputs).map_err(|h| format!("{h:?}"))?;
    let Value::Record(r) = &out else {
        return Err(format!("not a record: {out}"));
    };
    let Some(Value::List(items)) = r.get("tokens") else {
        return Err(format!("no list of tokens: {out}"));
    };
    let tokens = items.iter().map(token_line).collect::<Result<_, _>>()?;
    let mut problems: Vec<String> = r
        .get("problems")
        .map(Value::to_json)
        .unwrap_or_default()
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
    problems.sort();
    Ok((tokens, problems))
}

/// One token record as a `prom tokens` line: keys in the fixed order, `text`
/// escaped the way `src/tokens.rs` escapes it.
fn token_line(v: &Value) -> Result<String, String> {
    let Value::Record(r) = v else {
        return Err(format!("not a token record: {v}"));
    };
    let text = |k: &str| match r.get(k) {
        Some(Value::Text(s)) => Ok(s.to_string()),
        other => Err(format!("`{k}` is not text: {other:?}")),
    };
    let int = |k: &str| match r.get(k) {
        Some(Value::Int(n)) => Ok(*n),
        other => Err(format!("`{k}` is not an integer: {other:?}")),
    };
    Ok(format!(
        "{{\"kind\":\"{}\",\"text\":{},\"line\":{},\"col\":{}}}",
        text("kind")?,
        serde_json::Value::String(text("text")?),
        int("line")?,
        int("col")?,
    ))
}

/// How many tokens and errors `src` has, and `None` when both lexers
/// agree, otherwise where and how they first differ.
fn compare(p: &Project, src: &str) -> (usize, usize, Option<String>) {
    let (want, want_problems) = rust_tokens(src);
    let errors = want_problems.len();
    let (got, got_problems) = match prom_tokens(p, src) {
        Ok(t) => t,
        Err(e) => {
            return (
                want.len(),
                errors,
                Some(format!("the prom lexer failed: {e}")),
            );
        }
    };
    if want == got && want_problems != got_problems {
        return (
            want.len(),
            errors,
            Some(format!(
                "errors differ\n    rust: {want_problems:#?}\n    prom: {got_problems:#?}"
            )),
        );
    }
    let first_diff = (0..want.len().max(got.len())).find(|&i| want.get(i) != got.get(i));
    let report = first_diff.map(|i| {
        let show = |t: Option<&String>| t.cloned().unwrap_or_else(|| "(no token)".into());
        format!(
            "token #{}\n    rust: {}\n    prom: {}",
            i + 1,
            show(want.get(i)),
            show(got.get(i)),
        )
    });
    (want.len(), errors, report)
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

/// Inputs that are easier to write here than as files: byte order marks,
/// `\r\n`, tabs, a file that ends without a newline. Each name says what it
/// pins; the rules are in `spec/tokens.md`.
const INLINE: &[(&str, &str)] = &[
    ("empty file", ""),
    ("only a newline", "\n"),
    ("only a comment", "# nothing here"),
    ("no final newline", "set x to 1"),
    ("no final newline, indented", "flow f:\n    finish"),
    ("byte order mark", "\u{feff}set x to 1\n"),
    ("byte order mark alone", "\u{feff}"),
    (
        "byte order mark, indented",
        "\u{feff}  set x to 1\nset y to 2\n",
    ),
    (
        "byte order mark later is a bad character",
        "set x\u{feff} to 1\n",
    ),
    (
        "windows line ends",
        "flow f x, gives text:\r\n    set y to \"a\"\r\n\r\n    finish with y\r\n",
    ),
    (
        "windows line ends in a prompt",
        "flow f, gives text:\r\n    ask a, answer is text:\r\n        One\r\n\r\n        Two\r\n    finish with a\r\n",
    ),
    ("carriage return in indentation", "if x:\n\r    y\n"),
    ("lone carriage returns", "a\rb\r\r c\n"),
    ("tab indentation", "if x:\n\ty\n\tz\n"),
    ("tab and spaces", "if x:\n    y\n\t  z\n"),
    (
        "tab-indented prompt",
        "flow f:\n    ask a, answer is text:\n\tline one\n\t\tline two\n    finish\n",
    ),
    (
        "prompt with tab-only and space-only lines",
        "flow f:\n    ask a, answer is text:\n        one\n\t\n          \n        two\n    finish\n",
    ),
    (
        "prompt header at the end of the file",
        "ask a, answer is text:\n",
    ),
    ("prompt header without newline", "ask a, answer is text:"),
    ("prompt header then blank lines only", "ask a:\n\n   \n\n"),
    (
        "prompt runs to the end without newline",
        "ask a:\n    one\n    two",
    ),
    (
        "prompt with lines of carriage returns",
        "ask a:\n    one\n  \r\n\r  \n    two\n",
    ),
    // The common indentation is cut in characters, not bytes.
    (
        "prompt line of other blank characters",
        "ask a:\n   one\n \u{a0}\u{a0}\n",
    ),
    (
        "prompt indentation cut next to a multi-byte character",
        "ask a:\n    one\n   \u{a0}\n   \u{a0}\u{a0}\n    two\n",
    ),
    ("backslash at the very end", "set x to \"abc\\"),
    (
        "backslash before carriage return",
        "set x to \"abc\\\r\nset y to 1\n",
    ),
    ("form feed and vertical tab", "set\u{c} x\u{b} to 1\n"),
    ("non-breaking space", "set\u{a0}x to 1\n"),
    (
        "control characters in a text",
        "set x to \"a\u{1}b\u{7f}c\"\n",
    ),
    // Reserved for future use: keyword tokens, unlike the words around them
    // (spec/stability.md §4.3).
    (
        "reserved words",
        "break ensure wait Break WAIT waits ensured map match return continue\n",
    ),
    // Errors (E0001 to E0007): code, message, label, notes and range.
    (
        "unexpected characters",
        "set x to 1 @ 2 $ ; ` ~ ^ | & % ' \\\n",
    ),
    ("a lone exclamation mark", "if not x ! y:\n    finish\n"),
    (
        "unexpected characters that are not ASCII",
        "set x\u{a0}to 1 \u{2003} \u{301}x \u{663}\n",
    ),
    ("control characters", "set x to 1\u{0}\u{1b}\n"),
    (
        "tabs in indentation",
        "if x:\n\t\ty\n \t z\n\t\n\t# comment\n",
    ),
    (
        "indentation that matches no block",
        "if x:\n        y\n    z\n  w\n",
    ),
    (
        "indentation that matches no block, after a byte order mark",
        "\u{feff}  a\n b\n",
    ),
    (
        "integers too large",
        "set x to 9223372036854775807 + 9223372036854775808 + 99_999_999_999_999_999_999 + 1.99999999999999999999\n",
    ),
    (
        "unterminated texts",
        "set x to \"abc\nset y to \"\nset z to \"é\r\n",
    ),
    ("unterminated text at the end", "set x to \"abc"),
    (
        "unknown escapes",
        "set x to \"\\q \\é \\u \\u{} \\u{d800} \\u{110000} \\u{12345678} \\u{zz} \\u{41\"\n",
    ),
    (
        "a text that goes on to the next line",
        "set x to \"ab\\\n  cd\" + \"ef\\\n\\\n\"\nset y to \"g\\\nh\n",
    ),
    ("a backslash at the end of the file", "set x to \"a\\"),
    (
        "decomposed keyword",
        // `is` is plain ASCII; this checks that an accented name typed
        // decomposed is normalized and compared after normalization.
        "set to\u{300}n to 1\nset t\u{1ead}p to 2\n",
    ),
];

/// The golden sample of `tests/tokens.rs`.
const GOLDEN: &str = "# sample\n\
flow chào_khách tên as text, gives text:\n    \
    ask lời_chào, answer is text:\n        \
        Chào {tên} -> \"bạn\"\n\
\n          \
          # not a comment\n    \
    if chu\u{309}_\u{111}e\u{302}\u{300} != [1_000, 2.50]:\n        \
        finish with \"Xin chào\\n\\\"bạn\\\"\"\n    \
    stop with lời_chào\n";

#[test]
fn the_prom_lexer_matches_the_rust_lexer() {
    let lexer = load_lexer();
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
    cases.push(("golden sample".into(), GOLDEN.into()));
    for (name, src) in INLINE {
        cases.push((format!("inline: {name}"), src.to_string()));
    }

    let mut tokens = 0;
    let mut errors = 0;
    let mut mismatched = vec![];
    let mut reports = vec![];
    for (name, src) in &cases {
        let one = Instant::now();
        let (count, found, diff) = compare(&lexer, src);
        tokens += count;
        errors += found;
        eprintln!(
            "{:>6} ms  {count:>5} tokens  {name}",
            one.elapsed().as_millis()
        );
        if let Some(d) = diff {
            mismatched.push(name.clone());
            if !KNOWN_MISMATCHES.contains(&name.as_str()) {
                reports.push(format!("{name}: {d}"));
            }
        }
    }
    eprintln!(
        "{} inputs, {tokens} tokens, {errors} errors, {} matched, in {:.1} s",
        cases.len(),
        cases.len() - mismatched.len(),
        started.elapsed().as_secs_f64()
    );

    assert!(
        reports.is_empty(),
        "the prom lexer differs from the Rust lexer:\n\n{}",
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

/// The prom lexer is a deterministic program: `prom check` finds no question
/// to the AI in it, and it checks cleanly with the project's own settings.
#[test]
fn the_prom_lexer_never_asks_the_ai() {
    let text = std::fs::read_to_string(root().join("selfhost/lexer.prom")).unwrap();
    let file = SourceFile::new(PathBuf::from("lexer.prom"), text.clone());
    let (tokens, diags) = lexer::lex(FileId(0), &file.text);
    assert!(diags.is_empty(), "{diags:?}");
    assert!(
        !tokens
            .iter()
            .any(|t| prom::tokens::kind(&t.tok) == "prompt"),
        "selfhost/lexer.prom has a prompt block"
    );
    load_lexer();
}

/// A pseudo-random number from `seed` (a linear congruential generator), so
/// that a failing case can be found again from its seed.
fn next(seed: &mut u64) -> usize {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (*seed >> 33) as usize
}

/// A copy of `src` with a few characters put in or taken out, and lines
/// moved: the characters the lexer treats specially, odd blanks, and
/// letters from outside ASCII.
fn broken(src: &str, seed: &mut u64) -> String {
    const PUT: &[&str] = &[
        "\"",
        "\\",
        "\\u{",
        "}",
        "\t",
        " ",
        "    ",
        "\n",
        "\r\n",
        "#",
        ":",
        "(",
        ")",
        "[",
        "]",
        "{",
        ",",
        ".",
        "-",
        "+",
        "*",
        "/",
        "<",
        ">",
        "=",
        "!",
        "_",
        "0",
        "9",
        "1_000",
        "99999999999999999999",
        "é",
        "e\u{301}",
        "\u{a0}",
        "\u{feff}",
        "日本",
        "λ",
        "\u{0}",
        "\"\"\"",
        "is",
        "not",
        "x",
        "\\n",
        "\\q",
        "\\u{d800}",
        "\\u{1F600}",
    ];
    let mut chars: Vec<char> = src.chars().collect();
    for _ in 0..1 + next(seed) % 4 {
        let at = next(seed) % (chars.len() + 1);
        match next(seed) % 4 {
            0 | 1 => {
                let put = PUT[next(seed) % PUT.len()];
                for (k, c) in put.chars().enumerate() {
                    chars.insert(at + k, c);
                }
            }
            2 if !chars.is_empty() => {
                let n = 1 + next(seed) % 4;
                let at = at.min(chars.len() - 1);
                chars.drain(at..(at + n).min(chars.len()));
            }
            _ => {
                // A line moved to another place.
                let text: String = chars.iter().collect();
                let mut lines: Vec<&str> = text.split('\n').collect();
                if lines.len() > 1 {
                    let from = next(seed) % lines.len();
                    let line = lines.remove(from);
                    lines.insert(next(seed) % lines.len(), line);
                }
                chars = lines.join("\n").chars().collect();
            }
        }
    }
    chars.into_iter().collect()
}

/// Randomly broken copies of the repository's files, lexed by both lexers
/// and compared token by token, errors included. Slow, so not run by
/// default:
///
/// ```sh
/// PROM_CASES=3000 PROM_SEED=7 cargo test --release --test selfhost -- --ignored --nocapture
/// ```
#[test]
#[ignore]
fn the_prom_lexer_matches_on_broken_inputs() {
    let setting = |name: &str, default: u64| {
        std::env::var(name)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(default)
    };
    let cases = setting("PROM_CASES", 300) as usize;
    let mut seed = setting("PROM_SEED", 7);
    let lexer = load_lexer();
    let mut files = vec![];
    for dir in ["examples", "tests/fixtures", "selfhost"] {
        prom_files(&root().join(dir), &mut files);
    }
    files.sort();
    let (mut tokens, mut errors) = (0, 0);
    let mut failures = vec![];
    for k in 0..cases {
        let f = &files[next(&mut seed) % files.len()];
        let src = broken(&std::fs::read_to_string(f).unwrap(), &mut seed);
        let (count, found, diff) = compare(&lexer, &src);
        tokens += count;
        errors += found;
        if let Some(d) = diff {
            failures.push(format!(
                "case {k}, from {}:\n{d}\n--- input ---\n{src:?}",
                f.strip_prefix(root()).unwrap().display()
            ));
        }
    }
    eprintln!(
        "{cases} broken inputs, {tokens} tokens, {errors} errors, {} differ",
        failures.len()
    );
    assert!(
        failures.is_empty(),
        "the prom lexer differs from the Rust lexer:\n\n{}",
        failures.join("\n\n")
    );
}
