//! The runtime and `prom test`, without calling any AI.

use prom::project;
use prom::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use prom::testing::{self, Outcome};
use prom::value::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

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

fn temp_file(name: &str, text: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("prom-run-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join(format!("{name}.prom"));
    std::fs::write(&f, text).unwrap();
    f
}

#[test]
fn example_tests_pass_offline() {
    for ex in [
        "examples/reply/reply.prom",
        "examples/support",
        "examples/invoice",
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
    answers: Vec<Value>,
    seen: Vec<(String, Vec<String>)>,
}

impl Ai for Scripted {
    fn ask(&mut self, req: &AskRequest) -> Result<Answer, Halt> {
        self.seen.push((
            req.key.step.clone(),
            req.values.iter().map(|(n, _)| n.clone()).collect(),
        ));
        let v = self.answers.remove(0);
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
    let mut ai = Scripted {
        answers: vec![Value::Text("a".into()), Value::Text("done".into())],
        seen: vec![],
    };
    let mut rt = Runtime::new(&p, &mut ai);
    let flow = rt.flows(0)[0];
    let inputs = HashMap::from([
        ("message".to_string(), Value::Text("hi".into())),
        ("note".to_string(), Value::Text("n".into())),
    ]);
    let out = rt.run(0, flow, inputs).unwrap();
    assert_eq!(out, Value::Text("done".into()));
    assert_eq!(
        ai.seen,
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
    let mut ai = Scripted {
        answers: vec![Value::Text("zebra".into())],
        seen: vec![],
    };
    let mut rt = Runtime::new(&p, &mut ai);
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
    let mut ai = Providers::in_dirs(vec![dir]);
    let mut rt = Runtime::new(&p, &mut ai);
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
    let mut ai = Providers::in_dirs(vec![]);
    let mut rt = Runtime::new(&p, &mut ai);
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
    let mut ai = Providers::in_dirs(vec![dir]);
    let mut rt = Runtime::new(&p, &mut ai);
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
        let mut ai = Scripted {
            answers: vec![Value::Text(answer.into())],
            seen: vec![],
        };
        let mut rt = Runtime::new(&p, &mut ai);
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
