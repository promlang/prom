//! The runtime and `prom test`, without calling any AI.

use prom::project;
use prom::runtime::{Ai, Answer, AskRequest, Engine, Halt, Runtime};
use prom::testing::{self, Outcome};
use prom::value::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

mod common;
use common::TempDir;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn outcomes(path: &Path) -> Vec<(String, Outcome)> {
    let (p, diags) = project::load(path);
    assert!(diags.is_empty(), "{diags:?}");
    testing::run_tests(&p, None)
        .into_iter()
        .map(|r| (r.name, r.outcome))
        .collect()
}

/// `<name>.prom` with `text`, in a folder of its own (removed when the
/// test is done with it).
fn temp_file(name: &str, text: &str) -> TempDir {
    let dir = TempDir::new(&format!("prom-run-{name}"));
    let f = dir.join(format!("{name}.prom"));
    std::fs::write(&f, text).unwrap();
    dir.at(f)
}

#[test]
fn example_tests_pass_offline() {
    for ex in [
        "examples/reply/reply.prom",
        "examples/shop/shop.prom",
        "examples/support",
        "examples/invoice",
        "examples/review/review.prom",
        "examples/email-triage/email-triage.prom",
        "examples/invoice-check/invoice-check.prom",
        "examples/moderation",
        "examples/faq-bot/faq-bot.prom",
    ] {
        for (name, outcome) in outcomes(&root().join(ex)) {
            assert!(
                matches!(outcome, Outcome::Pass | Outcome::Skipped(_)),
                "{ex}: test \"{name}\" -> {outcome:?}"
            );
        }
    }
}

const FLOW: &str = "flow f message as text, gives text:
    ask kind, answer is one of a, b:
        Classify.
    when kind is a:
        ask detail, answer is text:
            Explain.
        finish with detail
    otherwise:
        stop with \"not a\"
";

#[test]
fn wrong_path_fails() {
    let f = temp_file(
        "wrong_path",
        &format!(
            "{FLOW}\ntest \"t\":\n    message: \"x\"\n    pretend kind is a\n    pretend detail is \"d\"\n    expect steps: kind\n"
        ),
    );
    let got = outcomes(&f);
    assert!(
        matches!(&got[0].1, Outcome::Fail(why) if why.contains("actual steps:   kind, detail")),
        "{got:?}"
    );
}

#[test]
fn wrong_stop_message_fails() {
    let f = temp_file(
        "wrong_stop",
        &format!(
            "{FLOW}\ntest \"t\":\n    message: \"x\"\n    pretend kind is b\n    expect stop: \"something else\"\n"
        ),
    );
    let got = outcomes(&f);
    assert!(
        matches!(&got[0].1, Outcome::Fail(why) if why.contains("got \"not a\"")),
        "{got:?}"
    );
}

#[test]
fn missing_pretend_is_skipped_not_failed() {
    let f = temp_file(
        "skip",
        &format!(
            "{FLOW}\ntest \"t\":\n    message: \"x\"\n    pretend kind is a\n    expect steps: kind, detail\n"
        ),
    );
    let got = outcomes(&f);
    assert!(matches!(&got[0].1, Outcome::Skipped(_)), "{got:?}");
}

/// A stand-in for the AI that answers from a script and records what it saw.
struct Scripted {
    answers: Mutex<Vec<Value>>,
    seen: Mutex<Vec<(String, Vec<String>)>>,
}

impl Scripted {
    fn new(answers: Vec<Value>) -> Self {
        Scripted {
            answers: Mutex::new(answers),
            seen: Mutex::new(vec![]),
        }
    }
}

impl Ai for Scripted {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        self.seen.lock().unwrap().push((
            req.key.step.clone(),
            req.values.iter().map(|(n, _)| n.clone()).collect(),
        ));
        let v = self.answers.lock().unwrap().remove(0);
        Ok(Answer {
            value: req.schema.read(&v.to_json()).map_err(Halt::Error)?,
            usage: None,
            attempts: 1,
        })
    }
}

#[test]
fn each_question_sees_only_its_own_values() {
    let f = temp_file(
        "context",
        "flow f message as text and note as text, gives text:
    ask kind about message, answer is one of a, b:
        Classify.
    ask detail about kind and note, answer is text:
        Explain.
    finish with detail
",
    );
    let (p, _) = project::load(&f);
    let ai = Scripted::new(vec![Value::Text("a".into()), Value::Text("done".into())]);
    let mut rt = Runtime::new(&p, &ai);
    let flow = rt.flows(0)[0];
    let inputs = HashMap::from([
        ("message".to_string(), Value::Text("hi".into())),
        ("note".to_string(), Value::Text("n".into())),
    ]);
    let out = rt.run(0, flow, inputs).unwrap();
    assert_eq!(out, Value::Text("done".into()));
    assert_eq!(
        *ai.seen.lock().unwrap(),
        vec![
            ("kind".to_string(), vec!["message".to_string()]),
            (
                "detail".to_string(),
                vec!["kind".to_string(), "note".to_string()]
            )
        ]
    );
}

#[test]
fn a_choice_answer_outside_the_list_is_rejected() {
    let f = temp_file("reject", FLOW);
    let (p, _) = project::load(&f);
    let ai = Scripted::new(vec![Value::Text("zebra".into())]);
    let mut rt = Runtime::new(&p, &ai);
    let flow = rt.flows(0)[0];
    let err = rt
        .run(
            0,
            flow,
            HashMap::from([("message".to_string(), Value::Text("x".into()))]),
        )
        .unwrap_err();
    assert!(matches!(err, Halt::Error(e) if e.contains("not one of")));
}

/// Providers are separate programs; a stand-in script plays one here and
/// records the request it was sent.
#[cfg(unix)]
#[test]
fn providers_are_separate_programs() {
    use prom::provider::Providers;
    use std::os::unix::fs::PermissionsExt;
    let f = temp_file("provider", FLOW);
    let dir = f.parent().unwrap().to_path_buf();
    std::fs::write(
        f.with_file_name("prom.toml"),
        "[models.default]\nprovider = \"fake\"\nmodel = \"m1\"\n",
    )
    .unwrap();
    let fake = dir.join("prom-provider-fake");
    let log = dir.join("requests.jsonl");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\ncat >> {}\necho >> {}\necho '{{\"answer\":\"a\",\"usage\":{{\"input_tokens\":3,\"output_tokens\":2}}}}'\n",
            log.display(),
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (p, diags) = project::load(&f);
    assert!(diags.is_empty(), "{diags:?}");
    let ai = Providers::in_dirs(vec![dir]);
    let mut rt = Runtime::new(&p, &ai);
    let flow = rt.flows(0)[0];
    let out = rt
        .run(
            0,
            flow,
            HashMap::from([("message".to_string(), Value::Text("hi".into()))]),
        )
        .unwrap();
    // `kind` is the choice `a`, then `detail` is the text "a".
    assert_eq!(out, Value::Text("a".into()));

    let requests: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(requests.len(), 2);
    let first = &requests[0];
    assert_eq!(first["protocol"], 1);
    assert_eq!(first["model"], "m1");
    assert_eq!(first["step"], "f.kind");
    assert!(first["system"][1].as_str().unwrap().contains("Classify."));
    assert_eq!(
        first["schema"]["properties"]["answer"]["enum"],
        serde_json::json!(["a", "b"])
    );
}

#[test]
fn a_missing_provider_is_reported() {
    use prom::provider::Providers;
    let f = temp_file("no_provider", FLOW);
    let (p, _) = project::load(&f);
    let ai = Providers::in_dirs(vec![]);
    let mut rt = Runtime::new(&p, &ai);
    let flow = rt.flows(0)[0];
    let err = rt
        .run(
            0,
            flow,
            HashMap::from([("message".to_string(), Value::Text("x".into()))]),
        )
        .unwrap_err();
    assert!(
        matches!(&err, Halt::NeedsAi(e) if e.contains("no AI provider")),
        "{err:?}"
    );
}

/// A provider that always answers `zebra`, counting how often it was asked.
#[cfg(unix)]
fn zebra_run(name: &str, flow: &str) -> (Result<Value, Halt>, usize) {
    use prom::provider::Providers;
    use std::os::unix::fs::PermissionsExt;
    let f = temp_file(name, flow);
    let dir = f.parent().unwrap().to_path_buf();
    std::fs::write(
        f.with_file_name("prom.toml"),
        "[models.default]\nprovider = \"zebra\"\nmodel = \"m\"\n",
    )
    .unwrap();
    let log = dir.join("calls");
    let fake = dir.join("prom-provider-zebra");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\ncat >/dev/null\necho x >> {}\necho '{{\"answer\":\"zebra\"}}'\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (p, diags) = project::load(&f);
    assert!(diags.is_empty(), "{diags:?}");
    let ai = Providers::in_dirs(vec![dir]);
    let mut rt = Runtime::new(&p, &ai);
    let flow = rt.flows(0)[0];
    let out = rt.run(
        0,
        flow,
        HashMap::from([("message".to_string(), Value::Text("x".into()))]),
    );
    let calls = std::fs::read_to_string(&log).unwrap().lines().count();
    (out, calls)
}

