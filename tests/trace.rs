//! Trace files, `prom trace` and `prom replay` (spec/trace.md), with a
//! stand-in provider: a shell script that answers each question from a list.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A fresh folder with a copy of an example and a `prom.toml` that sends
/// every question to the stand-in provider `fake`.
fn project(name: &str, example: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("prom-trace-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    for f in std::fs::read_dir(root().join("examples").join(example)).unwrap() {
        let f = f.unwrap().path();
        std::fs::copy(&f, dir.join(f.file_name().unwrap())).unwrap();
    }
    std::fs::write(
        dir.join("prom.toml"),
        "[models.default]\nprovider = \"fake\"\nmodel = \"m1\"\n\n[models.fast]\nprovider = \"fake\"\nmodel = \"m0\"\n",
    )
    .unwrap();
    dir
}

/// The stand-in provider: answers `flow.step` with the JSON given for it,
/// waiting `delay` seconds first. It logs every call to `bin/calls`.
fn provider(dir: &Path, answers: &[(&str, &str, f64)]) {
    let log = dir.join("bin/calls");
    let mut script = format!(
        "#!/bin/sh\n[ \"$1\" = ready ] && exit 0\nreq=$(cat)\necho x >> '{}'\ncase \"$req\" in\n",
        log.display()
    );
    for (step, answer, delay) in answers {
        script.push_str(&format!(
            "  *'\"step\":\"{step}\"'*) sleep {delay}; echo '{{\"answer\":{answer},\"usage\":{{\"input_tokens\":100,\"output_tokens\":7}}}}';;\n"
        ));
    }
    script.push_str("  *) echo '{\"error\":\"no answer for this step\"}';;\nesac\n");
    let exe = dir.join("bin/prom-provider-fake");
    std::fs::write(&exe, script).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn calls(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("bin/calls"))
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

/// Run `prom` in `dir`, with the stand-in provider and a fake API key.
fn prom(dir: &Path, args: &[&str]) -> (Output, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_prom"))
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .env("PROM_PROVIDERS", dir.join("bin"))
        .env("ANTHROPIC_API_KEY", "sk-fake-key-must-never-be-saved")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    (out, stdout, stderr)
}

/// The trace files in `dir`, oldest first.
fn traces(dir: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = std::fs::read_dir(dir.join(".prom-traces"))
        .map(|d| d.map(|f| f.unwrap().path()).collect())
        .unwrap_or_default();
    all.sort();
    all
}

fn rel(p: &Path, dir: &Path) -> String {
    p.strip_prefix(dir).unwrap().display().to_string()
}

const REPLY: &[(&str, &str, f64)] = &[
    ("reply.kind", "\"question\"", 0.0),
    ("reply.response", "\"Yes, size M is in stock.\"", 0.0),
];

/// `prom run` for the reply example; returns the folder and its trace.
fn recorded_reply(name: &str) -> (PathBuf, PathBuf) {
    let dir = project(name, "reply");
    provider(&dir, REPLY);
    let (out, stdout, stderr) = prom(&dir, &["run", "reply.prom", "Is size M in stock?"]);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert_eq!(stdout, "Yes, size M is in stock.\n");
    assert!(stderr.contains("trace: .prom-traces/"), "{stderr}");
    let all = traces(&dir);
    assert_eq!(all.len(), 1);
    (dir, all[0].clone())
}

fn json(p: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

#[test]
fn a_run_writes_a_trace() {
    let (dir, file) = recorded_reply("writes");
    let name = file.file_name().unwrap().to_string_lossy().to_string();
    assert!(
        name.ends_with("Z-reply.json") && name.len() == "2026-12-01T14-03-22.123Z-reply.json".len(),
        "{name}"
    );
    let t = json(&file);
    assert_eq!(t["trace"], 1);
    assert_eq!(t["prom"], env!("CARGO_PKG_VERSION"));
    assert_eq!(t["file"], "reply.prom");
    assert_eq!(t["flow"], "reply");
    assert_eq!(t["inputs"]["message"], "Is size M in stock?");
    assert_eq!(t["outcome"]["kind"], "finished");
    assert_eq!(t["outcome"]["value"], "Yes, size M is in stock.");
    assert!(
        t["modules"][0]["hash"]
            .as_str()
            .unwrap()
            .starts_with("fnv1a64:")
    );
    let steps = t["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    let kind = &steps[0];
    assert_eq!(kind["module"], "/reply");
    assert_eq!(kind["step"], "kind");
    assert_eq!(kind["model"], "m1");
    assert_eq!(kind["provider"], "fake");
    assert_eq!(kind["answer"], "question");
    assert_eq!(kind["usage"]["input_tokens"], 100);
    assert_eq!(kind["attempts"], 1);
    assert_eq!(kind["source"], "ai");
    assert_eq!(kind["values"][0]["name"], "message");
    assert!(kind["prompt"].as_str().unwrap().contains("câu hỏi"));
    let system = kind["request"]["system"].as_array().unwrap();
    assert!(system[1].as_str().unwrap().contains("câu hỏi"));
    assert!(
        kind["request"]["input"]
            .as_str()
            .unwrap()
            .contains("Is size M in stock?")
    );
    assert_eq!(
        kind["request"]["schema"]["properties"]["answer"]["enum"],
        serde_json::json!(["question", "complaint", "spam"])
    );
    assert_eq!(t["totals"]["questions"], 2);
    assert_eq!(t["totals"]["output_tokens"], 14);

    // `--no-trace` writes nothing.
    let (out, _, stderr) = prom(&dir, &["run", "reply.prom", "Hi", "--no-trace"]);
    assert!(out.status.success(), "{stderr}");
    assert!(!stderr.contains("trace:"), "{stderr}");
    assert_eq!(traces(&dir).len(), 1);
}

#[test]
fn traces_never_contain_keys_or_environment_values() {
    let (dir, file) = recorded_reply("secrets");
    // Also a model that names the variable holding its key.
    std::fs::write(
        dir.join("prom.toml"),
        "[models.default]\nprovider = \"fake\"\nmodel = \"m1\"\napi_key = { env = \"ANTHROPIC_API_KEY\" }\n",
    )
    .unwrap();
    let (out, _, stderr) = prom(&dir, &["run", "reply.prom", "Hello"]);
    assert!(out.status.success(), "{stderr}");
    for f in [file, traces(&dir).pop().unwrap()] {
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(!text.contains("sk-fake-key"), "{text}");
        assert!(!text.contains("ANTHROPIC_API_KEY"), "{text}");
        assert!(
            !text.contains(&*std::env::temp_dir().to_string_lossy()),
            "{text}"
        );
    }
}

#[test]
fn replay_reproduces_the_run_without_the_ai() {
    let (dir, file) = recorded_reply("replay");
    let before = calls(&dir);
    let (out, stdout, stderr) = prom(&dir, &["replay", &rel(&file, &dir)]);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert_eq!(stdout, "Yes, size M is in stock.\n");
    assert!(
        stderr.contains("1. kind -> question  replayed, same request"),
        "{stderr}"
    );
    assert!(stderr.contains("outcome: the same as recorded"), "{stderr}");
    assert_eq!(calls(&dir), before, "no AI call");

    // The replay has its own trace, marked as replayed.
    let all = traces(&dir);
    assert_eq!(all.len(), 2);
    let t = json(&all[1]);
    assert_eq!(t["steps"][0]["source"], "replay");
    assert!(t["replay_of"].as_str().unwrap().ends_with(".json"));

    // `prom trace` shows what the AI saw.
    let (out, stdout, _) = prom(&dir, &["trace", &rel(&file, &dir)]);
    assert!(out.status.success());
    for want in [
        "1. kind",
        "Tin nhắn này của khách",
        "message: \"Is size M in stock?\"",
        "answer   \"question\"",
        "100 in / 7 out",
        "outcome  finished with \"Yes, size M is in stock.\"",
        "2 question(s), 200 in / 14 out tokens",
    ] {
        assert!(stdout.contains(want), "{want}\n{stdout}");
    }
    let (_, shown, _) = prom(&dir, &["replay", &rel(&file, &dir), "--show"]);
    assert_eq!(shown, stdout);

    // Usage problems.
    let (out, _, _) = prom(&dir, &["replay"]);
    assert_eq!(out.status.code(), Some(2));
    let (out, _, _) = prom(&dir, &["replay", "nothing.json"]);
    assert_eq!(out.status.code(), Some(2));
    let (out, _, stderr) = prom(&dir, &["trace", "reply.prom"]);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
}

/// Change the trace, then replay it.
fn edit_trace(file: &Path, change: impl Fn(&mut serde_json::Value)) {
    let mut t = json(file);
    change(&mut t);
    std::fs::write(file, serde_json::to_string_pretty(&t).unwrap()).unwrap();
}

#[test]
fn other_answers_in_the_trace_change_the_outcome() {
    let (dir, file) = recorded_reply("answers");
    edit_trace(&file, |t| {
        t["steps"][1]["answer"] = "Sorry, sold out.".into();
    });
    let (out, stdout, stderr) = prom(&dir, &["replay", &rel(&file, &dir), "--no-trace"]);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert_eq!(stdout, "Sorry, sold out.\n");
    assert!(
        stderr.contains("outcome differs: recorded finished with \"Yes, size M is in stock.\", now finished with \"Sorry, sold out.\""),
        "{stderr}"
    );

    // Another answer to the first question takes another path.
    edit_trace(&file, |t| {
        t["steps"][0]["answer"] = "spam".into();
    });
    let (out, _, stderr) = prom(&dir, &["replay", &rel(&file, &dir), "--no-trace"]);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "diverged: question 2 in the trace, `response` (flow `reply` in /reply), was not asked"
        ),
        "{stderr}"
    );
}

#[test]
fn a_new_question_in_the_program_is_a_divergence() {
    let (dir, file) = recorded_reply("diverge");
    let program = dir.join("reply.prom");
    let text = std::fs::read_to_string(&program).unwrap();
    let text = text.replace(
        "    when kind is question:\n",
        "    when kind is question:\n        ask tone, answer is one of warm, formal:\n            Which tone fits?\n",
    );
    std::fs::write(&program, text).unwrap();
    let (out, _, stderr) = prom(&dir, &["replay", &rel(&file, &dir), "--no-trace"]);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "diverged: `tone` (flow `reply` in /reply) is asked, but the trace has no answer for it"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("2. tone  not in the trace") || stderr.contains("not asked"),
        "{stderr}"
    );
    let (out, _, stderr) = prom(&dir, &["replay", &rel(&file, &dir), "--to-test"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("cannot make a test"), "{stderr}");
}

#[test]
fn a_changed_prompt_on_the_same_path_is_noted() {
    let (dir, file) = recorded_reply("changed");
    let program = dir.join("reply.prom");
    let text = std::fs::read_to_string(&program)
        .unwrap()
        .replace("thật ngắn gọn", "ngắn gọn");
    std::fs::write(&program, text).unwrap();
    let (out, _, stderr) = prom(&dir, &["replay", &rel(&file, &dir), "--no-trace"]);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "2. response -> \"Yes, size M is in stock.\"  replayed, request changed: system"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("note: the program changed since this trace was recorded (/reply)"),
        "{stderr}"
    );
}

