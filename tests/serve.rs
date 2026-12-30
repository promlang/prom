//! `prom serve` (spec/serve.md), over real HTTP, with a stand-in provider:
//! a shell script that answers each question from a list.
#![cfg(unix)]

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

mod common;
use common::TempDir;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A fresh copy of an example whose questions go to the stand-in provider,
/// which answers `flow.step` with the JSON given for it after `delay` seconds.
fn project(name: &str, example: &str, answers: &[(&str, &str, f64)]) -> TempDir {
    let dir = TempDir::new(&format!("prom-serve-{name}"));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    for f in std::fs::read_dir(root().join("examples").join(example)).unwrap() {
        let f = f.unwrap().path();
        // Not a folder: `.prom-cache/`, left by another test's `prom check`.
        if f.is_file() {
            std::fs::copy(&f, dir.join(f.file_name().unwrap())).unwrap();
        }
    }
    std::fs::write(
        dir.join("prom.toml"),
        "[models.default]\nprovider = \"fake\"\nmodel = \"m1\"\n\n[models.fast]\nprovider = \"fake\"\nmodel = \"m0\"\n",
    )
    .unwrap();
    let mut script =
        String::from("#!/bin/sh\n[ \"$1\" = ready ] && exit 0\nreq=$(cat)\ncase \"$req\" in\n");
    for (step, answer, delay) in answers {
        script.push_str(&format!(
            "  *'\"step\":\"{step}\"'*) sleep {delay}; echo '{{\"answer\":{answer},\"usage\":{{\"input_tokens\":100,\"output_tokens\":7}}}}';;\n"
        ));
    }
    script.push_str("  *) echo '{\"error\":\"no answer for this step\"}';;\nesac\n");
    let exe = dir.join("bin/prom-provider-fake");
    std::fs::write(&exe, script).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

/// A running `prom serve`, stopped when dropped.
struct Server {
    child: Child,
    addr: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Start `prom serve <target> --port 0 ...` in `dir` and read the address
/// it prints.
fn serve(dir: &Path, target: &str, extra: &[&str], token: Option<&str>) -> Server {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_prom"));
    cmd.args(["serve", target, "--port", "0"])
        .args(extra)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .env("PROM_PROVIDERS", dir.join("bin"))
        .env("ANTHROPIC_API_KEY", "sk-fake-key-must-never-be-echoed")
        .env_remove("PROM_SERVE_TOKEN")
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(t) = token {
        cmd.env("PROM_SERVE_TOKEN", t);
    }
    let mut child = cmd.spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let addr = line
        .trim()
        .strip_prefix("listening on http://")
        .unwrap_or_else(|| panic!("{line}"))
        .to_string();
    Server { child, addr }
}

struct Response {
    status: u16,
    body: Value,
    text: String,
}

/// Send one raw request and read the whole response.
fn raw(addr: &str, request: &[u8]) -> Response {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    s.write_all(request).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    let text = String::from_utf8_lossy(&out).to_string();
    let status = text
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or_else(|| panic!("no status in {text:?}"));
    let body_text = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
    Response {
        status,
        body: serde_json::from_str(body_text).unwrap_or(Value::Null),
        text,
    }
}

fn request(addr: &str, method: &str, path: &str, body: Option<&str>, headers: &[&str]) -> Response {
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\n");
    for h in headers {
        req.push_str(h);
        req.push_str("\r\n");
    }
    if let Some(b) = body {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            b.len()
        ));
    }
    req.push_str("\r\n");
    req.push_str(body.unwrap_or(""));
    raw(addr, req.as_bytes())
}

fn get(addr: &str, path: &str) -> Response {
    request(addr, "GET", path, None, &[])
}

fn post(addr: &str, path: &str, body: &str) -> Response {
    request(addr, "POST", path, Some(body), &[])
}

const REPLY: &[(&str, &str, f64)] = &[
    ("reply.kind", "\"question\"", 0.0),
    ("reply.response", "\"Yes, size M is in stock.\"", 0.0),
];

