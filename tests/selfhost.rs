//! The prom lexer written in prom (`selfhost/lexer.prom`) gives exactly the
//! tokens the Rust lexer gave when it was the reference, in the `prom
//! tokens` format (`spec/tokens.md`), and the same errors (E0001 to E0007),
//! each with its code, message, label, notes and range: kept, case by
//! case, in `tests/fixtures/golden/lexer.txt` (spec/typed.md §6.60).
//!
//! The prom lexer runs in-process on the interpreter. It never asks the AI:
//! the `Ai` given to the runtime fails the test if it is ever called.

use prom::project::{self, Project};
use prom::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use prom::value::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

mod common;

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
    diags.extend(prom::selfhost::problems_of(&p));
    assert!(
        diags.is_empty(),
        "selfhost/lexer.prom does not check: {diags:?}"
    );
    p
}

/// The tokens of `src` from the prom lexer, one `prom tokens` line each,
/// and its errors, one line each, sorted.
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

/// What the prom lexer gives for `src`, as kept in the golden file: its
/// tokens, one `prom tokens` line each, then its errors, sorted; with how
/// many of each.
fn output(p: &Project, src: &str) -> (usize, usize, String) {
    match prom_tokens(p, src) {
        Ok((tokens, problems)) => (
            tokens.len(),
            problems.len(),
            format!(
                "{}\n--- errors ---\n{}",
                tokens.join("\n"),
                problems.join("\n")
            ),
        ),
        Err(e) => (0, 0, format!("the prom lexer failed: {e}")),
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
fn the_prom_lexer_gives_the_tokens_kept() {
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
        let name = name.replace('\\', "/");
        cases.push((name, std::fs::read_to_string(f).unwrap()));
    }
    cases.push(("golden sample".into(), GOLDEN.into()));
    for (name, src) in INLINE {
        cases.push((format!("inline: {name}"), src.to_string()));
    }

    let mut tokens = 0;
    let mut errors = 0;
    let mut outputs = vec![];
    for (name, src) in &cases {
        let one = Instant::now();
        let (count, found, out) = output(&lexer, src);
        tokens += count;
        errors += found;
        eprintln!(
            "{:>6} ms  {count:>5} tokens  {name}",
            one.elapsed().as_millis()
        );
        outputs.push((name.clone(), out));
    }
    let failures = common::golden_hashes("lexer.txt", &outputs);
    eprintln!(
        "{} inputs, {tokens} tokens, {errors} errors, {} differ, in {:.1} s",
        cases.len(),
        failures.len(),
        started.elapsed().as_secs_f64()
    );
    assert!(
        failures.is_empty(),
        "the prom lexer differs from the tokens kept:\n{}",
        failures.join("\n")
    );
}

/// The prom lexer is a deterministic program: `prom check` finds no question
/// to the AI in it, and it checks cleanly with the project's own settings.
#[test]
fn the_prom_lexer_never_asks_the_ai() {
    let text = std::fs::read_to_string(root().join("selfhost/lexer.prom")).unwrap();
    let lexed = prom::selfhost::lexed(&text).unwrap().to_json();
    assert_eq!(lexed["problems"], serde_json::json!([]));
    assert!(
        !lexed["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["kind"] == "prompt"),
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

/// Randomly broken copies of the repository's files, lexed by the prom
/// lexer and compared with the tokens kept, errors included
/// (`tests/fixtures/golden/lexer-broken.txt`, for the cases and the seed
/// by default; other ones are only lexed). Slow, so not run by default:
///
/// ```sh
/// PROM_CASES=3000 PROM_SEED=7 cargo test --release --test selfhost -- --ignored --nocapture
/// ```
#[test]
#[ignore]
fn the_prom_lexer_gives_the_tokens_kept_on_broken_inputs() {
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
    let kept = cases == 300 && seed == 7;
    let (mut tokens, mut errors) = (0, 0);
    let mut outputs = vec![];
    for k in 0..cases {
        let f = &files[next(&mut seed) % files.len()];
        let src = broken(&std::fs::read_to_string(f).unwrap(), &mut seed);
        let (count, found, out) = output(&lexer, &src);
        tokens += count;
        errors += found;
        let from = f.strip_prefix(root()).unwrap().display().to_string();
        outputs.push((format!("case {k}, from {}", from.replace('\\', "/")), out));
    }
    let failures = match kept {
        true => common::golden_hashes("lexer-broken.txt", &outputs),
        false => vec![],
    };
    eprintln!(
        "{cases} broken inputs, {tokens} tokens, {errors} errors, {} differ",
        failures.len()
    );
    assert!(
        failures.is_empty(),
        "the prom lexer differs from the tokens kept:\n{}",
        failures.join("\n")
    );
}