#[cfg(unix)]
#[test]
fn otherwise_catches_an_answer_outside_the_list() {
    let (out, calls) = zebra_run(
        "zebra_otherwise",
        "flow f message as text, gives text:
    ask kind, answer is one of a, b:
        Classify.
    when kind is a:
        finish with \"a\"
    when kind is b:
        finish with \"b\"
    otherwise:
        finish with \"unknown\"
",
    );
    assert_eq!(out.unwrap(), Value::Text("unknown".into()));
    assert_eq!(calls, 1, "no retry when otherwise handles it");
}

#[cfg(unix)]
#[test]
fn without_otherwise_an_answer_outside_the_list_is_an_error() {
    let (out, calls) = zebra_run(
        "zebra_strict",
        "flow f message as text, gives text:
    ask kind, answer is one of a, b:
        Classify.
    when kind is a:
        finish with \"a\"
    when kind is b:
        finish with \"b\"
",
    );
    assert!(matches!(out, Err(Halt::Error(e)) if e.contains("not one of")));
    assert_eq!(calls, 3, "asked again before giving up");
}

#[test]
fn or_runs_one_branch_for_several_answers() {
    let f = temp_file(
        "when_or",
        "flow f message as text, gives text:
    ask kind, answer is one of a, b, c:
        Classify.
    when kind is a or b:
        finish with \"shared\"
    when kind is c:
        finish with \"own\"
",
    );
    let (p, diags) = project::load(&f);
    assert!(diags.is_empty(), "{diags:?}");
    for (answer, want) in [("a", "shared"), ("b", "shared"), ("c", "own")] {
        let ai = Scripted::new(vec![Value::Text(answer.into())]);
        let mut rt = Runtime::new(&p, &ai);
        let flow = rt.flows(0)[0];
        let out = rt
            .run(
                0,
                flow,
                HashMap::from([("message".to_string(), Value::Text("x".into()))]),
            )
            .unwrap();
        assert_eq!(out, Value::Text(want.into()), "answer {answer}");
    }
}

/// Answers by question name after a delay, so branches overlap in time.
struct Slow {
    delay_ms: HashMap<&'static str, u64>,
}

impl Ai for Slow {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        let step = req.key.step.as_str();
        std::thread::sleep(std::time::Duration::from_millis(
            *self.delay_ms.get(step).unwrap_or(&0),
        ));
        if step.starts_with("bad") {
            return Err(Halt::Error(format!("{step} failed")));
        }
        Ok(Answer {
            value: Value::text(format!("{step}!")),
            usage: None,
            attempts: 1,
        })
    }
}

const TOGETHER: &str = "flow f message as text, gives list of text:
    together:
        ask first, answer is text:
            One.
        ask second about message, answer is text:
            Two.
        set third to \"three\"
    finish with [first, second, third]
";

#[test]
fn together_runs_branches_at_the_same_time() {
    let f = temp_file("together", TOGETHER);
    let (p, diags) = project::load(&f);
    assert!(diags.is_empty(), "{diags:?}");
    // `first` is slower, yet results and the path follow the written order.
    let ai = Slow {
        delay_ms: HashMap::from([("first", 400), ("second", 300)]),
    };
    let mut rt = Runtime::new(&p, &ai);
    let flow = rt.flows(0)[0];
    let started = std::time::Instant::now();
    let out = rt
        .run(
            0,
            flow,
            HashMap::from([("message".to_string(), Value::Text("x".into()))]),
        )
        .unwrap();
    let took = started.elapsed().as_millis();
    assert_eq!(
        out,
        Value::list(vec![
            Value::Text("first!".into()),
            Value::Text("second!".into()),
            Value::Text("three".into()),
        ])
    );
    assert!(took < 650, "branches ran one after another ({took} ms)");
    let steps: Vec<&str> = rt.path.iter().map(|k| k.step.as_str()).collect();
    assert_eq!(steps, ["first", "second"]);
}

#[test]
fn together_reports_the_first_written_failure() {
    let f = temp_file(
        "together_fail",
        "flow f message as text, gives text:
    together:
        ask bad_one, answer is text:
            One.
        ask bad_two, answer is text:
            Two.
    finish with bad_one
",
    );
    let (p, _) = project::load(&f);
    // `bad_two` fails first in time; `bad_one` is written first and wins.
    let ai = Slow {
        delay_ms: HashMap::from([("bad_one", 300), ("bad_two", 0)]),
    };
    let mut rt = Runtime::new(&p, &ai);
    let flow = rt.flows(0)[0];
    let err = rt
        .run(
            0,
            flow,
            HashMap::from([("message".to_string(), Value::Text("x".into()))]),
        )
        .unwrap_err();
    assert_eq!(err, Halt::Error("bad_one failed".into()));
}

#[test]
fn together_works_with_pretend() {
    let f = temp_file(
        "together_test",
        &format!(
            "{TOGETHER}\ntest \"t\":\n    message: \"x\"\n    pretend first is \"a\"\n    pretend second is \"b\"\n    expect steps: first, second\n"
        ),
    );
    let got = outcomes(&f);
    assert!(matches!(got[0].1, Outcome::Pass), "{got:?}");
}

// ----- text, lists, files and recursion (advanced, spec §5.10) -----

/// Check `text` as a one-file project (it must be clean), then run `flow`
/// with `inputs`. No question is ever asked.
fn run_flow(name: &str, text: &str, flow: &str, inputs: &[(&str, Value)]) -> Result<Value, Halt> {
    let f = temp_file(name, text);
    run_flow_at(&f, flow, inputs)
}

fn run_flow_at(f: &Path, flow: &str, inputs: &[(&str, Value)]) -> Result<Value, Halt> {
    let (p, mut diags) = project::load(f);
    diags.extend(prom::selfhost::problems_of(&p));
    assert!(diags.is_empty(), "{diags:?}");
    let ai = Scripted::new(vec![]);
    let mut rt = Runtime::new(&p, &ai);
    let fd = rt.flow(0, flow).expect("flow exists");
    let inputs = inputs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    rt.run(0, fd, inputs)
}

fn text(s: &str) -> Value {
    Value::Text(s.into())
}

fn texts(items: &[&str]) -> Value {
    Value::list(items.iter().map(|s| text(s)).collect())
}

