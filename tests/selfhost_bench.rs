//! Timings of the prom lexer and parser (`selfhost/lexer.prom`,
//! `selfhost/parser.prom`) running on the interpreter. Ignored by default;
//! run it in a release build:
//!
//! ```sh
//! cargo test --release --test selfhost_bench -- --ignored --nocapture
//! ```
//!
//! Each input is lexed a few times and the best time is printed. The token
//! count is checked against the Rust lexer, so a faster but wrong interpreter
//! does not go unnoticed.

use prom::lexer;
use prom::project::{self, Project};
use prom::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use prom::span::FileId;
use prom::value::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct NoAi;

impl Ai for NoAi {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        panic!("the prom lexer asked the AI ({})", req.key.step)
    }
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn load_lexer() -> Project {
    let (p, diags) = project::load(&root().join("selfhost/lexer.prom"));
    assert!(diags.is_empty(), "{diags:?}");
    p
}

fn prom_token_count(p: &Project, src: &str) -> usize {
    let mut rt = Runtime::new(p, &NoAi);
    let m = p.entry.expect("the lexer is the entry module");
    let flow = rt.flow(m, "tokens_of").expect("flow tokens_of");
    let inputs = HashMap::from([("source".to_string(), Value::from(src))]);
    match rt.run(m, flow, inputs) {
        Ok(Value::List(items)) => items.len(),
        other => panic!("tokens_of failed: {other:?}"),
    }
}

/// A file of a few very long lines: names, numbers, symbols, brackets and
/// long text literals with escapes, all on one line each.
fn long_lines() -> String {
    let mut out = String::new();
    for line in 0..4 {
        out.push_str(&format!("set value_{line} to ["));
        for i in 0..600 {
            out.push_str(&format!(
                "{{ name: \"item {i} with a longer text \\\"quoted\\\" and \\u{{e9}}\", size: {i}_000.5 }}, total_{i} * 2 >= 3, "
            ));
        }
        out.push_str("0]\n");
        out.push_str("set long_text to \"");
        for i in 0..2000 {
            out.push_str(&format!("word{i} "));
        }
        out.push_str("\"\n");
    }
    out
}

fn best_of(runs: usize, mut f: impl FnMut() -> usize) -> (Duration, usize) {
    let mut best = Duration::MAX;
    let mut count = 0;
    for _ in 0..runs {
        let started = Instant::now();
        count = f();
        best = best.min(started.elapsed());
    }
    (best, count)
}

#[test]
#[ignore = "a benchmark; run it with --release -- --ignored --nocapture"]
fn lexer_timings() {
    let lexer = load_lexer();
    let own = std::fs::read_to_string(root().join("selfhost/lexer.prom")).unwrap();
    let inputs = [
        ("selfhost/lexer.prom", own.clone()),
        ("selfhost/lexer.prom x16", own.repeat(16)),
        ("long lines", long_lines()),
    ];
    for (name, src) in &inputs {
        let (want, _) = lexer::lex(FileId(0), src);
        let (time, got) = best_of(3, || prom_token_count(&lexer, src));
        assert_eq!(got, want.len(), "{name}: token count differs");
        eprintln!(
            "{:>9.3} s  {:>6} tokens  {:>8} bytes  {name}",
            time.as_secs_f64(),
            got,
            src.len()
        );
    }
}

/// The prom parser (`selfhost/parser.prom`) reading itself, lexing included,
/// and a flow that is given the same long list of tokens again and again: a
/// value that already has the input's type is not checked again.
#[test]
#[ignore = "a benchmark; run it with --release -- --ignored --nocapture"]
fn parser_timings() {
    let (p, diags) = project::load(&root().join("selfhost/parser.prom"));
    assert!(diags.is_empty(), "{diags:?}");
    let own = std::fs::read_to_string(root().join("selfhost/parser.prom")).unwrap();
    let m = p.entry.expect("the parser is the entry module");
    let (time, declarations) = best_of(3, || {
        let mut rt = Runtime::new(&p, &NoAi);
        let flow = rt.flow(m, "tree_of").expect("flow tree_of");
        let inputs = HashMap::from([("source".to_string(), Value::from(own.as_str()))]);
        match rt.run(m, flow, inputs) {
            Ok(Value::Record(file)) => match &file["declarations"] {
                Value::List(d) => d.len(),
                other => panic!("declarations: {other:?}"),
            },
            other => panic!("tree_of failed: {other:?}"),
        }
    });
    eprintln!(
        "{:>9.3} s  {:>6} declarations  {:>8} bytes  selfhost/parser.prom parsing itself",
        time.as_secs_f64(),
        declarations,
        own.len()
    );

    // 1,000 runs of a flow given the 3,200 tokens of lexer.prom.
    let dir = std::env::temp_dir().join(format!("prom-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(root().join("selfhost/lexer.prom"), dir.join("lexer.prom")).unwrap();
    std::fs::write(dir.join("prom.toml"), "").unwrap();
    std::fs::write(
        dir.join("passing.prom"),
        "flow pass_around source as text, gives integer:\n    set tokens to run lexer.tokens_of\n    set total to 0\n    for each i from 1 to 1000:\n        set total to total + (run size_of with tokens: tokens)\n    finish with total\n\nflow size_of tokens as list of lexer.token, gives integer:\n    finish with count(tokens)\n",
    )
    .unwrap();
    let (p, diags) = project::load(&dir.join("passing.prom"));
    assert!(diags.is_empty(), "{diags:?}");
    let lexer_src = std::fs::read_to_string(root().join("selfhost/lexer.prom")).unwrap();
    let m = p.entry.expect("passing.prom is the entry module");
    let (time, total) = best_of(3, || {
        let mut rt = Runtime::new(&p, &NoAi);
        let flow = rt.flow(m, "pass_around").expect("flow pass_around");
        let inputs = HashMap::from([("source".to_string(), Value::from(lexer_src.as_str()))]);
        match rt.run(m, flow, inputs) {
            Ok(Value::Int(n)) => n as usize,
            other => panic!("pass_around failed: {other:?}"),
        }
    });
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!(
        "{:>9.3} s  {:>6} tokens  1,000 runs of a flow given the tokens of lexer.prom",
        time.as_secs_f64(),
        total / 1000
    );
}
