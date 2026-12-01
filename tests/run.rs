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

/// Claude Code is driven through its command line; a stand-in script plays it here.
#[cfg(unix)]
#[test]
fn claude_code_answers_are_read_and_checked() {
    use prom::claude_code::ClaudeCode;
    use std::os::unix::fs::PermissionsExt;
    let f = temp_file("claude_code", FLOW);
    let fake = f.with_file_name("fake-claude");
    std::fs::write(
        &fake,
        "#!/bin/sh\ncat >/dev/null\necho '{\"is_error\":false,\"structured_output\":{\"answer\":\"a\"},\"usage\":{\"input_tokens\":3,\"output_tokens\":2}}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (p, _) = project::load(&f);
    let mut ai = ClaudeCode {
        program: Some(fake.to_string_lossy().into()),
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
    // `kind` is the choice `a`, then `detail` is the text "a".
    assert_eq!(out, Value::Text("a".into()));
    assert_eq!(rt.trace.len(), 2);
}