/// Record a run, turn it into a test with `--to-test`, add the test to the
/// file, and check that `prom check` and `prom test --offline` accept it.
fn to_test(
    name: &str,
    example: &str,
    file: &str,
    run: &[&str],
    answers: &[(&str, &str, f64)],
) -> String {
    let dir = project(name, example);
    provider(&dir, answers);
    let mut args = vec!["run", file];
    args.extend(run);
    let (out, stdout, stderr) = prom(&dir, &args);
    assert!(
        out.status.success() || stderr.contains("stopped:"),
        "{stdout}{stderr}"
    );
    let trace = rel(&traces(&dir)[0], &dir);
    let (out, test, stderr) = prom(&dir, &["replay", &trace, "--to-test"]);
    assert!(out.status.success(), "{stderr}");
    let program = dir.join(file);
    let text = std::fs::read_to_string(&program).unwrap();
    std::fs::write(&program, format!("{text}\n{test}")).unwrap();
    let (out, stdout, stderr) = prom(&dir, &["check", file]);
    assert!(out.status.success(), "{test}\n{stdout}{stderr}");
    let (out, stdout, stderr) = prom(&dir, &["test", file, "--offline"]);
    assert!(out.status.success(), "{test}\n{stdout}{stderr}");
    let line = stdout
        .lines()
        .find(|l| l.contains("recorded run"))
        .unwrap_or_else(|| panic!("{stdout}"));
    assert!(line.starts_with("pass"), "{test}\n{stdout}");
    test
}

