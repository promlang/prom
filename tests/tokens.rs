//! `prom tokens`: the JSON Lines token dump described in `spec/tokens.md`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn dump(path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_prom"))
        .arg("tokens")
        .arg(path)
        .env("NO_COLOR", "1")
        .output()
        .expect("run prom tokens")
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

/// Every `.prom` file in the repository dumps without panicking, every line
/// is a well-formed token object, and the dump ends with `eof`. Files that are
/// wrong on purpose may exit 1 (lexer errors) but never crash.
#[test]
fn every_prom_file_dumps() {
    let mut files = vec![];
    prom_files(&root().join("examples"), &mut files);
    prom_files(&root().join("tests/fixtures"), &mut files);
    assert!(files.len() > 10, "found only {files:?}");

    let kinds = [
        "keyword", "name", "text", "integer", "number", "symbol", "prompt", "newline", "indent",
        "dedent", "eof",
    ];
    for f in &files {
        let out = dump(f);
        let code = out.status.code();
        assert!(
            matches!(code, Some(0 | 1)),
            "{}: exit {code:?}\n{}",
            f.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).unwrap();
        let lines: Vec<&str> = stdout.lines().collect();
        for line in &lines {
            let v: serde_json::Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("{}: bad JSON line {line}: {e}", f.display()));
            let o = v.as_object().unwrap();
            let keys: Vec<&str> = o.keys().map(String::as_str).collect();
            assert_eq!(keys.len(), 4, "{line}");
            assert!(kinds.contains(&o["kind"].as_str().unwrap()), "{line}");
            assert!(o["text"].is_string(), "{line}");
            assert!(o["line"].as_u64().unwrap() >= 1, "{line}");
            assert!(o["col"].as_u64().unwrap() >= 1, "{line}");
        }
        assert!(
            lines
                .last()
                .is_some_and(|l| l.starts_with("{\"kind\":\"eof\"")),
            "{}: does not end with eof",
            f.display()
        );
        assert_eq!(
            lines
                .iter()
                .filter(|l| l.contains("\"kind\":\"eof\""))
                .count(),
            1,
            "{}",
            f.display()
        );
    }
}

/// The exact output for a small sample: a prompt block (with a `#` that is
/// not a comment and a blank line), indent/dedent, Vietnamese names (one typed
/// decomposed, NFD), a string with escapes, and numbers with `_` and a
/// trailing zero.
#[test]
fn golden_sample() {
    let src = "# sample\n\
flow chào_khách tên as text, gives text:\n    \
    ask lời_chào, answer is text:\n        \
        Chào {tên} -> \"bạn\"\n\
\n          \
          # not a comment\n    \
    if chu\u{309}_\u{111}e\u{302}\u{300} != [1_000, 2.50]:\n        \
        finish with \"Xin chào\\n\\\"bạn\\\"\"\n    \
    stop with lời_chào\n";
    let expected = r#"{"kind":"keyword","text":"flow","line":2,"col":1}
{"kind":"name","text":"chào_khách","line":2,"col":6}
{"kind":"name","text":"tên","line":2,"col":17}
{"kind":"name","text":"as","line":2,"col":21}
{"kind":"name","text":"text","line":2,"col":24}
{"kind":"symbol","text":",","line":2,"col":28}
{"kind":"name","text":"gives","line":2,"col":30}
{"kind":"name","text":"text","line":2,"col":36}
{"kind":"symbol","text":":","line":2,"col":40}
{"kind":"newline","text":"","line":2,"col":41}
{"kind":"indent","text":"","line":3,"col":1}
{"kind":"keyword","text":"ask","line":3,"col":5}
{"kind":"name","text":"lời_chào","line":3,"col":9}
{"kind":"symbol","text":",","line":3,"col":17}
{"kind":"name","text":"answer","line":3,"col":19}
{"kind":"keyword","text":"is","line":3,"col":26}
{"kind":"name","text":"text","line":3,"col":29}
{"kind":"symbol","text":":","line":3,"col":33}
{"kind":"newline","text":"","line":3,"col":34}
{"kind":"prompt","text":"Chào {tên} -> \"bạn\"\n\n  # not a comment","line":4,"col":1}
{"kind":"newline","text":"","line":6,"col":26}
{"kind":"keyword","text":"if","line":7,"col":5}
{"kind":"name","text":"chủ_đề","line":7,"col":8}
{"kind":"symbol","text":"!=","line":7,"col":18}
{"kind":"symbol","text":"[","line":7,"col":21}
{"kind":"integer","text":"1000","line":7,"col":22}
{"kind":"symbol","text":",","line":7,"col":27}
{"kind":"number","text":"2.50","line":7,"col":29}
{"kind":"symbol","text":"]","line":7,"col":33}
{"kind":"symbol","text":":","line":7,"col":34}
{"kind":"newline","text":"","line":7,"col":35}
{"kind":"indent","text":"","line":8,"col":1}
{"kind":"keyword","text":"finish","line":8,"col":9}
{"kind":"name","text":"with","line":8,"col":16}
{"kind":"text","text":"Xin chào\n\"bạn\"","line":8,"col":21}
{"kind":"newline","text":"","line":8,"col":40}
{"kind":"dedent","text":"","line":9,"col":5}
{"kind":"keyword","text":"stop","line":9,"col":5}
{"kind":"name","text":"with","line":9,"col":10}
{"kind":"name","text":"lời_chào","line":9,"col":15}
{"kind":"newline","text":"","line":9,"col":23}
{"kind":"dedent","text":"","line":10,"col":1}
{"kind":"eof","text":"","line":10,"col":1}
"#;
    let dir = std::env::temp_dir().join(format!("prom-tokens-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("sample.prom");
    std::fs::write(&f, src).unwrap();
    let out = dump(&f);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
}

/// Lexer errors go to stderr with a non-zero exit, and the tokens are still
/// printed.
#[test]
fn errors_still_print_tokens() {
    let dir = std::env::temp_dir().join(format!("prom-tokens-err-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("bad.prom");
    std::fs::write(&f, "set x to \"open\n").unwrap();
    let out = dump(&f);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("E0006"));
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains(r#"{"kind":"text","text":"open","line":1,"col":10}"#));
    assert!(stdout.ends_with("{\"kind\":\"eof\",\"text\":\"\",\"line\":2,\"col\":1}\n"));
}
