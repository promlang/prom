use super::answers::{self, Target};
use super::pos::LineIndex;
use super::*;
use crate::project;
use serde_json::json;
use std::path::PathBuf;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Every `.prom`, `.md` and `prom.toml` file of a folder, as (name, text).
fn folder_files(dir: &Path) -> Vec<(String, String)> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.ends_with(".prom") || name.ends_with(".md") || name == "prom.toml" {
            out.push((name, std::fs::read_to_string(e.path()).unwrap()));
        }
    }
    out.sort();
    out
}

/// Every example project, and the selfhost folder.
fn corpora() -> Vec<Vec<(String, String)>> {
    let mut out = vec![];
    for e in std::fs::read_dir(repo().join("examples"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_dir())
    {
        out.push(folder_files(&e.path()));
    }
    out.push(folder_files(&repo().join("selfhost")));
    out
}

/// A project held in memory, checked as `prom lsp` checks one.
fn analyzed(files: &[(&str, &str)]) -> Analysis {
    let (p, earlier) = project::from_memory(files);
    analysis_of(p, &earlier, &mut Session::new()).unwrap()
}

/// Ask every question the server can be asked, at many places of module
/// `m`: `selfhost/lsp.prom` answers each (nothing, at worst).
fn exercise(a: &Analysis, m: usize, step: usize) {
    let p = &a.project;
    let text = &p.sources.get(p.modules[m].file).text();
    let li = LineIndex::new(text);
    answers::symbols(a, m, &li).unwrap();
    let mut o = 0;
    while o <= text.len() {
        if text.is_char_boundary(o) {
            answers::definition(a, m, o).unwrap();
            answers::hover(a, m, o).unwrap();
            answers::completion(a, m, o, li.line_before(o)).unwrap();
        }
        o += step;
    }
}

/// Truncated versions of every example: the server must never panic on a
/// file the user is in the middle of typing.
#[test]
fn truncated_examples_never_panic() {
    for files in corpora() {
        for (i, (name, text)) in files.iter().enumerate() {
            if !name.ends_with(".prom") {
                continue;
            }
            // About 40 cuts per file, at character boundaries, plus odd ones
            // inside lines.
            let step = (text.len() / 40).max(1);
            let mut cut = 0;
            while cut <= text.len() {
                let mut c = cut;
                while !text.is_char_boundary(c) {
                    c -= 1;
                }
                let truncated = &text[..c];
                let owned: Vec<(&str, &str)> = files
                    .iter()
                    .enumerate()
                    .map(|(j, (n, t))| {
                        if j == i {
                            (n.as_str(), truncated)
                        } else {
                            (n.as_str(), t.as_str())
                        }
                    })
                    .collect();
                let result = std::panic::catch_unwind(|| {
                    let a = analyzed(&owned);
                    let m = a
                        .project
                        .modules
                        .iter()
                        .position(|m| m.path == Path::new(name))
                        .unwrap();
                    exercise(&a, m, (c / 30).max(7));
                });
                assert!(result.is_ok(), "panic on {name} cut at byte {c}");
                cut += step + (cut % 7);
            }
        }
    }
}

/// Lines of garbage, and a few odd shapes, also never panic.
#[test]
fn garbage_never_panics() {
    let inputs = [
        "",
        "\n\n\n",
        "flow",
        "flow :",
        "flow f x, gives",
        "ask",
        "    ask x, answer is one of\n",
        "flow f:\n    when x is \n",
        "flow f:\n    set a to run\n    hand over to .\n",
        "test \"t\" for:\n    pretend . is\n    expect steps: ,\n",
        "x has:\n    y: list of list of\n",
        "😀 ữ \u{0} \t\t ( [ { \" ''' ",
        "flow f x as text:\n    ask q about x.y.z, answer is a.b.c, using, with a.b:\n",
    ];
    for t in inputs {
        let a = analyzed(&[("a.prom", t)]);
        exercise(&a, 0, 1);
    }
}

const SUPPORT: &str = "\
ticket has:
    subject: text
    body: text            \"Nội dung khách gửi 😀\"

reply has:
    message: text
    escalate: yes/no

flow handle ticket, gives reply:
    ask topic, answer is one of billing, bug, other, using fast:
        Đọc ticket.
    when topic is billing:  hand over to billing.handle
    otherwise:
        ask faq_reply, answer is reply, with faq:
            Trả lời.
        set m to faq_reply.message
        finish with faq_reply

test \"routes billing\":
    ticket:
        subject: \"x\"
        body: \"y\"
    pretend topic is billing
    expect steps: topic, billing.assess
";

const BILLING: &str = "\
flow handle ticket, gives reply:
    ask assess about ticket, answer is reply:
        Decide.
    finish with assess
";

fn support() -> Analysis {
    analyzed(&[
        ("support.prom", SUPPORT),
        ("billing.prom", BILLING),
        ("faq.md", "# FAQ"),
    ])
}

/// What is defined at `offset` of module `m`.
fn definition(a: &Analysis, m: usize, offset: usize) -> Option<Target> {
    answers::definition(a, m, offset).unwrap()
}

/// The hover text at `offset` of module `m`, or nothing.
fn hover(a: &Analysis, m: usize, offset: usize) -> String {
    answers::hover(a, m, offset)
        .unwrap()
        .map(|(t, ..)| t)
        .unwrap_or_default()
}

fn offset_of(text: &str, needle: &str, nth: usize) -> usize {
    text.match_indices(needle).nth(nth).unwrap().0
}

#[test]
fn definitions() {
    let a = support();
    let p = &a.project;
    let m = p.modules.iter().position(|m| m.short == "support").unwrap();
    let billing = p.modules.iter().position(|m| m.short == "billing").unwrap();
    let span_text = |t: Target| match t {
        Target::Place { module, start, end } => {
            let f = p.sources.get(p.modules[module].file);
            (f.path.clone(), f.text()[start..end].to_string())
        }
        Target::File(path) => (path, String::new()),
    };

    // `hand over to billing.handle` -> the flow in billing.prom.
    let at = offset_of(SUPPORT, "billing.handle", 0) + "billing.".len() + 1;
    let (path, text) = span_text(definition(&a, m, at).unwrap());
    assert_eq!(
        (path.to_str().unwrap(), text.as_str()),
        ("billing.prom", "handle")
    );
    let _ = billing;

    // `when topic` -> the question.
    let at = offset_of(SUPPORT, "when topic", 0) + 6;
    let (_, text) = span_text(definition(&a, m, at).unwrap());
    assert_eq!(text, "topic");

    // `when topic is billing` -> the answer in `one of`.
    let at = offset_of(SUPPORT, "is billing", 0) + 4;
    match definition(&a, m, at).unwrap() {
        Target::Place { start, .. } => assert_eq!(start, offset_of(SUPPORT, "billing,", 0)),
        t => panic!("{t:?}"),
    }

    // `with faq` -> faq.md.
    let at = offset_of(SUPPORT, "with faq", 0) + 6;
    assert_eq!(
        definition(&a, m, at),
        Some(Target::File(PathBuf::from("faq.md")))
    );

    // `answer is reply` -> the record.
    let at = offset_of(SUPPORT, "answer is reply", 0) + 11;
    let (_, text) = span_text(definition(&a, m, at).unwrap());
    assert_eq!(text, "reply");
    match definition(&a, m, at).unwrap() {
        Target::Place { start, .. } => assert_eq!(start, offset_of(SUPPORT, "reply has", 0)),
        t => panic!("{t:?}"),
    }

    // `faq_reply.message` -> the field.
    let at = offset_of(SUPPORT, ".message", 0) + 2;
    match definition(&a, m, at).unwrap() {
        Target::Place { start, .. } => assert_eq!(start, offset_of(SUPPORT, "message: text", 0)),
        t => panic!("{t:?}"),
    }

    // A test's input -> the flow input; `expect steps: billing.assess` -> the question.
    let at = offset_of(SUPPORT, "    ticket:", 0) + 5;
    match definition(&a, m, at).unwrap() {
        Target::Place { start, .. } => {
            assert_eq!(start, offset_of(SUPPORT, "handle ticket", 0) + 7)
        }
        t => panic!("{t:?}"),
    }
    let at = offset_of(SUPPORT, "billing.assess", 0) + 10;
    let (path, text) = span_text(definition(&a, m, at).unwrap());
    assert_eq!(
        (path.to_str().unwrap(), text.as_str()),
        ("billing.prom", "assess")
    );
}

#[test]
fn hovers() {
    let a = support();
    let m = a
        .project
        .modules
        .iter()
        .position(|m| m.short == "support")
        .unwrap();
    let hover = |needle: &str, nth: usize, plus: usize| {
        hover(&a, m, offset_of(SUPPORT, needle, nth) + plus)
    };
    let h = hover("when topic", 0, 6);
    assert!(h.contains("one of billing, bug, other"), "{h}");
    let h = hover("billing.handle", 0, 9);
    assert!(h.contains("flow handle ticket, gives reply"), "{h}");
    let h = hover("set m", 0, 4);
    assert!(h.contains("m: text"), "{h}");
    let h = hover("faq_reply.message", 0, 2);
    assert!(
        h.contains("faq_reply: reply") || h.contains("answer is reply"),
        "{h}"
    );
    assert!(h.contains("escalate: yes/no"), "{h}");
    let h = hover("using fast", 0, 7);
    assert!(h.contains("claude-haiku"), "{h}");
}

#[test]
fn hovers_on_tables() {
    const SRC: &str = "\
flow f given as table of number, gives text:
    set prices to table of list of text
    set prices[\"a\"] to [\"x\"]
    set one to prices[\"a\"]
    set names to keys of given
    finish with \"ok\"
";
    let a = analyzed(&[("tables.prom", SRC)]);
    let hover = |needle: &str| hover(&a, 0, offset_of(SRC, needle, 0));
    let h = hover("given as");
    assert!(h.contains("given: table of number"), "{h}");
    let h = hover("prices to");
    assert!(h.contains("prices: table of list of text"), "{h}");
    let h = hover("one to");
    assert!(h.contains("one: list of text, optional"), "{h}");
    let h = hover("names to");
    assert!(h.contains("names: list of text"), "{h}");
}

#[test]
fn hovers_on_choices_with_fields_and_new_builtins() {
    const SRC: &str = "\
step is one of:
    question has:
        name: text
    done

flow f, gives integer:
    set s to step.question { name: \"x\" }
    set t to table of integer
    set n to t[\"a\"] otherwise 0
    set q to 7 div 2
    set all to [3, 1] sorted
    finish with n
";
    let a = analyzed(&[("steps.prom", SRC)]);
    let hover = |needle: &str| hover(&a, 0, offset_of(SRC, needle, 0));
    let h = hover("s to");
    assert!(h.contains("s: step"), "{h}");
    assert!(h.contains("question has:\n        name: text"), "{h}");
    let h = hover("n to");
    assert!(h.contains("n: integer") && !h.contains("optional"), "{h}");
    let h = hover("q to");
    assert!(h.contains("q: integer"), "{h}");
    let h = hover("all to");
    assert!(h.contains("all: list of integer"), "{h}");
}

#[test]
fn completions() {
    let a = support();
    let p = &a.project;
    let m = p.modules.iter().position(|m| m.short == "support").unwrap();
    let labels = |before: &str| {
        let at = offset_of(SUPPORT, "otherwise", 0);
        answers::completion(&a, m, at, before)
            .unwrap()
            .into_iter()
            .map(|i| i.label)
            .collect::<Vec<_>>()
    };
    assert_eq!(labels("    when topic is "), ["billing", "bug", "other"]);
    assert_eq!(
        labels("    when topic is billing or b"),
        ["billing", "bug", "other"]
    );
    assert_eq!(labels("    set x to faq_reply."), ["message", "escalate"]);
    assert!(labels("    hand over to billing.").contains(&"handle".to_string()));
    assert!(labels("    ask x, answer is reply, with ").contains(&"faq".to_string()));
    let all = labels("    set x to t");
    for want in ["ticket", "topic", "faq_reply", "count", "ask", "when"] {
        assert!(
            all.contains(&want.to_string()),
            "{want} missing from {all:?}"
        );
    }
}

#[test]
fn symbols() {
    let a = support();
    let p = &a.project;
    let m = p.modules.iter().position(|m| m.short == "support").unwrap();
    let li = LineIndex::new(SUPPORT);
    let syms = answers::symbols(&a, m, &li).unwrap();
    let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["ticket", "reply", "handle", "routes billing"]);
    let flow = &syms[2];
    let qs: Vec<&str> = flow
        .children
        .iter()
        .flatten()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(qs, ["topic", "faq_reply"]);
    // Every child lies inside its parent.
    for s in &syms {
        for c in s.children.iter().flatten() {
            assert!(
                c.range.start >= s.range.start && c.range.end <= s.range.end,
                "{}",
                c.name
            );
        }
    }
}

#[test]
fn uris() {
    let path = Path::new("/tmp/a b/tiếng việt.prom");
    let uri = path_to_uri(path);
    assert_eq!(uri, "file:///tmp/a%20b/ti%E1%BA%BFng%20vi%E1%BB%87t.prom");
    assert_eq!(uri_to_path(&uri).unwrap(), path);
    let vscode = "file:///tmp/x%3Ay.prom";
    assert_eq!(uri_to_path(vscode).unwrap(), Path::new("/tmp/x:y.prom"));
    // What is not a URI names no file, as `lsp-types` turned it away.
    for not_one in [
        "file:///tmp/a b.prom",
        "file:///tmp/tiếng.prom",
        "file:///tmp/a%2.prom",
        "file:///tmp/a%zz.prom",
        "file:///tmp/a#b#c",
        "file:///tmp/[a].prom",
        "file:///tmp/a\\b.prom",
        "",
    ] {
        assert_eq!(uri_to_path(not_one), None, "{not_one}");
    }
    assert!(uri_to_path("file://[::1]/tmp/a.prom").is_some());
}

/// Time to check the selfhost project again after an edit to
/// `selfhost/parser.prom`, the largest prom file in the repository, and to
/// answer about it. Ignored by default; run it in a release build:
///
/// ```sh
/// cargo test --release --lib lsp::tests::recheck_latency -- --ignored --nocapture
/// ```
#[test]
#[ignore]
fn recheck_latency() {
    let path = canonical(&repo().join("selfhost/parser.prom"));
    let text = std::fs::read_to_string(&path).unwrap();
    let root = canonical(&repo().join("selfhost"));
    let mut session = Session::new();
    let none = |_: &Path| None;
    analyze_selfhost(&root, &none, &mut session).unwrap();
    let mut best = std::time::Duration::MAX;
    for k in 1..=10 {
        let edited = format!("{text}\n# edited {}\n", "x".repeat(k));
        let overlay = |p: &Path| (p == path).then(|| edited.clone());
        let t = std::time::Instant::now();
        let a = analyze_selfhost(&root, &overlay, &mut session).unwrap();
        best = best.min(t.elapsed());
        assert!(
            a.diags.iter().all(|d| d.severity == Severity::Warning),
            "{:?}",
            a.diags
        );
    }
    let a = analyze_selfhost(&root, &none, &mut session).unwrap();
    let m = a
        .project
        .modules
        .iter()
        .position(|m| m.path == path)
        .unwrap();
    let li = LineIndex::new(a.project.sources.get(a.project.modules[m].file).text());
    let at = text.len() / 2;
    // The first request after a check makes the project typed.
    let _ = answers::hover(&a, m, at);
    let t = std::time::Instant::now();
    let _ = answers::hover(&a, m, at);
    let _ = answers::definition(&a, m, at);
    let _ = answers::completion(&a, m, at, li.line_before(at));
    let _ = answers::symbols(&a, m, &li);
    println!(
        "check selfhost (parser.prom: {} lines): {best:?}; hover + definition + completion + symbols: {:?}",
        text.lines().count(),
        t.elapsed()
    );
}

/// A file of about `lines` lines: a record, and flows of 20 lines each
/// that ask, branch, loop and run each other.
fn long_file(lines: usize) -> String {
    let mut s = String::from(
        "order has:\n    id: text\n    total: number\n    items: list of text\n    urgent: yes/no\n\n",
    );
    let mut n = 0;
    while s.lines().count() < lines {
        let call = if n == 0 {
            "    set before to o.total\n".to_string()
        } else {
            format!("    set before to run step_{} with o: o\n", n - 1)
        };
        s.push_str(&format!(
            "flow step_{n} o as order, gives number:\n\
             {call}\
             \x20   set count to 0\n\
             \x20   for each item in o.items:\n\
             \x20       when item is \"gift\":\n\
             \x20           set count to count + 2\n\
             \x20       otherwise:\n\
             \x20           set count to count + 1\n\
             \x20   ask kind, answer is one of small, large, using fast:\n\
             \x20       Is order {{o.id}} with {{count}} items small or large?\n\
             \x20   when kind is large:\n\
             \x20       if o.urgent:\n\
             \x20           finish with before + o.total * 2\n\
             \x20       finish with before + o.total\n\
             \x20   otherwise:\n\
             \x20       set half to o.total / 2\n\
             \x20       finish with before + half\n\
             \n\
             # step {n}\n\
             \n"
        ));
        n += 1;
    }
    s
}

/// Time to check a file again after a keystroke: a lone file of 2,000
/// lines, and `selfhost/parser.prom` (2,061 lines) in the selfhost project
/// (8 files, 7,200 lines). Each keystroke changes the file, so the prom
/// parser reads it again; the other files are kept. Ignored by default;
/// run it in a release build:
///
/// ```sh
/// cargo test --release --lib lsp::tests::recheck_latency_selfhost -- --ignored --nocapture
/// ```
#[test]
#[ignore]
fn recheck_latency_selfhost() {
    let dir = scratch("latency", &[("orders.prom", &long_file(2000))]);
    let lone = dir.join("orders.prom");
    let cases = [
        (lone.clone(), lone.clone()),
        (
            canonical(&repo().join("selfhost/parser.prom")),
            canonical(&repo().join("selfhost")),
        ),
    ];
    for (path, target) in cases {
        let text = std::fs::read_to_string(&path).unwrap();
        let typed = |k: usize| format!("{text}\n# typed {}\n", "x".repeat(k));
        let none = |_: &Path| None;
        let mut session = Session::new();
        let t = std::time::Instant::now();
        let warm = analyze_selfhost(&target, &none, &mut session).unwrap();
        let first = t.elapsed();
        assert!(
            warm.diags.iter().all(|d| d.severity == Severity::Warning),
            "{:?}",
            warm.diags
        );
        let mut prom = vec![];
        for k in 1..=5 {
            let text = typed(k);
            let overlay = |p: &Path| (p == path).then(|| text.clone());
            let t = std::time::Instant::now();
            analyze_selfhost(&target, &overlay, &mut session).unwrap();
            prom.push(t.elapsed());
        }
        prom.sort();
        println!(
            "{} ({} lines, {} in the project): per keystroke {:?} (median of 5; first check {first:?})",
            path.file_name().unwrap().to_string_lossy(),
            text.lines().count(),
            plural_files(warm.project.modules.len()),
            prom[2],
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn plural_files(n: usize) -> String {
    if n == 1 {
        "1 file".into()
    } else {
        format!("{n} files")
    }
}

/// The prom parser's tree of each module (`tree` of what `parser.read_of`
/// gives), as kept: a hash of its encoding in the cache
/// (`cache::value_codec`); `no tree` when there is none.
fn tree_hashes(a: &Analysis) -> Vec<String> {
    a.reads
        .iter()
        .map(|r| {
            let tree = match r {
                crate::value::Value::Record(r) => r.get("tree"),
                _ => None,
            };
            match tree.and_then(crate::cache::value_codec::encode) {
                Some(bytes) => crate::test_common::fnv128(&bytes),
                None => "no tree".into(),
            }
        })
        .collect()
}

/// An analysis of a project as kept in `tests/fixtures/golden/lsp.txt`:
/// each problem with its place, the modules in focus, and the tree of every
/// module of a file without syntax errors (as a hash of its encoding).
fn shown(a: &Analysis) -> String {
    let trees = tree_hashes(a);
    let mut problems: Vec<String> = a
        .diags
        .iter()
        .map(|d| {
            format!(
                "{:?} {} {:?} {} {:?} {:?}",
                d.severity, d.code, d.span, d.message, d.label, d.notes
            )
        })
        .collect();
    problems.sort();
    let syntax: HashSet<FileId> = a
        .diags
        .iter()
        .filter(|d| d.code < "E0100")
        .map(|d| d.span.file)
        .collect();
    let mut focus: Option<Vec<usize>> = a.focus.as_ref().map(|f| f.iter().copied().collect());
    if let Some(f) = &mut focus {
        f.sort();
    }
    let mut out = format!("{}\nfocus {focus:?}\n", problems.join("\n"));
    for (m, read_back) in a.project.modules.iter().zip(&trees) {
        let tree = match syntax.contains(&m.file) {
            true => "syntax errors".to_string(),
            false => read_back.clone(),
        };
        out.push_str(&format!("{} {:?} {tree}\n", m.rel, m.file));
    }
    out
}

/// Compares what each case gives with `tests/fixtures/golden/<file>`: what
/// the Rust lexer, parser and checker gave (`crate::test_common::golden_hashes`).
fn kept(file: &str, cases: &[(String, String)]) {
    let failures = crate::test_common::golden_hashes(file, cases);
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// A folder of its own under the system's temporary folder, with `files`.
fn scratch(name: &str, files: &[(&str, &str)]) -> crate::test_temp::TempDir {
    let dir = crate::test_temp::TempDir::new(&format!("prom-lsp-{name}"));
    for (n, t) in files {
        std::fs::write(dir.join(n), t).unwrap();
    }
    let canonical = canonical(&dir);
    dir.at(canonical)
}

/// `prom lsp` sees what it saw with the Rust front end: the same problems
/// at the same places, the same modules in focus and the same trees, on
/// every example, on a lone file, and on unsaved text with errors, half
/// typed.
#[test]
fn the_front_end_written_in_prom_sees_the_same() {
    let mut session = Session::new();
    let none = |_: &Path| None;
    let mut targets: Vec<PathBuf> = std::fs::read_dir(repo().join("examples"))
        .unwrap()
        .flatten()
        .map(|e| canonical(&e.path()))
        .filter(|p| p.is_dir())
        .collect();
    targets.sort();
    let mut cases = vec![];
    for target in &targets {
        let got = analyze_selfhost(target, &none, &mut session).unwrap();
        let name = target.file_name().unwrap().to_string_lossy();
        cases.push((format!("examples/{name}"), shown(&got)));
    }

    let dir = scratch(
        "selfhost",
        &[
            (
                "main.prom",
                "flow main message as text, gives text:\n    set r to run helper.shout\n    finish with r\n",
            ),
            (
                "helper.prom",
                "flow shout message as text, gives text:\n    finish with message + \"!\"\n",
            ),
            (
                "broken.prom",
                "flow broken message as text, gives text:\n    finish with nothing_here\n",
            ),
        ],
    );
    let main = dir.join("main.prom");
    let text = std::fs::read_to_string(&main).unwrap();
    // The lone-file rule: main.prom and what it uses, not broken.prom.
    let got = analyze_selfhost(&main, &none, &mut session).unwrap();
    assert_eq!(got.focus.as_ref().map(HashSet::len), Some(2));
    cases.push(("main.prom".into(), shown(&got)));
    // Unsaved text, cut at many places, as while it is being typed.
    for cut in (0..=text.len()).step_by(7) {
        let typed = format!("{}\n    set x to helper.\n", &text[..cut]);
        let overlay = |p: &Path| (p == main).then(|| typed.clone());
        let got = analyze_selfhost(&main, &overlay, &mut session).unwrap();
        cases.push((format!("main.prom cut at {cut}"), shown(&got)));
    }
    let _ = std::fs::remove_dir_all(&dir);
    kept("lsp-analyses.txt", &cases);
}

/// What a server publishes for edits of the files of `dir`, one after the
/// other, with `dir`'s address written `<dir>`.
///
/// What is published after each check is told apart from what was
/// published before as `selfhost/lsp_server.prom` does (`publish`): the
/// files whose problems changed, and those no longer reported on that had
/// some (none now). Each is written as the parameters of
/// `textDocument/publishDiagnostics`.
fn published(dir: &Path, edits: &[(&str, &str)]) -> String {
    let mut server = Server::default();
    let mut out = vec![];
    let uri = |name: &str| path_to_uri(&dir.join(name));
    let mut opened = HashSet::new();
    let mut sent: HashMap<String, Vec<Problem>> = HashMap::new();
    for (name, text) in edits {
        let now = if opened.insert(*name) {
            server.open(&uri(name), text.to_string()).unwrap()
        } else {
            assert!(server.change(&uri(name), text.to_string()));
            server.recheck()
        };
        let mut notes = vec![];
        let mut kept = HashMap::new();
        for p in now {
            if sent.get(&p.uri) != Some(&p.diagnostics) {
                notes.push((p.uri.clone(), p.diagnostics.clone()));
            }
            kept.insert(p.uri, p.diagnostics);
        }
        for (u, before) in &sent {
            if !kept.contains_key(u) && !before.is_empty() {
                notes.push((u.clone(), vec![]));
            }
        }
        sent = kept;
        let mut params: Vec<serde_json::Value> = notes
            .into_iter()
            .map(|(uri, diagnostics)| {
                let diagnostics: Vec<serde_json::Value> =
                    diagnostics.iter().map(Problem::json).collect();
                json!({"uri": uri, "diagnostics": diagnostics})
            })
            .collect();
        params.sort_by_key(|p| p["uri"].to_string());
        out.extend(params);
    }
    let base = path_to_uri(dir);
    serde_json::to_string_pretty(&out)
        .unwrap()
        .replace(&base, "<dir>")
}

/// A server publishes what it published with the Rust front end, edit
/// after edit.
#[test]
fn a_server_publishes_what_it_did() {
    let main = "flow main message as text, gives text:\n    finish with message\n";
    let other =
        "flow other message as text, gives text:\n    set r to run main.main\n    finish with r\n";
    let dir = scratch(
        "server",
        &[
            ("prom.toml", ""),
            ("main.prom", main),
            ("other.prom", other),
        ],
    );
    let edits = [
        ("main.prom", main),
        (
            "main.prom",
            "flow main message as text, gives text:\n    finish with mesage\n",
        ),
        (
            "other.prom",
            "flow other message as text, gives text:\n    set r to run main.main\n    finish with r +\n",
        ),
        ("main.prom", main),
        ("other.prom", other),
    ];
    let got = published(&dir, &edits);
    assert!(got.contains("\"code\""), "{got}");
    let _ = std::fs::remove_dir_all(&dir);
    kept("lsp-published.txt", &[("support edits".into(), got)]);
}

/// While a file is being typed it has syntax errors, and the editor still
/// shows names, definitions and completions from its tree: the prom
/// parser's tree of such a file is the Rust parser's, cut at many places
/// and left open in several ways.
#[test]
fn half_typed_files_have_the_rust_parsers_trees() {
    let mut session = Session::new();
    let text = std::fs::read_to_string(repo().join("examples/shop/shop.prom")).unwrap();
    let dir = scratch("half-typed", &[("shop.prom", text.as_str())]);
    let main = dir.join("shop.prom");
    let mut cases = vec![];
    for cut in (0..=text.len())
        .step_by(23)
        .filter(|c| text.is_char_boundary(*c))
    {
        for ending in ["", "\n  set \"open\n", " @ (\n"] {
            let typed = format!("{}{ending}", &text[..cut]);
            let overlay = |p: &Path| (p == main).then(|| typed.clone());
            let got = analyze_selfhost(&main, &overlay, &mut session).unwrap();
            let at = got
                .project
                .modules
                .iter()
                .position(|m| m.path == main)
                .unwrap();
            cases.push((
                format!("cut at {cut}, then {ending:?}"),
                tree_hashes(&got)[at].clone(),
            ));
        }
    }
    assert!(cases.len() > 100, "{}", cases.len());
    let _ = std::fs::remove_dir_all(&dir);
    kept("lsp-trees.txt", &cases);
}