#[test]
fn lists_the_flows_of_a_file_and_of_a_folder() {
    let dir = project("list", "reply", REPLY);
    let s = serve(&dir, "reply.prom", &[], None);
    let r = get(&s.addr, "/");
    assert_eq!(r.status, 200, "{}", r.text);
    assert_eq!(r.body["prom"], env!("CARGO_PKG_VERSION"));
    let flows = r.body["flows"].as_array().unwrap();
    assert_eq!(flows.len(), 1);
    assert_eq!(flows[0]["flow"], "reply");
    assert_eq!(flows[0]["path"], "/flows/reply");
    assert_eq!(flows[0]["inputs"][0]["name"], "message");
    assert_eq!(flows[0]["inputs"][0]["schema"], json!({"type": "string"}));
    assert_eq!(
        flows[0]["result"],
        json!({"anyOf": [{"type": "string"}, {"type": "null"}]})
    );

    let dir = project("list_folder", "support", &[]);
    let s = serve(&dir, ".", &[], None);
    let r = get(&s.addr, "/");
    assert_eq!(r.status, 200, "{}", r.text);
    let paths: Vec<&str> = r.body["flows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert!(paths.contains(&"/flows/support/handle"), "{paths:?}");
    assert!(paths.contains(&"/flows/billing/handle"), "{paths:?}");
    let handle = r.body["flows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "/flows/support/handle")
        .unwrap();
    let ticket = &handle["inputs"][0]["schema"];
    assert_eq!(ticket["type"], "object");
    assert_eq!(ticket["properties"]["subject"], json!({"type": "string"}));
    assert_eq!(
        handle["result"]["properties"]["escalate"]["type"],
        "boolean"
    );
    // A folder's flows are named with their module.
    let r = post(&s.addr, "/flows/handle", "{}");
    assert_eq!(r.status, 404, "{}", r.text);
}

#[test]
fn a_run_that_finishes_and_its_trace() {
    let dir = project("finish", "reply", REPLY);
    let s = serve(&dir, "reply.prom", &[], None);
    let r = post(
        &s.addr,
        "/flows/reply",
        r#"{"message": "Is size M in stock?"}"#,
    );
    assert_eq!(r.status, 200, "{}", r.text);
    assert_eq!(r.body["result"], "Yes, size M is in stock.");
    let id = r.body["trace"].as_str().unwrap();
    assert!(id.ends_with("Z-reply"), "{id}");
    assert!(
        dir.join(".prom-traces")
            .join(format!("{id}.json"))
            .is_file()
    );
    assert!(!r.text.contains("sk-fake-key"));

    let t = get(&s.addr, &format!("/traces/{id}"));
    assert_eq!(t.status, 200, "{}", t.text);
    assert_eq!(t.body["trace"], 1);
    assert_eq!(t.body["flow"], "reply");
    assert_eq!(t.body["inputs"]["message"], "Is size M in stock?");
    assert_eq!(t.body["outcome"]["kind"], "finished");
    assert_eq!(t.body["steps"].as_array().unwrap().len(), 2);
    assert!(!t.text.contains("sk-fake-key"));

    // The trace replays like one from `prom run`.
    let out = Command::new(env!("CARGO_BIN_EXE_prom"))
        .args(["replay", &format!(".prom-traces/{id}.json"), "--no-trace"])
        .current_dir(&dir)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    for bad in [
        "/traces/nothing",
        "/traces/..",
        "/traces/%2E%2E%2Fprom.toml",
    ] {
        assert_eq!(get(&s.addr, bad).status, 404, "{bad}");
    }
}

/// The answer cache is never used by `prom serve` unless the unsafe flag
/// asks for it.
#[test]
fn answers_are_reused_only_with_the_unsafe_flag() {
    let dir = project("reuse", "reply", &[("reply.kind", "\"spam\"", 0.0)]);
    let answers = dir.join(".prom-cache/answers");
    {
        let s = serve(&dir, "reply.prom", &["--no-trace"], None);
        for _ in 0..2 {
            let r = post(&s.addr, "/flows/reply", r#"{"message": "Win a prize"}"#);
            assert_eq!(r.status, 200, "{}", r.text);
        }
    }
    assert!(!answers.exists());

    let s = serve(&dir, "reply.prom", &["--unsafe-reuse-answers"], None);
    for _ in 0..2 {
        let r = post(&s.addr, "/flows/reply", r#"{"message": "Win a prize"}"#);
        assert_eq!(r.status, 200, "{}", r.text);
    }
    assert!(answers.is_dir());
    let r = post(&s.addr, "/flows/reply", r#"{"message": "Win a prize"}"#);
    let id = r.body["trace"].as_str().unwrap();
    let t = get(&s.addr, &format!("/traces/{id}"));
    assert_eq!(t.body["steps"][0]["from"], "cache", "{}", t.text);
}

#[test]
fn a_stop_is_422() {
    let dir = project("stop", "shop", &[("reply.kind", "\"other\"", 0.0)]);
    let s = serve(&dir, "shop.prom", &[], None);
    let r = post(
        &s.addr,
        "/flows/reply",
        r#"{"message": "Do you sell cars?"}"#,
    );
    assert_eq!(r.status, 422, "{}", r.text);
    assert_eq!(
        r.body["stop"],
        "Not about prices or orders: pass it to a person"
    );
    assert!(r.body["trace"].is_string());
}

/// Without `prom.toml`, a file is served beside files with errors it does
/// not use, whose flows are never lowered (spec/typed.md §6.64): two
/// branches of `together` that make one name (E0302) would not be sound.
#[test]
fn a_lone_file_is_served_beside_files_with_errors() {
    let dir = TempDir::new("prom-serve-beside");
    std::fs::write(
        dir.join("shout.prom"),
        "flow shout message as text, gives text:\n    finish with message + \"!\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("unsound.prom"),
        "flow f message as text, gives text:\n    together:\n        ask summary, answer is text:\n            Summarize.\n        set summary to \"again\"\n    finish with summary\n",
    )
    .unwrap();
    let s = serve(&dir, "shout.prom", &["--no-trace"], None);
    let r = post(&s.addr, "/flows/shout", r#"{"message": "hi"}"#);
    assert_eq!(r.status, 200, "{}", r.text);
    assert_eq!(r.body["result"], "hi!", "{}", r.text);
}

/// A flow with `gives text, optional` that ends with a plain `finish` has
/// no result: `null`, with status 200.
#[test]
fn no_result_is_null() {
    let dir = project("no_result", "reply", &[("reply.kind", "\"spam\"", 0.0)]);
    let s = serve(&dir, "reply.prom", &["--no-trace"], None);
    let r = post(&s.addr, "/flows/reply", r#"{"message": "Win a prize"}"#);
    assert_eq!(r.status, 200, "{}", r.text);
    assert!(r.body["result"].is_null(), "{}", r.text);
}

#[test]
fn bad_input_is_400_with_the_messages_of_prom_run() {
    let dir = project("bad", "reply", REPLY);
    let s = serve(&dir, "reply.prom", &["--no-trace"], None);
    let r = post(&s.addr, "/flows/reply", "{}");
    assert_eq!(r.status, 400, "{}", r.text);
    assert_eq!(r.body["error"], "flow `reply` needs input `message`");
    let r = post(&s.addr, "/flows/reply", "[1, 2]");
    assert_eq!(r.status, 400, "{}", r.text);
    assert!(
        r.body["error"]
            .as_str()
            .unwrap()
            .contains("must be a JSON object"),
        "{}",
        r.text
    );
    let r = post(&s.addr, "/flows/reply", "{not json");
    assert_eq!(r.status, 400, "{}", r.text);
    let r = post(&s.addr, "/flows/reply", r#"{"message": [1]}"#);
    assert_eq!(r.status, 400, "{}", r.text);
    assert!(
        r.body["error"]
            .as_str()
            .unwrap()
            .starts_with("input `message`: "),
        "{}",
        r.text
    );
    let r = post(&s.addr, "/flows/nothing", "{}");
    assert_eq!(r.status, 404, "{}", r.text);
    // JSON only: a form post from a web page is refused.
    let r = request(
        &s.addr,
        "POST",
        "/flows/reply",
        None,
        &["Content-Type: text/plain", "Content-Length: 2"],
    );
    assert_eq!(r.status, 415, "{}", r.text);
    // Another name for this computer is refused (DNS rebinding).
    let r = raw(&s.addr, b"GET / HTTP/1.1\r\nHost: evil.example:80\r\n\r\n");
    assert_eq!(r.status, 421, "{}", r.text);
    // With --no-trace there is no trace id and nothing to fetch.
    let r = post(&s.addr, "/flows/reply", r#"{"message": "Hi"}"#);
    assert_eq!(r.status, 200, "{}", r.text);
    assert_eq!(r.body["trace"], Value::Null);
    assert!(!dir.join(".prom-traces").exists());
}

#[test]
fn a_body_too_large_is_413_before_it_is_read() {
    let dir = project("large", "reply", REPLY);
    let s = serve(&dir, "reply.prom", &["--max-body", "1k"], None);
    let big = format!(r#"{{"message": "{}"}}"#, "x".repeat(4000));
    let r = post(&s.addr, "/flows/reply", &big);
    assert_eq!(r.status, 413, "{}", r.text);
    // Announced but never sent: refused at once.
    let started = Instant::now();
    let r = raw(
        &s.addr,
        format!(
            "POST /flows/reply HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: 1000000000\r\n\r\n",
            s.addr
        )
        .as_bytes(),
    );
    assert_eq!(r.status, 413, "{}", r.text);
    assert!(started.elapsed() < Duration::from_secs(10));
    let r = post(&s.addr, "/flows/reply", r#"{"message": "small"}"#);
    assert_eq!(r.status, 200, "{}", r.text);
}

#[test]
fn the_token_is_required_and_accepted() {
    let dir = project("token", "reply", REPLY);
    let s = serve(&dir, "reply.prom", &[], Some("s3cret-token"));
    assert_eq!(get(&s.addr, "/").status, 401);
    let wrong = request(&s.addr, "GET", "/", None, &["Authorization: Bearer nope"]);
    assert_eq!(wrong.status, 401);
    assert!(wrong.text.contains("WWW-Authenticate: Bearer"));
    assert!(!wrong.text.contains("s3cret"));
    let longer = request(
        &s.addr,
        "GET",
        "/",
        None,
        &["Authorization: Bearer s3cret-token-and-more"],
    );
    assert_eq!(longer.status, 401);
    let ok = request(
        &s.addr,
        "GET",
        "/",
        None,
        &["Authorization: Bearer s3cret-token"],
    );
    assert_eq!(ok.status, 200, "{}", ok.text);
    let run = request(
        &s.addr,
        "POST",
        "/flows/reply",
        Some(r#"{"message": "Hi"}"#),
        &["Authorization: Bearer s3cret-token"],
    );
    assert_eq!(run.status, 200, "{}", run.text);
    let id = run.body["trace"].as_str().unwrap();
    assert_eq!(get(&s.addr, &format!("/traces/{id}")).status, 401);
}

#[test]
fn requests_run_at_the_same_time() {
    // Each run asks two questions of 0.5 s each.
    let slow: &[(&str, &str, f64)] = &[
        ("reply.kind", "\"question\"", 0.5),
        ("reply.response", "\"Yes.\"", 0.5),
    ];
    let dir = project("concurrent", "reply", slow);
    let s = serve(&dir, "reply.prom", &["--workers", "8"], None);
    let started = Instant::now();
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let addr = s.addr.clone();
            std::thread::spawn(move || {
                post(
                    &addr,
                    "/flows/reply",
                    &format!(r#"{{"message": "Hi {i}"}}"#),
                )
            })
        })
        .collect();
    let mut ids = vec![];
    for h in handles {
        let r = h.join().unwrap();
        assert_eq!(r.status, 200, "{}", r.text);
        assert_eq!(r.body["result"], "Yes.");
        ids.push(r.body["trace"].as_str().unwrap().to_string());
    }
    // One after another would take 8 s.
    let took = started.elapsed();
    assert!(took < Duration::from_secs(5), "{took:?}");
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 8, "each run has its own trace");
    for id in &ids {
        let t = get(&s.addr, &format!("/traces/{id}"));
        assert_eq!(t.status, 200);
        assert_eq!(t.body["outcome"]["kind"], "finished");
    }
}

#[test]
fn a_run_that_takes_too_long_is_504() {
    let slow: &[(&str, &str, f64)] = &[
        ("reply.kind", "\"question\"", 1.5),
        ("reply.response", "\"Yes.\"", 0.0),
    ];
    let dir = project("timeout", "reply", slow);
    let s = serve(&dir, "reply.prom", &["--timeout", "1"], None);
    let r = post(&s.addr, "/flows/reply", r#"{"message": "Hi"}"#);
    assert_eq!(r.status, 504, "{}", r.text);
    let id = r.body["trace"].as_str().unwrap().to_string();
    // The run stops before its next question, and its trace says why.
    let deadline = Instant::now() + Duration::from_secs(10);
    let t = loop {
        let t = get(&s.addr, &format!("/traces/{id}"));
        if t.status == 200 || Instant::now() > deadline {
            break t;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(t.status, 200, "{}", t.text);
    assert_eq!(t.body["outcome"]["kind"], "error");
    assert!(
        t.body["outcome"]["message"]
            .as_str()
            .unwrap()
            .contains("--timeout"),
        "{}",
        t.text
    );
}

/// The flows, read by the front end written in prom (also `--selfhost`),
/// are listed as they were with the Rust front end (kept in
/// `tests/fixtures/golden/serve.txt`), and answer.
#[test]
fn the_front_end_written_in_prom_serves_the_same() {
    let dir = project("selfhost_list", "support", &[]);
    let listing = |extra: &[&str]| {
        let s = serve(&dir, ".", extra, None);
        let r = get(&s.addr, "/");
        assert_eq!(r.status, 200, "{}", r.text);
        r.body
    };
    let want = listing(&[]);
    // Without the version of prom, so a release does not change the hash.
    let mut shown = want.clone();
    shown.as_object_mut().unwrap().remove("prom");
    let shown = serde_json::to_string_pretty(&shown).unwrap();
    let failures = common::golden_hashes("serve.txt", &[("support listing".into(), shown)]);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(listing(&["--selfhost"]), want);

    let dir = project("selfhost_run", "reply", REPLY);
    for extra in [&[][..], &["--selfhost"]] {
        let s = serve(&dir, "reply.prom", extra, None);
        let r = post(
            &s.addr,
            "/flows/reply",
            r#"{"message": "Is size M in stock?"}"#,
        );
        assert_eq!(r.status, 200, "{extra:?}: {}", r.text);
        assert_eq!(r.body["result"], "Yes, size M is in stock.", "{extra:?}");
    }
}

/// The resident memory of a process, in kilobytes.
fn rss_kb(pid: u32) -> u64 {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}

/// PROM-47: requests whose JSON has ever new keys (field names) do not
/// grow the server's memory without bound: names read from data are not
/// all kept for the life of the process.
#[test]
fn fresh_keys_in_requests_do_not_grow_memory() {
    let dir = project("fresh_keys", "reply", REPLY);
    let s = serve(&dir, "reply.prom", &[], None);
    let mut n = 0;
    let mut send = |requests: usize| {
        for _ in 0..requests {
            let mut body = String::from(r#"{"junk": {"#);
            for k in 0..10_000 {
                if k > 0 {
                    body.push(',');
                }
                body.push_str(&format!(r#""a-fresh-field-name-{n:08}-{k:05}": 1"#));
            }
            body.push_str("}}");
            n += 1;
            // Read in full, then refused: `message` is missing.
            let r = post(&s.addr, "/flows/reply", &body);
            assert_eq!(r.status, 400, "{}", r.text);
        }
    };
    send(10);
    let warm = rss_kb(s.child.id());
    // 400,000 new names: about 40 MB if each were kept.
    send(40);
    let grown = rss_kb(s.child.id()).saturating_sub(warm);
    assert!(grown < 12_000, "memory grew by {grown} KB");
}

/// The whole reply to `request`, as bytes: status line, headers and body.
fn whole(addr: &str, request: &[u8]) -> String {
    raw(addr, request).text
}

/// The headers every reply has, after the status line.
fn headers(length: usize) -> String {
    format!(
        "Content-Type: application/json\r\nContent-Length: {length}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n"
    )
}

/// What the server written in prom (`selfhost/serve.prom`) answers, byte
/// for byte: one request per connection, `Connection: close` even when
/// the client asks to keep it, no chunks, and each request that is not
/// right with its status and message, as the server written in Rust
/// answered them.
#[test]
fn every_reply_byte_for_byte() {
    let dir = project("bytes", "reply", REPLY);
    let s = serve(
        &dir,
        "reply.prom",
        &["--max-body", "1k", "--no-trace"],
        None,
    );
    let a = s.addr.as_str();
    let host = format!("Host: {a}\r\n");
    let error = |status: &str, message: &str| {
        let body = json!({ "error": message }).to_string();
        format!("HTTP/1.1 {status}\r\n{}\r\n{body}", headers(body.len()))
    };
    let post = |extra: &str, body: &str| {
        format!(
            "POST /flows/reply HTTP/1.1\r\n{host}Content-Type: application/json\r\n{extra}Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    // Kept alive: answered, then closed all the same.
    let kept = whole(
        a,
        post("Connection: keep-alive\r\n", r#"{"message": "Hi"}"#).as_bytes(),
    );
    let body = r#"{"result":"Yes, size M is in stock.","trace":null}"#;
    assert_eq!(
        kept,
        format!("HTTP/1.1 200 OK\r\n{}\r\n{body}", headers(body.len()))
    );
    let cases: Vec<(String, String)> = vec![
        (
            format!(
                "POST /flows/reply HTTP/1.1\r\n{host}Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n"
            ),
            error(
                "411 Length Required",
                "send the body with a Content-Length, not in chunks",
            ),
        ),
        (
            format!("POST /flows/reply HTTP/1.1\r\n{host}Content-Length: 2\r\n\r\n{{}}"),
            error(
                "415 Unsupported Media Type",
                "send the inputs as JSON, with `Content-Type: application/json`",
            ),
        ),
        (
            post("Content-Length: 2\r\n", "{}"),
            error("400 Bad Request", "more than one Content-Length"),
        ),
        (
            format!(
                "POST /flows/reply HTTP/1.1\r\n{host}Content-Type: application/json\r\nContent-Length: +0002000\r\n\r\n"
            ),
            error(
                "413 Content Too Large",
                "the body is 2000 bytes; this server takes at most 1024 (--max-body)",
            ),
        ),
        (
            post("", "{\"message\""),
            error(
                "400 Bad Request",
                "the body is not JSON: EOF while parsing an object at line 1 column 10",
            ),
        ),
        (
            format!("GET /nowhere HTTP/1.1\r\n{host}\r\n"),
            error(
                "404 Not Found",
                "nothing here: GET / lists the flows, POST /flows/<flow> runs one",
            ),
        ),
        (
            format!(
                "POST /flows/a%22b\t HTTP/1.1\r\n{host}Content-Type: application/json\r\nContent-Length: 0\r\n\r\n"
            ),
            error(
                "404 Not Found",
                "no flow at /flows/a%22b\t; GET / lists the flows",
            ),
        ),
        (
            format!("DELETE /flows/reply HTTP/1.1\r\n{host}\r\n"),
            error(
                "405 Method Not Allowed",
                "DELETE is not used here; GET / lists the flows",
            ),
        ),
        (
            format!("POST /flows/%C3%28 HTTP/1.1\r\n{host}\r\n"),
            error("400 Bad Request", "the path is not valid UTF-8"),
        ),
        (
            "GET / HTTP/1.1\r\nHost: prom.example\r\n\r\n".to_string(),
            error(
                "421 Misdirected Request",
                "the Host header must name this computer (localhost or 127.0.0.1); set PROM_SERVE_TOKEN to serve other names",
            ),
        ),
        (
            format!("GET / HTTP/1.1\r\n{host}X: {}\r\n\r\n", "a".repeat(17_000)),
            error(
                "431 Request Header Fields Too Large",
                "the request line and headers are too long",
            ),
        ),
        (
            "GET / HTTP/2.0\r\n\r\n".to_string(),
            error("400 Bad Request", "this is not an HTTP request"),
        ),
        (
            format!("GET /traces/nope HTTP/1.1\r\n{host}\r\n"),
            error("404 Not Found", "this server keeps no traces (--no-trace)"),
        ),
    ];
    for (request, want) in cases {
        assert_eq!(whole(a, request.as_bytes()), want, "{request:?}");
    }
    // Not UTF-8 in a header.
    let mut bad = format!("GET / HTTP/1.1\r\n{host}X: ").into_bytes();
    bad.extend_from_slice(b"\xff\r\n\r\n");
    assert_eq!(
        whole(a, &bad),
        error("400 Bad Request", "the headers are not UTF-8")
    );
    // A connection that sends nothing gets nothing, and the next is
    // answered.
    drop(TcpStream::connect(a).unwrap());
    assert_eq!(get(a, "/").status, 200);
}