#[test]
fn text_builtins() {
    let out = run_flow(
        "text_builtins",
        "flow f t as text, gives list of text:
    set out to []
    add \"a\" + \"b\" to out
    add length of \"héllo\" as text to out
    add characters of \"héllo\" joined with \"-\" to out
    add characters 2 to 4 of \"prompt\" to out
    add characters 0 to 99 of \"prompt\" to out
    add \"[\" + characters 4 to 2 of \"prompt\" + \"]\" to out
    add (t starts with \"ke\") as text to out
    add (t ends with \"ue\") as text to out
    add (t contains \"y =\") as text to out
    add \"a,b,,c\" split by \",\" joined with \"|\" to out
    add lines of \"one\\ntwo\\nthree\" joined with \"|\" to out
    add \"[\" + \"  x y  \" trimmed + \"]\" to out
    add \"ĐƠN\" lowercased + \"abc\" uppercased to out
    add 1.5 as text + yes as text + no as text + -3 as text to out
    add (t split by \" \")[2] to out
    add (t split by \" \")[3] to out
    finish with out
",
        "f",
        &[("t", text("key = value"))],
    );
    assert_eq!(
        out.unwrap(),
        texts(&[
            "ab",
            "5",
            "h-é-l-l-o",
            "rom",
            "prompt",
            "[]",
            "yes",
            "yes",
            "yes",
            "a|b||c",
            "one|two|three",
            "[x y]",
            "đơnABC",
            "1.5yesno-3",
            "=",
            "value",
        ])
    );
}

#[test]
fn text_of_an_answer_and_number_of() {
    let flow = "flow f t as text, gives text:
    set n to t as number
    if n is not missing:
        finish with (n * 2) as text
    finish with \"not a number\"
";
    for (input, want) in [
        ("21", "42"),
        ("1_000", "2000"),
        ("-1.25", "-2.5"),
        ("1e5", "not a number"),
        (" 7", "not a number"),
        ("", "not a number"),
        ("abc", "not a number"),
    ] {
        let out = run_flow("number_of", flow, "f", &[("t", text(input))]);
        assert_eq!(out.unwrap(), text(want), "number_of({input:?})");
    }
    let out = run_flow(
        "text_of_choice",
        "kind is one of:
    small
    large
flow f k as kind, gives text:
    finish with \"size: \" + k as text
",
        "f",
        &[("k", text("large"))],
    );
    assert_eq!(out.unwrap(), text("size: large"));
}

#[test]
fn unicode_character_builtins() {
    let flow = "flow f t as text, gives list of text:
    set out to []
    for each c in characters of t:
        set kinds to \"\"
        if c is a letter:
            set kinds to kinds + \"L\"
        if c is a digit:
            set kinds to kinds + \"N\"
        if c is a mark:
            set kinds to kinds + \"M\"
        add c + \"=\" + kinds to out
    add (\"\" is a letter) as text + (\"abc\" is a letter) as text + (\"ab1\" is a letter) as text to out
    add (\"2024\" is a digit) as text to out
    add length of (t normalized) as text + \"/\" + length of t as text to out
    add (\"chu\" + character of 777) normalized to out
    add character of 65 + character of 7911 + \"[\" + character of 13 + \"]\" to out
    finish with out
";
    // a, the Arabic-Indic digit three, a combining hook above, CJK, `_`,
    // the superscript two, a space.
    let input = "a\u{663}\u{309}名_\u{b2} ";
    let out = run_flow("unicode_chars", flow, "f", &[("t", text(input))]);
    assert_eq!(
        out.unwrap(),
        texts(&[
            "a=L",
            "\u{663}=N",
            "\u{309}=M",
            "名=L",
            "_=",
            "\u{b2}=N",
            " =",
            "noyesno",
            "yes",
            "7/7",
            "chủ",
            "Aủ[\r]",
        ])
    );

    // Composing a decomposed name makes it shorter.
    let out = run_flow(
        "normalize",
        "flow f t as text, gives integer:\n    finish with length of (t normalized)\n",
        "f",
        &[("t", text("chu\u{309}_\u{111}e\u{302}\u{300}"))],
    );
    assert_eq!(out.unwrap(), Value::Int(6));

    // Decomposing gives each accent as its own character.
    let out = run_flow(
        "decompose",
        "flow f t as text, gives list of integer:\n    set d to t decomposed\n    set marks to 0\n    for each c in characters of d:\n        if c is a mark:\n            set marks to marks + 1\n    finish with [length of t, length of d, marks, length of (d normalized)]\n",
        "f",
        &[("t", text("chủ_đề"))],
    );
    assert_eq!(
        out.unwrap(),
        Value::list([6, 9, 3, 6].map(Value::Int).to_vec())
    );

    let flow = "flow f n as integer, gives text:\n    finish with character of n\n";
    for bad in [-1, 0xD800, 0x110000] {
        let err = run_flow("character_of", flow, "f", &[("n", Value::Int(bad))]).unwrap_err();
        assert!(
            matches!(&err, Halt::Error(e) if *e == format!("`character of`: {bad} is not the number of any Unicode character")),
            "{bad}: {err:?}"
        );
    }
}

#[test]
fn items_are_numbered_from_one() {
    let flow = "flow f i as integer, gives text:
    finish with [\"a\", \"b\"][i] + [\"a\", \"b\"][i]
";
    assert_eq!(
        run_flow("item_ok", flow, "f", &[("i", Value::Int(2))]).unwrap(),
        text("bb")
    );
    for i in [0, 3, -1] {
        let err = run_flow("item_bad", flow, "f", &[("i", Value::Int(i))]).unwrap_err();
        assert!(
            matches!(&err, Halt::Error(e) if *e == format!("there is no item {i}: the list has 2 items, numbered from 1 to 2")),
            "{err:?}"
        );
    }
}

#[test]
fn read_file_stays_inside_the_project() {
    let f = temp_file(
        "read_file",
        "flow f path as text, gives list of text:
    finish with lines of read file path
",
    );
    let dir = f.parent().unwrap();
    std::fs::create_dir_all(dir.join("data")).unwrap();
    std::fs::write(dir.join("data/words.txt"), "xin chào\r\nprom\n").unwrap();
    std::fs::write(dir.join("bad.bin"), [0xff, 0xfe, 0x00]).unwrap();
    let run = |path: &str| run_flow_at(&f, "f", &[("path", text(path))]);

    assert_eq!(run("data/words.txt").unwrap(), texts(&["xin chào", "prom"]));
    assert_eq!(
        run("./data/words.txt").unwrap(),
        texts(&["xin chào", "prom"])
    );
    for (path, why) in [
        ("../outside.txt", "no `..`"),
        ("data/../../outside.txt", "no `..`"),
        ("/etc/hosts", "not absolute"),
        ("data/nothing.txt", "no such file"),
        (
            "bad.bin",
            "`read file \"bad.bin\"`: the file is not text in UTF-8",
        ),
        ("", "empty"),
    ] {
        let err = run(path).unwrap_err();
        assert!(
            matches!(&err, Halt::Error(e) if e.contains(why)),
            "{path}: {err:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn read_file_does_not_follow_links_out_of_the_project() {
    let f = temp_file(
        "read_file_link",
        "flow f path as text, gives text:
    finish with read file path
",
    );
    let dir = f.parent().unwrap();
    let elsewhere = TempDir::new("prom-outside");
    let outside = elsewhere.join("outside.txt");
    std::fs::write(&outside, "secret").unwrap();
    let _ = std::fs::remove_file(dir.join("link.txt"));
    std::os::unix::fs::symlink(&outside, dir.join("link.txt")).unwrap();
    let err = run_flow_at(&f, "f", &[("path", text("link.txt"))]).unwrap_err();
    assert!(
        matches!(&err, Halt::Error(e) if e.contains("outside the project")),
        "{err:?}"
    );
}

const RECURSIVE: &str = "flow countdown n as integer, gives integer:
    if n <= 0:
        finish with 0
    set rest to run countdown with n: n - 1
    finish with rest + 1

flow reverse items as list of text and i as integer, gives list of text:
    if i > count of items:
        finish with []
    set rest to run reverse with i: i + 1
    finish with rest + [items[i]]

flow is_even n as integer, gives yes/no:
    if n is 0:
        finish with yes
    finish with run is_odd with n: n - 1

flow is_odd n as integer, gives yes/no:
    if n is 0:
        finish with no
    finish with run is_even with n: n - 1
";

/// A run that fails deep inside flows running each other leaves the
/// runtime as it was: the next run on it goes as deep as the first could.
#[test]
fn a_failed_deep_run_leaves_the_runtime_as_it_was() {
    let f = temp_file("deep_again", RECURSIVE);
    let (p, diags) = project::load(&f);
    assert!(diags.is_empty(), "{diags:?}");
    let ai = Scripted::new(vec![]);
    let mut rt = Runtime::new(&p, &ai);
    let fd = rt.flow(0, "countdown").expect("flow exists");
    let n = |n: i64| HashMap::from([("n".to_string(), Value::Int(n))]);
    for _ in 0..3 {
        let err = rt.run(0, fd, n(1000)).unwrap_err();
        assert!(
            matches!(&err, Halt::Error(e) if e.contains("more than 1000 levels")),
            "{err:?}"
        );
        assert_eq!(rt.run(0, fd, n(999)).unwrap(), Value::Int(999));
    }
}

const SHAPES: &str = "pair has:
    left: integer
    right: integer

flow total p as pair, gives integer:
    finish with p.left + p.right

flow changed, gives integer:
    set p to { left: 1, right: 2 }
    set q to p with left: 10
    set r to q with right: 20
    set total to run total with p: p
    set total_2 to run total with p: q
    set total_3 to run total with p: r
    finish with total + total_2 + total_3

flow wrong, gives integer:
    set p to { left: 1, right: 2 }
    set q to p with right: \"two\"
    finish with run total with p: q

flow alias, gives list of integer:
    set p to { left: 1, right: 2 }
    set q to p
    set p to p with left: p.left + p.right
    finish with [p.left, q.left]
";

/// A record changed with `with` keeps the shape of its type only when the
/// new value fits the field: a value of another type is still caught when
/// the record is given to a flow, and the record a name still holds never
/// changes.
#[test]
fn a_record_changed_with_with_is_checked_as_any_other() {
    let run = |flow: &str| run_flow("shapes", SHAPES, flow, &[]);
    assert_eq!(run("changed").unwrap(), Value::Int(45));
    let err = run("wrong").unwrap_err();
    assert!(
        matches!(&err, Halt::Error(e) if e.contains("input `p`") && e.contains("right")),
        "{err:?}"
    );
    assert_eq!(
        run("alias").unwrap(),
        Value::list(vec![Value::Int(3), Value::Int(1)])
    );
}

#[test]
fn a_flow_can_run_itself() {
    let count = |n: i64| run_flow("recursion", RECURSIVE, "countdown", &[("n", Value::Int(n))]);
    assert_eq!(count(500).unwrap(), Value::Int(500));
    // The outermost run is level 1, so 999 more levels still fit.
    assert_eq!(count(999).unwrap(), Value::Int(999));
    let err = count(1000).unwrap_err();
    assert!(
        matches!(&err, Halt::Error(e) if e.contains("more than 1000 levels")),
        "{err:?}"
    );

    let letters = texts(&["p", "r", "o", "m"]);
    let out = run_flow(
        "recursion",
        RECURSIVE,
        "reverse",
        &[("items", letters), ("i", Value::Int(1))],
    );
    assert_eq!(out.unwrap(), texts(&["m", "o", "r", "p"]));
}

#[test]
fn flows_can_run_each_other() {
    for (n, even) in [(0, true), (7, false), (600, true)] {
        let out = run_flow("mutual", RECURSIVE, "is_even", &[("n", Value::Int(n))]);
        assert_eq!(out.unwrap(), Value::Bool(even), "is_even({n})");
    }
}

#[test]
fn deep_runs_work_inside_together() {
    let out = run_flow(
        "together_deep",
        &format!(
            "{RECURSIVE}
flow both n as integer, gives integer:
    together:
        set a to run countdown
        set b to run countdown with n: 10
    finish with a + b
"
        ),
        "both",
        &[("n", Value::Int(900))],
    );
    assert_eq!(out.unwrap(), Value::Int(910));
}

#[test]
fn counting_loops_include_both_ends() {
    let flow = "flow f items as list of text and from as integer, gives list of text:
    set out to []
    for each n from from to count of items:
        add n as text + \"=\" + items[n] to out
    for each n from 3 to 2:
        add \"never\" to out
    finish with out
";
    let items = texts(&["a", "b", "c"]);
    let run = |from: i64| {
        run_flow(
            "for_range",
            flow,
            "f",
            &[("items", items.clone()), ("from", Value::Int(from))],
        )
    };
    assert_eq!(run(1).unwrap(), texts(&["1=a", "2=b", "3=c"]));
    assert_eq!(run(3).unwrap(), texts(&["3=c"]));
    assert_eq!(run(4).unwrap(), texts(&[]));
}

const REPEAT: &str = "flow doublings n as integer, gives integer:
    set steps to 0
    set x to 1
    repeat while x < n:
        set x to x * 2
        set steps to steps + 1
    finish with steps

flow forever, gives integer:
    set i to 0
    repeat while yes:
        set i to i + 1
    finish with i

flow first_big limit as integer, gives integer:
    set i to 1
    repeat while i < 100:
        if i * i > limit:
            finish with i
        set i to i + 1
    finish with -1
";

#[test]
fn repeat_while_runs_until_the_condition_is_no() {
    let run = |flow: &str, inputs: &[(&str, Value)]| run_flow("repeat", REPEAT, flow, inputs);
    assert_eq!(
        run("doublings", &[("n", Value::Int(1))]).unwrap(),
        Value::Int(0)
    );
    assert_eq!(
        run("doublings", &[("n", Value::Int(100))]).unwrap(),
        Value::Int(7)
    );
    // `finish` inside the loop ends the flow at once.
    assert_eq!(
        run("first_big", &[("limit", Value::Int(50))]).unwrap(),
        Value::Int(8)
    );
}

#[test]
fn repeat_while_stops_at_the_limit_from_prom_toml() {
    let f = temp_file("repeat_limit", REPEAT);
    std::fs::write(
        f.parent().unwrap().join("prom.toml"),
        "[project]\nname = \"limit\"\n\n[run]\nmax_repeat = 10\n",
    )
    .unwrap();
    let err = run_flow_at(&f, "forever", &[]).unwrap_err();
    assert!(
        matches!(&err, Halt::Error(e) if e.contains("line 11") && e.contains("ran 10 times") && e.contains("max_repeat")),
        "{err:?}"
    );
    // A loop that needs exactly the limit still finishes.
    assert_eq!(
        run_flow_at(&f, "first_big", &[("limit", Value::Int(99))]).unwrap(),
        Value::Int(10)
    );
}

#[test]
fn the_default_repeat_limit_is_a_million() {
    assert_eq!(project::Config::default().max_repeat, 1_000_000);
}

#[test]
fn when_on_text_and_numbers() {
    let flow = "flow kind c as text, gives text:
    when c is \"(\" or \"[\":
        finish with \"open\"
    when c is \")\":
        finish with \"close\"
    otherwise:
        finish with \"other\"

flow size n as number, gives text:
    set label to \"many\"
    when n is 0:
        set label to \"zero\"
    when n is -1 or 1.5:
        set label to \"odd one\"
    otherwise:
        set label to label + \"!\"
    finish with label
";
    for (c, want) in [("(", "open"), ("[", "open"), (")", "close"), ("x", "other")] {
        let out = run_flow("when_text", flow, "kind", &[("c", text(c))]);
        assert_eq!(out.unwrap(), text(want), "{c}");
    }
    for (n, want) in [
        (Value::Int(0), "zero"),
        (Value::Num(0.0), "zero"),
        (Value::Int(-1), "odd one"),
        (Value::Num(1.5), "odd one"),
        (Value::Int(7), "many!"),
    ] {
        let out = run_flow("when_number", flow, "size", &[("n", n.clone())]);
        assert_eq!(out.unwrap(), text(want), "{n}");
    }
}

#[test]
fn is_one_of_checks_membership() {
    let flow = "flow f c as text and n as integer, gives list of yes/no:
    set brackets to [\"(\", \"[\", \"{\"]
    set out to []
    add c is one of \"(\", \"[\", \"{\" to out
    add c is not one of \"(\", \"[\" to out
    add c is one of brackets to out
    add n is one of 1, 2.0, 3 to out
    add n is not one of [4, 5] to out
    add \"x\" contains \"y\" or (c is one of \"a\", \"{\") to out
    finish with out

flow g, gives text:
    ask kind, answer is one of question, complaint, spam:
        Classify.
    if kind is one of question, complaint:
        finish with \"reply\"
    finish with \"ignore\"
";
    let run = |c: &str, n: i64| {
        run_flow("one_of", flow, "f", &[("c", text(c)), ("n", Value::Int(n))]).unwrap()
    };
    let bools = |b: &[bool]| Value::list(b.iter().map(|b| Value::Bool(*b)).collect());
    assert_eq!(run("{", 2), bools(&[true, true, true, true, true, true]));
    assert_eq!(
        run("x", 5),
        bools(&[false, true, false, false, false, false])
    );

    let f = temp_file("one_of_choice", flow);
    let (p, diags) = project::load(&f);
    assert!(diags.is_empty(), "{diags:?}");
    for (answer, want) in [
        ("question", "reply"),
        ("complaint", "reply"),
        ("spam", "ignore"),
    ] {
        let ai = Scripted::new(vec![text(answer)]);
        let mut rt = Runtime::new(&p, &ai);
        let g = rt.flow(0, "g").unwrap();
        assert_eq!(rt.run(0, g, HashMap::new()).unwrap(), text(want));
    }
}

#[test]
fn add_takes_a_record_block() {
    let flow = "token has:
    kind: text
    col: integer

flow f t as text and seed as list of token, gives list of token:
    set found to seed
    add to found:
        kind: t
        col: count of found + 1
    set more to []
    add token to more:
        kind: t uppercased
        col: 9
    finish with found + more
";
    let tok = |k: &str, c: i64| {
        Value::record(
            [
                ("kind".to_string(), text(k)),
                ("col".to_string(), Value::Int(c)),
            ]
            .into_iter()
            .collect(),
        )
    };
    let out = run_flow(
        "add_block",
        flow,
        "f",
        &[("t", text("x")), ("seed", Value::list(vec![tok("a", 1)]))],
    );
    assert_eq!(
        out.unwrap(),
        Value::list(vec![tok("a", 1), tok("x", 2), tok("X", 9)])
    );
}

#[test]
fn list_builtins_first_last_and_part() {
    let flow =
        "flow f items as list of text and from as integer and to as integer, gives list of text:
    finish with [first of items, last of items] + characters (from) to to of items

flow empty items as list of text, gives text:
    finish with last of items
";
    let items = texts(&["p", "r", "o", "m"]);
    let run = |from: i64, to: i64| {
        run_flow(
            "list_part",
            flow,
            "f",
            &[
                ("items", items.clone()),
                ("from", Value::Int(from)),
                ("to", Value::Int(to)),
            ],
        )
        .unwrap()
    };
    assert_eq!(run(2, 3), texts(&["p", "m", "r", "o"]));
    assert_eq!(run(0, 99), texts(&["p", "m", "p", "r", "o", "m"]));
    assert_eq!(run(3, 2), texts(&["p", "m"]));
    let err = run_flow("list_part", flow, "empty", &[("items", texts(&[]))]).unwrap_err();
    assert!(
        matches!(&err, Halt::Error(e) if e.contains("the list is empty")),
        "{err:?}"
    );
}

#[test]
fn run_with_arguments_in_parentheses() {
    let flow = "flow f line as text and level as integer, gives list of yes/no:
    set out to []
    set size to run size with line: line
    if size <= level:
        add yes to out
    if run is_short with line: line:
        add yes to out
    set size to run size with line: line
    set ok to yes
    if not (size > level):
        set ok to run is_short with line: line + \"x\"
    add ok to out
    finish with out

flow size line as text, gives integer:
    finish with length of line

flow is_short line as text, gives yes/no:
    finish with length of line < 3
";
    let out = run_flow(
        "run_parens",
        flow,
        "f",
        &[("line", text("ab")), ("level", Value::Int(2))],
    );
    assert_eq!(
        out.unwrap(),
        Value::list(vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(false)
        ])
    );
}

#[test]
fn text_escapes_reach_the_value() {
    let out = run_flow(
        "escapes",
        "flow f, gives list of integer:\n    finish with [length of \"a\\r\\u{1F600}\", length of \"\\u{41}\\u{e9}\"]\n",
        "f",
        &[],
    );
    assert_eq!(
        out.unwrap(),
        Value::list(vec![Value::Int(3), Value::Int(2)])
    );
}

// ----- values are shared, but never changed through another name -----

fn ints(items: &[i64]) -> Value {
    Value::list(items.iter().map(|n| Value::Int(*n)).collect())
}

#[test]
fn add_to_a_list_is_not_seen_through_other_names() {
    let flow = "flow f, gives list of list of integer:
    set a to [1, 2]
    set b to a
    add 3 to b
    set c to b
    set c to c + [4]
    set d to c
    set c to c + [5]
    set e to [a]
    add 9 to a
    set grown to run grow with items: b
    finish with [a, b, c, d, first of e, grown]

flow grow items as list of integer, gives list of integer:
    set mine to items
    add 100 to mine
    set mine to mine + [200]
    finish with mine
";
    let out = run_flow("aliasing_lists", flow, "f", &[]);
    assert_eq!(
        out.unwrap(),
        Value::list(vec![
            ints(&[1, 2, 9]),
            ints(&[1, 2, 3]),
            ints(&[1, 2, 3, 4, 5]),
            ints(&[1, 2, 3, 4]),
            ints(&[1, 2]),
            ints(&[1, 2, 3, 100, 200]),
        ])
    );
}

#[test]
fn joining_text_is_not_seen_through_other_names() {
    let flow = "flow f, gives list of text:
    set a to \"ab\"
    set b to a
    set a to a + \"c\"
    set c to a
    set a to a + \"é\"
    set d to characters 2 to 3 of a
    set a to a + \"!\"
    finish with [a, b, c, d]
";
    let out = run_flow("aliasing_text", flow, "f", &[]);
    assert_eq!(out.unwrap(), texts(&["abcé!", "ab", "abc", "bc"]));
}

#[test]
fn for_each_walks_the_list_as_it_was() {
    let flow = "flow f, gives list of integer:
    set a to [1, 2, 3]
    for each n in a:
        add n * 10 to a
    finish with a
";
    let out = run_flow("for_each_snapshot", flow, "f", &[]);
    assert_eq!(out.unwrap(), ints(&[1, 2, 3, 10, 20, 30]));
}

/// Parts of text share the text they come from; positions in them still
/// count characters, not bytes.
#[test]
fn parts_of_parts_count_characters() {
    let flow = "flow f t as text, gives list of text:
    set out to []
    set all to lines of t
    for each line in all:
        add length of line as text + \":\" + characters 2 to 4 of line to out
    for each w in last of all split by \" \":
        add characters of characters 2 to 99 of w joined with \".\" to out
    set inner to characters 3 to 12 of t
    add characters 2 to 5 of inner to out
    add \"  ñà ñ \" trimmed + \"|\" + length of (\"  ñà ñ \" trimmed) as text to out
    add (characters 4 to 9 of t starts with \"é\") as text to out
    finish with out
";
    let out = run_flow(
        "parts_of_parts",
        flow,
        "f",
        &[("t", text("xyzéü\r\nαβγ δεζ ab"))],
    );
    assert_eq!(
        out.unwrap(),
        texts(&[
            "5:yzé",
            "10:βγ ",
            "β.γ",
            "ε.ζ",
            "b",
            "éü\r\n",
            "ñà ñ|4",
            "yes",
        ])
    );
}

/// Records the documents each question is given.
struct Documents(Mutex<Vec<(String, Vec<String>)>>);

impl Ai for Documents {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        let docs = req.documents.iter().map(|(_, text)| text.clone()).collect();
        self.0.lock().unwrap().push((req.key.step.clone(), docs));
        let v = if req.key.step == "kind" {
            Value::Text("price".into())
        } else {
            Value::Text("$4.25".into())
        };
        Ok(Answer {
            value: req.schema.read(&v.to_json()).map_err(Halt::Error)?,
            usage: None,
            attempts: 1,
        })
    }
}

#[test]
fn with_finds_a_document_next_to_a_lone_file() {
    // examples/shop: `with prices` finds prices.md, with no declaration.
    let (p, diags) = project::load(&root().join("examples/shop/shop.prom"));
    assert!(diags.is_empty(), "{diags:?}");
    let ai = Documents(Mutex::new(vec![]));
    let mut rt = Runtime::new(&p, &ai);
    let m = p.entry.unwrap();
    let flow = rt.flows(m)[0];
    let inputs = HashMap::from([("message".to_string(), Value::Text("Large latte?".into()))]);
    assert_eq!(
        rt.run(m, flow, inputs).unwrap(),
        Value::Text("$4.25".into())
    );
    let seen = ai.0.lock().unwrap();
    assert_eq!(seen[0], ("kind".to_string(), vec![]));
    assert_eq!(seen[1].0, "quote");
    assert!(seen[1].1.len() == 1 && seen[1].1[0].contains("Latte | $3.50 | $4.25"));
}

#[test]
fn integer_of_reads_whole_numbers() {
    let flow = "flow f t as text, gives text:
    set n to t as integer
    if n is not missing:
        finish with (n * 2) as text
    finish with \"not an integer\"
";
    for (input, want) in [
        ("21", "42"),
        ("-7", "-14"),
        ("1_000", "2000"),
        ("007", "14"),
        ("1.5", "not an integer"),
        ("2.0", "not an integer"),
        ("1e5", "not an integer"),
        ("_1", "not an integer"),
        ("1_", "not an integer"),
        (" 7", "not an integer"),
        ("", "not an integer"),
        ("-", "not an integer"),
        ("seven", "not an integer"),
        ("99999999999999999999", "not an integer"),
    ] {
        let out = run_flow("integer_of", flow, "f", &[("t", text(input))]);
        assert_eq!(out.unwrap(), text(want), "integer_of({input:?})");
    }
    let largest = "flow f, gives integer:
    set n to \"9_223_372_036_854_775_807\" as integer
    if n is not missing:
        finish with n
    finish with 0
";
    let out = run_flow("integer_of_largest", largest, "f", &[]);
    assert_eq!(out.unwrap(), Value::Int(i64::MAX));
}

#[test]
fn a_variable_that_starts_missing_gets_a_value_later() {
    let flow = "flow f words as list of text, gives text:
    set found to missing
    for each w in words:
        if found is missing and w starts with \"b\":
            set found to w
    if found is not missing:
        finish with \"found \" + found
    finish with \"none\"
";
    let out = run_flow(
        "starts_missing",
        flow,
        "f",
        &[("words", texts(&["a", "bc", "bd"]))],
    );
    assert_eq!(out.unwrap(), text("found bc"));
    let out = run_flow(
        "starts_missing_none",
        flow,
        "f",
        &[("words", texts(&["a"]))],
    );
    assert_eq!(out.unwrap(), text("none"));
}

/// A record given to a flow keeps the fields its input's type does not
/// declare (core.md §5.6), also inside other records and lists.
#[test]
fn records_keep_their_fields_through_flows() {
    let flow = "node has:
    kind: text
    line: integer
    note: text, optional

box has:
    inner: node
    all: list of node

flow f, gives list of node:
    set n to { kind: \"name\", line: 3, name: \"x\" }
    set same to run same with n: n
    set opened to run open with b: { inner: n, all: [n, n] }
    finish with [same, opened.inner, opened.all[2]]

flow same n as node, gives node:
    finish with n

flow open b as box, gives box:
    finish with b
";
    let out = run_flow("open_records", flow, "f", &[]).unwrap();
    // `note`, left out, stays left out (spec/typed.md §6.9).
    let want = serde_json::json!({"kind": "name", "line": 3, "name": "x"});
    assert_eq!(out.to_json(), serde_json::json!([want, want, want]));
}

#[test]
fn a_record_without_a_declared_field_still_stops_the_run() {
    let flow = "node has:
    kind: text
    line: integer

flow f, gives integer:
    set n to { kind: \"name\", name: \"x\" }
    finish with run line_of with n: n

flow line_of n as node, gives integer:
    finish with n.line
";
    let out = run_flow("closed_fields", flow, "f", &[]);
    assert_eq!(
        out,
        Err(Halt::Error("input `n`: node is missing `line`".into()))
    );
}

/// The AI's answers stay closed: a field the type does not declare is not
/// kept (structured outputs, core.md §6.2).
#[test]
fn answers_keep_only_declared_fields() {
    let flow = "pair has:
    a: integer

flow f, gives pair:
    ask p, answer is pair:
        Give a pair.
    finish with p
";
    let f = temp_file("closed_answers", flow);
    let (p, diags) = project::load(&f);
    assert!(diags.is_empty(), "{diags:?}");
    let answer = Value::from_json(&serde_json::json!({"a": 1, "b": 2}));
    let ai = Scripted::new(vec![answer]);
    let mut rt = Runtime::new(&p, &ai);
    let fd = rt.flow(0, "f").unwrap();
    let out = rt.run(0, fd, HashMap::new()).unwrap();
    assert_eq!(out.to_json(), serde_json::json!({"a": 1}));
}

/// A list given to a flow is checked once, then shared; a list changed
/// after that is checked again.
#[test]
fn a_list_changed_after_a_run_is_checked_again() {
    let flow = "node has:
    kind: text

flow f, gives integer:
    set items to [{ kind: \"a\" }]
    set total to 0
    for each n from 1 to 3:
        set size to run size with items: items
        set total to total + size
    add { other: \"b\" } to items
    set size to run size with items: items
    finish with total + size

flow size items as list of node, gives integer:
    finish with count of items
";
    let out = run_flow("checked_again", flow, "f", &[]);
    assert_eq!(
        out,
        Err(Halt::Error("input `items`: node is missing `kind`".into()))
    );
}

// ----- tables (core.md §5.12) -----

const TABLES: &str = "flow demo, gives text:
    set prices to table of number
    set prices[\"pear\"] to 2
    set prices[\"apple\"] to 30000
    set prices[\"Äpfel\"] to 1.5
    set prices[\"apple\"] to 30001
    remove \"pear\" from prices
    remove \"not there\" from prices
    set out to \"\"
    for each name in keys of prices:
        set p to prices[name]
        if p is not missing:
            set out to out + name + \"=\" + p as text + \";\"
    if prices[\"pear\"] is missing and prices has \"apple\" and not (prices has \"pear\"):
        set out to out + \"ok;\"
    finish with out + count of prices as text

flow aliasing, gives text:
    set a to table of integer
    set a[\"x\"] to 1
    set b to a
    set b[\"x\"] to 2
    set b[\"y\"] to 3
    remove \"x\" from a
    set c to b
    remove \"y\" from c
    set out to count of a as text + count of b as text + count of c as text
    set bx to b[\"x\"]
    if bx is not missing:
        set out to out + bx as text
    finish with out

flow total prices as table of number, gives number:
    set sum to 0.0
    for each k in keys of prices:
        set v to prices[k]
        if v is not missing:
            set sum to sum + v
    if sum > 4:
        stop with \"big\"
    finish with sum

flow nested, gives table of list of text:
    set t to table of list of text
    set t[\"b\"] to [\"z\"]
    set t[\"a\"] to [\"x\", \"y\"]
    finish with t

line has:
    key: text
    value: integer

flow from_records lines as list of line, gives table of integer:
    set t to table of integer
    for each l in lines:
        set t[l.key] to l.value
    finish with t

flow changed_by_another_flow, gives text:
    set t to table of integer
    set t[\"a\"] to 1
    set more to run grow with t: t
    finish with count of t as text + count of more as text

flow grow t as table of integer, gives table of integer:
    set mine to t
    set mine[\"b\"] to 2
    finish with mine
";

#[test]
fn tables_add_read_and_remove_keys() {
    let f = temp_file("tables", TABLES);
    // Keys come back in Unicode code point order: `Ä` (U+00C4) after `a`.
    assert_eq!(
        run_flow_at(&f, "demo", &[]).unwrap(),
        text("apple=30001;Äpfel=1.5;ok;2")
    );
    // A table is a JSON object, its keys in order.
    let out = run_flow_at(&f, "nested", &[]).unwrap();
    assert!(matches!(out, Value::Table(_)));
    assert_eq!(out.to_string(), r#"{"a":["x","y"],"b":["z"]}"#);
    let lines = Value::from_json(&serde_json::json!([
        {"key": "b", "value": 2},
        {"key": "a", "value": 1},
        {"key": "b", "value": 3},
    ]));
    let out = run_flow_at(&f, "from_records", &[("lines", lines)]).unwrap();
    assert_eq!(out.to_json(), serde_json::json!({"a": 1, "b": 3}));
}

/// After `set b to a`, changing `b` never changes `a`, and a flow given a
/// table cannot change the caller's.
#[test]
fn a_table_is_not_changed_through_other_names() {
    let f = temp_file("tables_aliasing", TABLES);
    assert_eq!(run_flow_at(&f, "aliasing", &[]).unwrap(), text("0212"));
    assert_eq!(
        run_flow_at(&f, "changed_by_another_flow", &[]).unwrap(),
        text("12")
    );
}

/// A JSON object (from `--input`, or a record written in a test) given
/// where a table is expected becomes a table, each value checked.
#[test]
fn objects_given_to_a_flow_become_tables() {
    let f = temp_file("tables_inputs", TABLES);
    let input = Value::from_json(&serde_json::json!({"a": 1, "b": 2.5}));
    assert_eq!(
        run_flow_at(&f, "total", &[("prices", input)]).unwrap(),
        Value::Num(3.5)
    );
    let bad = Value::from_json(&serde_json::json!({"a": "x"}));
    assert_eq!(
        run_flow_at(&f, "total", &[("prices", bad)]),
        Err(Halt::Error(
            "input `prices`: `a`: expected number, got \"x\"".into()
        ))
    );
    let f = temp_file(
        "tables_test_input",
        &format!(
            "{TABLES}
test \"big\" for total:
    prices:
        apple: 2
        pear: 3
    expect stop: \"big\"

test \"small\" for total:
    prices: {{ apple: 1 }}
    expect stop: \"big\"
"
        ),
    );
    let got = outcomes(&f);
    assert_eq!(got[0], ("big".to_string(), Outcome::Pass));
    assert!(matches!(&got[1].1, Outcome::Fail(_)), "{got:?}");
}

/// Record types that hold themselves, directly or through each other: a
/// flow takes one, builds one, and walks it, and a test gives one.
const TREES: &str = "stmt has:
    name: text
    body: list of stmt

section has:
    title: text
    parts: list of part

part has:
    text: text
    inside: section, optional

flow size s as stmt, gives integer:
    set n to 1
    for each c in s.body:
        set size to run size with s: c
        set n to n + size
    finish with n

flow names s as stmt, gives list of text:
    set out to [s.name]
    for each c in s.body:
        set names to run names with s: c
        set out to out + names
    finish with out

flow grow depth as integer, gives stmt:
    set body to []
    if depth > 0:
        add run grow with depth: depth - 1 to body
        add run grow with depth: depth - 1 to body
    finish with stmt:
        name: \"d\" + depth as text
        body: body

flow grown depth as integer, gives integer:
    set grow to run grow with depth: depth
    finish with run size with s: grow

flow titles s as section, gives list of text:
    set out to [s.title]
    for each p in s.parts:
        if p.inside is not missing:
            set titles to run titles with s: p.inside
            set out to out + titles
    finish with out

flow three s as stmt:
    set size to run size with s: s
    if size is 3:
        stop with \"three\"
    stop with \"not three\"

test \"a tree of three\" for three:
    s:
        name: \"a\"
        body: [{ name: \"b\", body: [{ name: \"c\", body: [] }] }]
    expect stop: \"three\"
";

#[test]
fn a_recursive_tree_is_walked() {
    let f = temp_file("recursive_tree", TREES);
    let tree = Value::from_json(&serde_json::json!({"name": "a", "body": [
        {"name": "b", "body": [{"name": "c", "body": []}]},
        {"name": "d", "body": []},
    ]}));
    assert_eq!(
        run_flow_at(&f, "size", &[("s", tree.clone())]).unwrap(),
        Value::Int(4)
    );
    assert_eq!(
        run_flow_at(&f, "names", &[("s", tree)]).unwrap(),
        texts(&["a", "b", "c", "d"])
    );
    // 1 + 2 + 4 + 8 + 16 records, built in prom and given back.
    assert_eq!(
        run_flow_at(&f, "grown", &[("depth", Value::Int(4))]).unwrap(),
        Value::Int(31)
    );
    let outline = Value::from_json(&serde_json::json!({"title": "1", "parts": [
        {"text": "x", "inside": {"title": "1.1", "parts": [
            {"text": "y", "inside": {"title": "1.1.1", "parts": []}},
        ]}},
        {"text": "z", "inside": null},
    ]}));
    assert_eq!(
        run_flow_at(&f, "titles", &[("s", outline)]).unwrap(),
        texts(&["1", "1.1", "1.1.1"])
    );
    // Deep inside, a record still has to have the shape of its type.
    let bad = Value::from_json(&serde_json::json!({"name": "a", "body": [
        {"name": "b", "body": [{"name": "c"}]},
    ]}));
    assert_eq!(
        run_flow_at(&f, "size", &[("s", bad)]),
        Err(Halt::Error(
            "input `s`: body: body: stmt is missing `body`".into()
        ))
    );
    let got = outcomes(&f);
    assert_eq!(got, [("a tree of three".to_string(), Outcome::Pass)]);
}

/// The type of the answer of the first line of flow `flow`, an `ask`, as
/// written (read from the prom parser's tree).
fn ask_answer(p: &project::Project, flow: &str) -> prom::decls::TypeName {
    let field = |v: &Value, name: &str| match v {
        Value::Record(r) => r.get(name).cloned().unwrap_or(Value::Missing),
        _ => Value::Missing,
    };
    let text = |v: &Value, name: &str| match field(v, name) {
        Value::Text(t) | Value::Choice(t) => t.as_str().to_string(),
        _ => String::new(),
    };
    let list = |v: &Value, name: &str| match field(v, name) {
        Value::List(items) => items.iter().cloned().collect::<Vec<_>>(),
        _ => vec![],
    };
    let source = p.sources.get(p.modules[0].file).text();
    let read = prom::selfhost::read_once(source).expect("read");
    let f = list(&field(&read, "tree"), "declarations")
        .into_iter()
        .find(|d| text(d, "kind") == "flow" && text(d, "name") == flow)
        .expect("the flow");
    let first = list(&f, "body").into_iter().next().expect("a line");
    assert_eq!(text(&first, "kind"), "ask", "the first line is an ask");
    prom::decls_read::type_name(&field(&first, "answer")).expect("a type")
}

const TRIAGE: &str = "flow triage email as text, gives text, optional:
    ask kind, answer is one of urgent, \"needs reply\", spam:
        Sort it.
    when kind is spam:
        finish
    when kind is urgent:
        ask draft, answer is text:
            Write an urgent reply.
    when kind is \"needs reply\":
        ask draft, answer is text:
            Write a reply.
    otherwise:
        stop with \"not sorted\"
    finish with \"Draft: \" + draft
";

/// `expect result` compares the result of the flow; `finish` without a
/// value in a flow with `gives ..., optional` gives `missing`; quoted
/// answers are used verbatim; two `ask draft` in branches that exclude each
/// other are one question for tests.
#[test]
fn expect_result_optional_results_and_quoted_answers() {
    let f = temp_file(
        "expect_result",
        &format!(
            "{TRIAGE}
test \"spam ends without a result\":
    email: \"Win!\"
    pretend kind is spam
    expect result: missing

test \"a quoted answer\":
    email: \"Can we talk?\"
    pretend kind is \"needs reply\"
    pretend draft is \"Sure\"
    expect steps: kind, draft
    expect result: \"Draft: Sure\"

test \"the other branch\":
    email: \"Help!\"
    pretend kind is urgent
    pretend draft is \"On it\"
    expect result: \"Draft: On it\"

test \"wrong result\":
    email: \"Help!\"
    pretend kind is urgent
    pretend draft is \"On it\"
    expect result: \"Draft: Later\"

test \"a stop is not a result\":
    email: \"?\"
    pretend kind is \"unclear\"
    expect result: missing
"
        ),
    );
    let got = outcomes(&f);
    assert_eq!(got[0].1, Outcome::Pass, "{got:?}");
    assert_eq!(got[1].1, Outcome::Pass, "{got:?}");
    assert_eq!(got[2].1, Outcome::Pass, "{got:?}");
    assert!(
        matches!(&got[3].1, Outcome::Fail(why)
            if why.contains("expected result: \"Draft: Later\"")
                && why.contains("actual result:   \"Draft: On it\"")),
        "{got:?}"
    );
    assert!(
        matches!(&got[4].1, Outcome::Fail(why) if why.contains("stopped with \"not sorted\"")),
        "{got:?}"
    );
}

/// Records are compared field by field, numbers by value, and an answer
/// equals text of the same spelling.
#[test]
fn expect_result_compares_records_field_by_field() {
    let f = temp_file(
        "expect_record",
        "invoice has:
    vendor: text
    total: number
    kind: text

flow check document as text, gives invoice:
    ask details, answer is invoice:
        Read it.
    finish with details

test \"same values\":
    document: \"x\"
    pretend details is invoice:
        vendor: \"ACME\"
        total: 62
        kind: \"paper\"
    expect result:
        vendor: \"ACME\"
        total: 62.0
        kind: \"paper\"

test \"one field differs\":
    document: \"x\"
    pretend details is { vendor: \"ACME\", total: 62, kind: \"paper\" }
    expect result: { vendor: \"ACME\", total: 63, kind: \"paper\" }
",
    );
    let got = outcomes(&f);
    assert_eq!(got[0].1, Outcome::Pass, "{got:?}");
    assert!(
        matches!(&got[1].1, Outcome::Fail(why) if why.contains("total: 63")),
        "{got:?}"
    );
}

/// The AI sees a quoted answer verbatim in the JSON Schema, and its answer
/// picks the `when` written with the same quoted text.
#[test]
fn quoted_answers_reach_the_ai_verbatim() {
    let f = temp_file("quoted_schema", TRIAGE);
    let (p, diags) = project::load(&f);
    assert!(diags.is_empty(), "{diags:?}");
    let none = Scripted::new(vec![]);
    let rt = Runtime::new(&p, &none);
    let flow = rt.flows(0)[0];
    let schema = rt.schema(0, &ask_answer(&p, "triage")).to_json_schema();
    assert_eq!(
        schema["enum"],
        serde_json::json!(["urgent", "needs reply", "spam"])
    );
    let ai = Scripted::new(vec![text("needs reply"), text("Sure")]);
    let mut rt = Runtime::new(&p, &ai);
    let out = rt.run(0, flow, HashMap::from([("email".to_string(), text("hi"))]));
    assert_eq!(out.unwrap(), text("Draft: Sure"));
    let ai = Scripted::new(vec![text("spam")]);
    let mut rt = Runtime::new(&p, &ai);
    let out = rt.run(0, flow, HashMap::from([("email".to_string(), text("hi"))]));
    assert_eq!(out.unwrap(), Value::Missing);
}

const STEPS: &str = "step is one of:
    question \"ask the AI\" has:
        name: text
        prompt: text, optional
    \"give up\" has:
        reason: text
    done

flow describe s as step, gives text:
    when s is question:
        finish with \"ask \" + s.name + \" \" + (s.prompt otherwise \"-\")
    when s is \"give up\":
        finish with \"give up: \" + s.reason
    when s is done:
        finish with \"done\"

flow next, gives step:
    ask choice, answer is step:
        Pick a step.
    finish with choice
";

/// A choice with fields: JSON `{\"kind\": ..., ...fields}`, `anyOf` closed
/// objects in the schema of an answer, narrowed by `when`.
#[test]
fn variant_records() {
    let f = temp_file("variants", STEPS);
    let (p, mut diags) = project::load(&f);
    diags.extend(prom::selfhost::problems_of(&p));
    assert!(diags.is_empty(), "{diags:?}");
    let none = Scripted::new(vec![]);
    let rt = Runtime::new(&p, &none);
    let next = rt.flow(0, "next").unwrap();
    let schema = rt.schema(0, &ask_answer(&p, "next")).to_json_schema();
    let any = schema["anyOf"].as_array().expect("anyOf");
    assert_eq!(any.len(), 3);
    assert_eq!(
        any[0]["properties"]["kind"],
        serde_json::json!({"type": "string", "const": "question", "description": "ask the AI"})
    );
    assert_eq!(
        any[0]["required"],
        serde_json::json!(["kind", "name", "prompt"])
    );
    assert_eq!(any[0]["additionalProperties"], serde_json::json!(false));
    assert_eq!(any[2]["required"], serde_json::json!(["kind"]));

    // The AI's answer is read with the option's fields, and nothing else.
    let answer =
        Value::from_json(&serde_json::json!({"kind": "give up", "reason": "too hard", "extra": 1}));
    let ai = Scripted::new(vec![answer]);
    let mut rt = Runtime::new(&p, &ai);
    let got = rt.run(0, next, HashMap::new()).unwrap();
    assert_eq!(
        got.to_json(),
        serde_json::json!({"kind": "give up", "reason": "too hard"})
    );
    // A value given as JSON takes the shape of the input.
    let describe = rt.flow(0, "describe").unwrap();
    for (input, want) in [
        (
            serde_json::json!({"kind": "question", "name": "kind"}),
            "ask kind -",
        ),
        (
            serde_json::json!({"kind": "give up", "reason": "r"}),
            "give up: r",
        ),
        (serde_json::json!({"kind": "done"}), "done"),
        (serde_json::json!("done"), "done"),
    ] {
        let out = rt.run(
            0,
            describe,
            HashMap::from([("s".to_string(), Value::from_json(&input))]),
        );
        assert_eq!(out.unwrap(), text(want), "{input}");
    }
    let bad = rt.run(
        0,
        describe,
        HashMap::from([(
            "s".to_string(),
            Value::from_json(&serde_json::json!({"kind": "question"})),
        )]),
    );
    assert!(
        matches!(&bad, Err(Halt::Error(e)) if e.contains("step.question is missing `name`")),
        "{bad:?}"
    );
}

#[test]
fn making_and_comparing_variant_records() {
    let src = format!(
        "{STEPS}
flow make, gives list of text:
    set all to [step.question {{ name: \"a\" }}, step.done, {{ kind: \"give up\", reason: \"r\" }}]
    add step.question:
        name: \"b\"
        prompt: \"p\"
    to all
    set out to []
    for each s in all:
        if s is done:
            add \"is done\" to out
        else if s is question and s.name is \"b\":
            add \"b, \" + (s.prompt otherwise \"-\") to out
        else:
            add run describe with s: s to out
    finish with out
"
    );
    // `add ... to` takes a record block only as `add to list:`; use a value.
    let src = src.replace(
        "    add step.question:\n        name: \"b\"\n        prompt: \"p\"\n    to all\n",
        "    set b to step.question:\n        name: \"b\"\n        prompt: \"p\"\n    add b to all\n",
    );
    let out = run_flow("make_variants", &src, "make", &[]).unwrap();
    assert_eq!(out, texts(&["ask a -", "is done", "give up: r", "b, p"]));
}

#[test]
fn record_update_copies() {
    let out = run_flow(
        "update",
        "walk has:
    ends: yes/no
    depth: integer

flow f, gives list of integer:
    set w to walk:
        ends: no
        depth: 1
    set v to w with depth: w.depth + 1, ends: yes
    set u to (v with depth: 10).depth
    finish with [w.depth, v.depth, u]
",
        "f",
        &[],
    );
    assert_eq!(
        out.unwrap(),
        Value::list(vec![Value::Int(1), Value::Int(2), Value::Int(10)])
    );
}

#[test]
fn sort_value_or_div_rem() {
    let out = run_flow(
        "sorting",
        "order has:
    id: text
    total: number

flow f, gives list of text:
    set out to []
    set orders to [{ id: \"a\", total: 3 }, { id: \"b\", total: 1.5 }, { id: \"c\", total: 3 }, { id: \"d\", total: -2 }]
    for each o in orders sorted by total:
        add o.id to out
    add [\"é\", \"z\", \"B\", \"a\", \"\"] sorted joined with \",\" to out
    for each n in [2.5, -1, 2, 10] sorted:
        add n as text to out
    for each n in orders sorted by id:
        add n.id to out
    set t to table of integer
    set t[\"x\"] to 4
    add ((t[\"x\"] otherwise 0) + (t[\"y\"] otherwise 0)) as text to out
    for each p in [[7, 2], [-7, 2], [7, -2], [-7, -2], [6, 3]]:
        add p[1] div p[2] as text + \" \" + p[1] mod p[2] as text to out
    finish with out
",
        "f",
        &[],
    );
    assert_eq!(
        out.unwrap(),
        texts(&[
            "d",
            "b",
            "a",
            "c",
            ",B,a,z,é",
            "-1",
            "2",
            "2.5",
            "10",
            "a",
            "b",
            "c",
            "d",
            "4",
            "3 1",
            "-4 1",
            "-4 -1",
            "3 -1",
            "2 0",
        ])
    );
    for (expr, want) in [
        (
            "1 div 0",
            "`a div b`: can't divide by zero (the number after `div` is 0)",
        ),
        (
            "1 mod 0",
            "`a mod b`: can't divide by zero (the number after `mod` is 0)",
        ),
    ] {
        let out = run_flow(
            "division_by_zero",
            &format!("flow f, gives integer:\n    finish with {expr}\n"),
            "f",
            &[],
        );
        assert_eq!(out, Err(Halt::Error(want.into())), "{expr}");
    }
    // `otherwise` works out its default only when it is needed.
    let out = run_flow(
        "lazy_default",
        "flow f, gives integer:\n    set t to table of integer\n    set t[\"a\"] to 1\n    finish with t[\"a\"] otherwise 1 div 0\n",
        "f",
        &[],
    );
    assert_eq!(out.unwrap(), Value::Int(1));
}

// ----- names, as the interpreter finds them (src/runtime/code.rs) -----

/// A loop item hides a variable of the same name only inside its loop, an
/// inner loop's item hides an outer one's, and `add` changes the variable.
#[test]
fn loop_items_hide_names_only_inside_their_loop() {
    let flow = "flow f, gives list of text:
    set out to []
    set x to \"outer\"
    for each x in [\"a\", \"b\"]:
        add x to out
        for each x in [\"c\"]:
            add x to out
        add x to out
    add x to out
    for each n from 1 to 2:
        for each n in [\"inner\"]:
            add n to out
        add n as text to out
    finish with out
";
    let out = run_flow("loop_names", flow, "f", &[]);
    assert_eq!(
        out.unwrap(),
        texts(&[
            "a", "c", "a", "b", "c", "b", "outer", "inner", "1", "inner", "2"
        ])
    );
}

/// Answers the value of the question's first value, as text.
struct Echo;

impl Ai for Echo {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        let (name, v) = &req.values[0];
        Ok(Answer {
            value: Value::text(format!("{}={v}", req.key.step) + &format!(" ({name})")),
            usage: None,
            attempts: 1,
        })
    }
}

/// The branches of `together` read the values from before the block in
/// place, loop items included, and a question without `about` sees the
/// loop item that hides an input of the same name.
#[test]
fn together_reads_the_names_around_it() {
    let f = temp_file(
        "together_names",
        "flow f message as text, gives list of text:
    set out to []
    set base to \"b\"
    for each message in [\"x\", \"y\"]:
        together:
            set first to message + base
            ask second, answer is text:
                Say something.
        add first + \" \" + second to out
    ask third, answer is text:
        Say something.
    add third to out
    finish with out
",
    );
    let (p, mut diags) = project::load(&f);
    diags.extend(prom::selfhost::problems_of(&p));
    assert!(diags.is_empty(), "{diags:?}");
    // On every engine: the typed ones read the loop item too.
    let engines = [Engine::Vm, Engine::Native];
    for (engine, in_order) in engines.into_iter().flat_map(|e| [(e, false), (e, true)]) {
        let mut rt = Runtime::new(&p, &Echo);
        rt.in_order = in_order;
        rt.engine = engine;
        let flow = rt.flow(0, "f").unwrap();
        let out = rt
            .run(0, flow, HashMap::from([("message".to_string(), text("m"))]))
            .unwrap();
        assert_eq!(
            out,
            texts(&[
                "xb second=x (message)",
                "yb second=y (message)",
                "third=m (message)"
            ]),
            "{engine:?}, in order: {in_order}"
        );
    }
}

/// A list checked as part of a record given to one flow is known to every
/// flow that takes the same type; once changed, it is checked again, even
/// inside a new record.
#[test]
fn a_list_inside_a_record_is_checked_again_once_changed() {
    let flow = "node has:
    kind: text

holder has:
    items: list of node

flow f, gives integer:
    set items to [{ kind: \"a\" }]
    set total to run size with h: { items: items }
    set size_too to run size_too with h: { items: items }
    set total to total + size_too
    add { other: \"b\" } to items
    set size to run size with h: { items: items }
    finish with total + size

flow size h as holder, gives integer:
    finish with count of h.items

flow size_too h as holder, gives integer:
    finish with count of h.items
";
    let out = run_flow("checked_inside", flow, "f", &[]);
    assert_eq!(
        out,
        Err(Halt::Error(
            "input `h`: items: node is missing `kind`".into()
        ))
    );
}

/// A record with fields its type does not declare keeps them when it is
/// given to flows again and again, inside a list, after it was checked.
#[test]
fn records_keep_their_fields_when_checked_once() {
    let flow = "node has:
    kind: text
    note: text, optional

flow f, gives list of node:
    set all to [{ kind: \"a\", extra: 1 }, { kind: \"b\", note: \"n\" }]
    for each n from 1 to 3:
        set all to run same with all: all
    finish with all

flow same all as list of node, gives list of node:
    finish with all
";
    let out = run_flow("open_checked_once", flow, "f", &[]).unwrap();
    assert_eq!(
        out.to_json(),
        serde_json::json!([
            {"kind": "a", "extra": 1},
            {"kind": "b", "note": "n"},
        ])
    );
}

/// A file loaded alone without `prom.toml`, beside a file with errors it
/// does not use (two branches of `together` make one name, E0302): the
/// tests of that file are not run and its flows do not run, they stop with
/// an error, on disk and in memory as the playground loads files
/// (spec/typed.md §6.64).
#[test]
fn a_module_a_run_does_not_lower_neither_runs_nor_is_tested() {
    let shout = "flow shout message as text, gives text:\n    finish with message + \"!\"\n\ntest \"shouts\":\n    message: \"hi\"\n    expect result: \"hi!\"\n";
    let unsound = "flow f message as text, gives text:\n    together:\n        ask summary, answer is text:\n            Summarize.\n        set summary to \"again\"\n    finish with summary\n\ntest \"never run\":\n    message: \"hi\"\n    pretend summary is \"s\"\n    expect result: \"s\"\n";
    let dir = temp_file("shout", shout);
    std::fs::write(dir.parent().unwrap().join("unsound.prom"), unsound).unwrap();
    let on_disk = prom::selfhost::load_cached(&dir, |_| String::new(), false);
    let in_memory =
        prom::selfhost::load_memory(&[("shout.prom", shout), ("unsound.prom", unsound)]);
    for (how, (p, doc)) in [("on disk", on_disk), ("in memory", in_memory)] {
        let doc = doc.unwrap();
        assert_eq!(doc["errors"], 0, "{how}");
        let names: Vec<String> = testing::run_tests(&p, None)
            .into_iter()
            .map(|r| {
                assert!(matches!(r.outcome, Outcome::Pass), "{how}: {:?}", r.outcome);
                r.name
            })
            .collect();
        assert_eq!(names, ["shouts"], "{how}");
        let m = p.modules.iter().position(|m| m.rel == "/unsound").unwrap();
        let ai = Scripted::new(vec![]);
        let mut rt = Runtime::new(&p, &ai);
        let f = rt.flow(m, "f").expect("flow exists");
        let given = HashMap::from([("message".to_string(), text("hi"))]);
        match rt.run(m, f, given) {
            Err(Halt::Error(e)) => assert!(e.contains("/unsound is not used"), "{how}: {e}"),
            other => panic!("{how}: {other:?}"),
        }
    }
}