#[test]
fn to_test_makes_a_passing_offline_test() {
    let test = to_test(
        "to_test_reply",
        "reply",
        "reply.prom",
        &["Is size M in stock?"],
        REPLY,
    );
    assert!(test.starts_with("test \"recorded run 20"), "{test}");
    assert!(
        test.contains("    message: \"Is size M in stock?\"\n"),
        "{test}"
    );
    assert!(test.contains("    pretend kind is question\n"), "{test}");
    assert!(
        test.contains("    pretend response is \"Yes, size M is in stock.\"\n"),
        "{test}"
    );
    assert!(
        test.ends_with("    expect steps: kind, response\n"),
        "{test}"
    );

    // A run that stops becomes `expect stop`.
    let test = to_test(
        "to_test_stop",
        "reply",
        "reply.prom",
        &["Win a prize"],
        &[("reply.kind", "\"spam\"", 0.0)],
    );
    assert!(
        test.ends_with("    expect stop: \"Bỏ qua tin rác\"\n"),
        "{test}"
    );
}

#[test]
fn to_test_names_questions_in_other_files() {
    let test = to_test(
        "to_test_support",
        "support",
        "support.prom",
        &[
            "--input",
            r#"{"ticket": {"subject": "Refund", "body": "I was charged twice for order #1234"}}"#,
        ],
        &[
            ("handle.topic", "\"billing\"", 0.0),
            (
                "handle.assess",
                r#"{"eligible":true,"reason":"Charged twice","amount":300000}"#,
                0.0,
            ),
            (
                "handle.response",
                r#"{"message":"We will refund you.","escalate":false}"#,
                0.0,
            ),
        ],
    );
    assert!(test.contains("    pretend topic is billing\n"), "{test}");
    assert!(
        test.contains("    pretend billing.assess is { amount: 300000, eligible: yes, reason: \"Charged twice\" }\n"),
        "{test}"
    );
    assert!(
        test.contains("expect steps: topic, billing.assess, billing.response"),
        "{test}"
    );
    assert!(test.contains("    ticket: { body: "), "{test}");
}

