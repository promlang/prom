use super::analysis::{Index, Target};
use super::pos::LineIndex;
use super::*;
use crate::project;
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

/// Ask every question the server can be asked, at many places of module `m`.
fn exercise(p: &Project, m: usize, step: usize) {
    let ix = Index::new(p);
    let text = &p.sources.get(p.modules[m].file).text;
    let li = LineIndex::new(text);
    let _ = ix.symbols(m, &li);
    let mut o = 0;
    while o <= text.len() {
        let _ = ix.definition(m, o);
        let _ = ix.hover(m, o);
        let _ = ix.completion(m, o, li.line_before(o));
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
                    let (p, _) = project::from_memory(&owned);
                    let _ = check::check(&p);
                    let m = p
                        .modules
                        .iter()
                        .position(|m| m.path == Path::new(name))
                        .unwrap();
                    exercise(&p, m, (c / 30).max(7));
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
        let (p, _) = project::from_memory(&[("a.prom", t)]);
        let _ = check::check(&p);
        exercise(&p, 0, 1);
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

fn support() -> Project {
    project::from_memory(&[
        ("support.prom", SUPPORT),
        ("billing.prom", BILLING),
        ("faq.md", "# FAQ"),
    ])
    .0
}

fn offset_of(text: &str, needle: &str, nth: usize) -> usize {
    text.match_indices(needle).nth(nth).unwrap().0
}

#[test]
fn definitions() {
    let p = support();
    let ix = Index::new(&p);
    let m = p.modules.iter().position(|m| m.short == "support").unwrap();
    let billing = p.modules.iter().position(|m| m.short == "billing").unwrap();
    let span_text = |t: Target| match t {
        Target::Span(s) => {
            let f = p.sources.get(s.file);
            (
                f.path.clone(),
                f.text[s.start as usize..s.end as usize].to_string(),
            )
        }
        Target::File(path) => (path, String::new()),
    };

    // `hand over to billing.handle` -> the flow in billing.prom.
    let at = offset_of(SUPPORT, "billing.handle", 0) + "billing.".len() + 1;
    let (path, text) = span_text(ix.definition(m, at).unwrap());
    assert_eq!(
        (path.to_str().unwrap(), text.as_str()),
        ("billing.prom", "handle")
    );
    let _ = billing;

    // `when topic` -> the question.
    let at = offset_of(SUPPORT, "when topic", 0) + 6;
    let (_, text) = span_text(ix.definition(m, at).unwrap());
    assert_eq!(text, "topic");

    // `when topic is billing` -> the answer in `one of`.
    let at = offset_of(SUPPORT, "is billing", 0) + 4;
    match ix.definition(m, at).unwrap() {
        Target::Span(s) => assert_eq!(s.start as usize, offset_of(SUPPORT, "billing,", 0)),
        t => panic!("{t:?}"),
    }

    // `with faq` -> faq.md.
    let at = offset_of(SUPPORT, "with faq", 0) + 6;
    assert_eq!(
        ix.definition(m, at),
        Some(Target::File(PathBuf::from("faq.md")))
    );

    // `answer is reply` -> the record.
    let at = offset_of(SUPPORT, "answer is reply", 0) + 11;
    let (_, text) = span_text(ix.definition(m, at).unwrap());
    assert_eq!(text, "reply");
    match ix.definition(m, at).unwrap() {
        Target::Span(s) => assert_eq!(s.start as usize, offset_of(SUPPORT, "reply has", 0)),
        t => panic!("{t:?}"),
    }

    // `faq_reply.message` -> the field.
    let at = offset_of(SUPPORT, ".message", 0) + 2;
    match ix.definition(m, at).unwrap() {
        Target::Span(s) => assert_eq!(s.start as usize, offset_of(SUPPORT, "message: text", 0)),
        t => panic!("{t:?}"),
    }

    // A test's input -> the flow input; `expect steps: billing.assess` -> the question.
    let at = offset_of(SUPPORT, "    ticket:", 0) + 5;
    match ix.definition(m, at).unwrap() {
        Target::Span(s) => assert_eq!(s.start as usize, offset_of(SUPPORT, "handle ticket", 0) + 7),
        t => panic!("{t:?}"),
    }
    let at = offset_of(SUPPORT, "billing.assess", 0) + 10;
    let (path, text) = span_text(ix.definition(m, at).unwrap());
    assert_eq!(
        (path.to_str().unwrap(), text.as_str()),
        ("billing.prom", "assess")
    );
}

#[test]
fn hovers() {
    let p = support();
    let ix = Index::new(&p);
    let m = p.modules.iter().position(|m| m.short == "support").unwrap();
    let hover = |needle: &str, nth: usize, plus: usize| {
        ix.hover(m, offset_of(SUPPORT, needle, nth) + plus)
            .map(|(t, _)| t)
            .unwrap_or_default()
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
    set names to keys(given)
    finish with \"ok\"
";
    let (p, _) = project::from_memory(&[("tables.prom", SRC)]);
    let ix = Index::new(&p);
    let hover = |needle: &str| {
        ix.hover(0, offset_of(SRC, needle, 0))
            .map(|(t, _)| t)
            .unwrap_or_default()
    };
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
    set n to value_or(t[\"a\"], 0)
    set q to div(7, 2)
    set all to sort([3, 1])
    finish with n
";
    let (p, _) = project::from_memory(&[("steps.prom", SRC)]);
    let ix = Index::new(&p);
    let hover = |needle: &str| {
        ix.hover(0, offset_of(SRC, needle, 0))
            .map(|(t, _)| t)
            .unwrap_or_default()
    };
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
    let p = support();
    let ix = Index::new(&p);
    let m = p.modules.iter().position(|m| m.short == "support").unwrap();
    let labels = |before: &str| {
        let at = offset_of(SUPPORT, "otherwise", 0);
        ix.completion(m, at, before)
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
    let p = support();
    let ix = Index::new(&p);
    let m = p.modules.iter().position(|m| m.short == "support").unwrap();
    let li = LineIndex::new(SUPPORT);
    let syms = ix.symbols(m, &li);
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
    let uri = path_to_uri(path).unwrap();
    assert_eq!(
        uri.as_str(),
        "file:///tmp/a%20b/ti%E1%BA%BFng%20vi%E1%BB%87t.prom"
    );
    assert_eq!(uri_to_path(&uri).unwrap(), path);
    let vscode: Uri = "file:///tmp/x%3Ay.prom".parse().unwrap();
    assert_eq!(uri_to_path(&vscode).unwrap(), Path::new("/tmp/x:y.prom"));
}

/// Time to check the selfhost project again after an edit to
/// `selfhost/parser.prom`, the largest prom file in the repository. Ignored
/// by default; run it in a release build:
///
/// ```sh
/// cargo test --release --lib lsp::tests::recheck_latency -- --ignored --nocapture
/// ```
#[test]
#[ignore]
fn recheck_latency() {
    let path = canonical(&repo().join("selfhost/parser.prom"));
    let text = std::fs::read_to_string(&path).unwrap() + "\n# edited\n";
    let overlay = |p: &Path| (p == path).then(|| text.clone());
    let root = canonical(&repo().join("selfhost"));
    let mut best = Duration::MAX;
    for _ in 0..10 {
        let t = std::time::Instant::now();
        let a = analyze(&root, &overlay);
        best = best.min(t.elapsed());
        assert!(a.diags.is_empty(), "{:?}", a.diags);
    }
    let a = analyze(&root, &overlay);
    let m = a
        .project
        .modules
        .iter()
        .position(|m| m.path == path)
        .unwrap();
    let li = LineIndex::new(&a.project.sources.get(a.project.modules[m].file).text);
    let t = std::time::Instant::now();
    let ix = Index::new(&a.project);
    let at = text.len() / 2;
    let _ = ix.hover(m, at);
    let _ = ix.definition(m, at);
    let _ = ix.completion(m, at, li.line_before(at));
    let _ = ix.symbols(m, &li);
    println!(
        "check selfhost (parser.prom: {} lines): {best:?}; hover + definition + completion + symbols: {:?}",
        text.lines().count(),
        t.elapsed()
    );
}