#[test]
fn to_test_joins_answers_in_a_loop_with_then() {
    let invoice = r#"{"vendor":"B","tax_code":null,"lines":[{"description":"Paper","quantity":10,"unit_price":50000,"amount":500000},{"description":"License","quantity":1,"unit_price":2000000,"amount":2000000}],"subtotal":2500000,"vat":250000,"total":2750000}"#;
    let test = to_test(
        "to_test_invoice",
        "invoice",
        "invoice.prom",
        &["an invoice"],
        &[
            ("process.extracted", invoice, 0.0),
            ("process.account", "\"office\"", 0.0),
        ],
    );
    assert!(
        test.contains("    pretend account is office then office\n"),
        "{test}"
    );
    assert!(test.contains("tax_code: missing"), "{test}");
    assert!(
        test.contains("expect steps: extracted, account, account"),
        "{test}"
    );
}

const REVIEW: &[(&str, &str, f64)] = &[
    ("check.summary", "\"Not delivered yet\"", 0.4),
    ("check.mood", "\"upset\"", 0.0),
    ("check.topic", "\"delivery\"", 0.2),
];

#[test]
fn together_traces_keep_the_written_order_and_replay_the_same() {
    let dir = project("together", "review");
    provider(&dir, REVIEW);
    let (out, stdout, stderr) = prom(&dir, &["run", "review.prom", "Where is my order?"]);
    assert!(out.status.success(), "{stdout}{stderr}");
    let file = traces(&dir)[0].clone();
    let t = json(&file);
    let steps: Vec<&str> = t["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["step"].as_str().unwrap())
        .collect();
    // `mood` answered first, yet the trace keeps the written order.
    assert_eq!(steps, ["summary", "mood", "topic"]);
    for _ in 0..5 {
        let (out, again, stderr) = prom(&dir, &["replay", &rel(&file, &dir), "--no-trace"]);
        assert!(out.status.success(), "{stderr}");
        assert_eq!(again, stdout);
        assert!(
            stderr.contains("1. summary -> \"Not delivered yet\""),
            "{stderr}"
        );
        assert!(stderr.contains("3. topic -> delivery"), "{stderr}");
    }
    let test = to_test(
        "together_test",
        "review",
        "review.prom",
        &["Where is my order?"],
        REVIEW,
    );
    assert!(
        test.contains("expect steps: summary, mood, topic"),
        "{test}"
    );
}
