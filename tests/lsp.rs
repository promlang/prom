//! `prom lsp`, driven over stdio with JSON-RPC messages, the way an editor
//! drives it.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

mod common;
use common::TempDir;

const WAIT: Duration = Duration::from_secs(20);

struct Client {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    /// Notifications that came while waiting for something else.
    stash: Vec<Value>,
    next_id: i64,
}

impl Client {
    fn start() -> Client {
        Client::start_with(&[], Value::Null)
    }

    /// `prom lsp` with `args`, initialized with `options` as the client's
    /// `initializationOptions`.
    fn start_with(args: &[&str], options: Value) -> Client {
        Client::start_env(args, options, None)
    }

    /// [`Client::start_with`], with `PROM_FRONTEND` set to `frontend` (which
    /// once chose the Rust front end, and changes nothing now).
    fn start_env(args: &[&str], options: Value, frontend: Option<&str>) -> Client {
        let mut command = Command::new(env!("CARGO_BIN_EXE_prom"));
        if let Some(f) = frontend {
            command.env("PROM_FRONTEND", f);
        }
        let mut child = command
            .arg("lsp")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            loop {
                let mut len = None;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let line = line.trim_end();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(n) = line.strip_prefix("Content-Length: ") {
                        len = n.parse::<usize>().ok();
                    }
                }
                let mut body = vec![0; len.unwrap()];
                if r.read_exact(&mut body).is_err() {
                    return;
                }
                if tx.send(serde_json::from_slice(&body).unwrap()).is_err() {
                    return;
                }
            }
        });
        let mut c = Client {
            child,
            stdin,
            rx,
            stash: vec![],
            next_id: 1,
        };
        let init = c.request(
            "initialize",
            json!({"processId": null, "rootUri": null, "capabilities": {}, "initializationOptions": options}),
        );
        assert_eq!(init["serverInfo"]["name"], "prom");
        c.notify("initialized", json!({}));
        c
    }

    fn send(&mut self, v: Value) {
        let body = v.to_string();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        self.stdin.flush().unwrap();
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let msg = self.rx.recv_timeout(WAIT).expect("no answer from prom lsp");
            if msg["id"] == id {
                assert!(msg.get("error").is_none(), "{msg}");
                return msg["result"].clone();
            }
            self.stash.push(msg);
        }
    }

    /// The next diagnostics published for `uri`.
    fn diagnostics(&mut self, uri: &str) -> Vec<Value> {
        if let Some(i) = self.stash.iter().position(|m| {
            m["method"] == "textDocument/publishDiagnostics" && m["params"]["uri"] == uri
        }) {
            let m = self.stash.remove(i);
            return m["params"]["diagnostics"].as_array().unwrap().clone();
        }
        loop {
            let msg = self
                .rx
                .recv_timeout(WAIT)
                .unwrap_or_else(|_| panic!("no diagnostics for {uri}"));
            if msg["method"] == "textDocument/publishDiagnostics" && msg["params"]["uri"] == uri {
                return msg["params"]["diagnostics"].as_array().unwrap().clone();
            }
            self.stash.push(msg);
        }
    }

    fn open(&mut self, uri: &str, text: &str) {
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": uri, "languageId": "prom", "version": 1, "text": text}}),
        );
    }

    fn change(&mut self, uri: &str, version: i64, text: &str) {
        self.notify(
            "textDocument/didChange",
            json!({"textDocument": {"uri": uri, "version": version}, "contentChanges": [{"text": text}]}),
        );
    }

    fn at(&mut self, method: &str, uri: &str, line: u32, character: u32) -> Value {
        self.request(
            method,
            json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}}),
        )
    }

    fn stop(mut self) {
        self.request("shutdown", Value::Null);
        self.notify("exit", Value::Null);
        let status = self.child.wait().unwrap();
        assert!(status.success());
    }
}

/// A fresh folder with these files.
fn project(name: &str, files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new(&format!("prom-lsp-{name}"));
    for (n, t) in files {
        std::fs::write(dir.join(n), t).unwrap();
    }
    let canonical = prom::project::canonicalize(&dir).unwrap();
    dir.at(canonical)
}

/// A `file:` URI as editors write it: `file:///C:/x/y.prom` on Windows.
fn uri(path: &Path) -> String {
    if cfg!(windows) {
        format!("file:///{}", path.display().to_string().replace('\\', "/"))
    } else {
        format!("file://{}", path.display())
    }
}

/// Line and UTF-16 column of the first `needle` in `text`.
fn pos(text: &str, needle: &str) -> (u32, u32) {
    let at = text.find(needle).unwrap();
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line = text[..at].matches('\n').count() as u32;
    (line, text[line_start..at].encode_utf16().count() as u32)
}

#[test]
fn initialize() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_prom"))
        .arg("lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let body =
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"capabilities": {}}})
            .to_string();
    let mut stdin = child.stdin.take().unwrap();
    write!(stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    stdin.flush().unwrap();
    let mut r = BufReader::new(child.stdout.take().unwrap());
    let mut len = 0;
    loop {
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        if let Some(n) = line.trim_end().strip_prefix("Content-Length: ") {
            len = n.parse().unwrap();
        }
        if line.trim_end().is_empty() {
            break;
        }
    }
    let mut buf = vec![0; len];
    r.read_exact(&mut buf).unwrap();
    let v: Value = serde_json::from_slice(&buf).unwrap();
    assert_eq!(v["result"]["serverInfo"]["name"], "prom");
    let caps = &v["result"]["capabilities"];
    assert_eq!(caps["definitionProvider"], true);
    assert_eq!(caps["hoverProvider"], true);
    assert_eq!(caps["documentSymbolProvider"], true);
    assert!(caps["completionProvider"].is_object());
    assert_eq!(caps["textDocumentSync"]["change"], 1);
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn diagnostics_follow_unsaved_text() {
    let good = "flow greet name as text, gives text:\n    finish with \"Hi \" + name\n";
    let dir = project("diags", &[("hello.prom", good)]);
    let file = uri(&dir.join("hello.prom"));
    let mut c = Client::start();

    // The buffer has an error the file on disk does not have.
    let bad = "flow greet name as text, gives text:\n    finish with \"Hi \" + nobody\n";
    c.open(&file, bad);
    let d = c.diagnostics(&file);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0]["severity"], 1);
    assert_eq!(d[0]["source"], "prom");
    assert!(d[0]["code"].as_str().unwrap().starts_with('E'));
    assert!(d[0]["message"].as_str().unwrap().contains("nobody"));
    let (line, col) = pos(bad, "nobody");
    assert_eq!(
        d[0]["range"]["start"],
        json!({"line": line, "character": col})
    );
    assert_eq!(
        d[0]["range"]["end"],
        json!({"line": line, "character": col + "nobody".len() as u32})
    );

    // Fixing it in the editor clears the problem.
    c.change(&file, 2, good);
    assert_eq!(c.diagnostics(&file), Vec::<Value>::new());
    c.stop();
}

#[test]
fn utf16_positions() {
    // `ữ`, `ệ` are one UTF-16 unit each but three bytes; `😀` is two units.
    let text = "flow chào tên as text, gives text:\n    set lời to \"Xin chào 😀 bạn ữ\" + tên + ẩn_danh\n    finish with lời\n";
    let dir = project("utf16", &[("viet.prom", text)]);
    let file = uri(&dir.join("viet.prom"));
    let mut c = Client::start();
    c.open(&file, text);
    let d = c.diagnostics(&file);
    assert_eq!(d.len(), 1, "{d:?}");
    let (line, col) = pos(text, "ẩn_danh");
    assert_eq!(
        d[0]["range"]["start"],
        json!({"line": line, "character": col})
    );
    assert_eq!(
        d[0]["range"]["end"],
        json!({"line": line, "character": col + "ẩn_danh".encode_utf16().count() as u32})
    );
    // Counting characters would give 42 and bytes 53; UTF-16 units give 43.
    assert_eq!(col, 43);

    // Positions sent by the editor are read as UTF-16 too: hover on `tên`
    // after the emoji.
    let (line, col) = pos(text, "tên + ");
    let h = c.at("textDocument/hover", &file, line, col + 1);
    let value = h["contents"]["value"].as_str().unwrap();
    assert!(value.contains("tên: text"), "{value}");
    assert_eq!(h["range"]["start"], json!({"line": line, "character": col}));

    // Definition of `lời` in `finish with lời`.
    let (l2, c2) = pos(text, "lời\n");
    let def = c.at("textDocument/definition", &file, l2, c2);
    let (l1, c1) = pos(text, "lời to");
    assert_eq!(def["range"]["start"], json!({"line": l1, "character": c1}));
    c.stop();
}

const SUPPORT: &str = "\
ticket has:
    subject: text
    body: text  \"Nội dung khách gửi\"

reply has:
    message: text
    escalate: yes/no

flow handle ticket, gives reply:
    ask topic, answer is one of billing, bug, other, using fast:
        Đọc ticket và xác định nhóm vấn đề.
    when topic is billing:  hand over to billing.handle
    when topic is bug:      hand over to billing.handle
    otherwise:
        ask faq_reply, answer is reply, with faq:
            Trả lời dựa trên FAQ.
        finish with faq_reply

test \"billing goes to billing\":
    ticket:
        subject: \"Hoàn tiền\"
        body: \"Trừ tiền 2 lần\"
    pretend topic is billing
    pretend billing.assess is reply:
        message: \"ok\"
        escalate: no
    expect steps: topic, billing.assess
";

const BILLING: &str = "\
flow handle ticket, gives reply:
    ask assess about ticket, answer is reply:
        Decide.
    finish with assess
";

/// `prom lsp` reads and checks with the front end written in prom: what it
/// publishes and answers, edit after edit, is what it did with the Rust
/// front end (kept in `tests/fixtures/golden/lsp.txt`), and the same with
/// `--selfhost`, the settings `"selfhost": true` and `"selfhost": false`,
/// and `PROM_FRONTEND=rust`, which once chose a front end and change
/// nothing now.
#[test]
fn the_front_end_written_in_prom_answers_the_same() {
    let good = "flow greet name as text, gives text:\n    finish with \"Hi \" + name\n";
    let edits = [
        "flow greet name as text, gives text:\n    finish with \"Hi \" + nobody\n",
        "flow greet name as text, gives text:\n    finish with \"Hi \" +\n",
        "flow greet name as text, gives text:\n    finish with \"Hi \n",
        good,
    ];
    let mut seen = vec![];
    let runs = [
        (vec![], Value::Null, None),
        (vec!["--selfhost"], Value::Null, None),
        (vec![], json!({"selfhost": true}), None),
        (vec![], json!({"selfhost": false}), None),
        (vec![], Value::Null, Some("rust")),
    ];
    for (i, (args, options, frontend)) in runs.iter().enumerate() {
        let dir = project(&format!("front-{i}"), &[("hello.prom", good)]);
        let file = uri(&dir.join("hello.prom"));
        let mut c = Client::start_env(args, options.clone(), *frontend);
        let mut got = vec![];
        c.open(&file, edits[0]);
        got.push(json!(c.diagnostics(&file)));
        for (v, text) in edits.iter().enumerate().skip(1) {
            c.change(&file, v as i64 + 1, text);
            got.push(json!(c.diagnostics(&file)));
        }
        let (l, col) = pos(good, "name\n");
        got.push(c.at("textDocument/hover", &file, l, col + 1));
        got.push(c.at("textDocument/documentSymbol", &file, 0, 0));
        c.stop();
        // The folder's address, which is each run's own, written `<dir>`.
        let shown = serde_json::to_string_pretty(&got)
            .unwrap()
            .replace(&uri(&dir), "<dir>");
        seen.push((got, shown));
    }
    assert!(seen[0].0[0].as_array().is_some_and(|d| !d.is_empty()));
    assert!(seen[0].0[4].is_object(), "{:?}", seen[0].0[4]);
    let failures = common::golden_hashes("lsp.txt", &[("hello edits".into(), seen[0].1.clone())]);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    for (i, (args, options, frontend)) in runs.iter().enumerate().skip(1) {
        assert_eq!(
            seen[0].1, seen[i].1,
            "prom lsp {args:?}, {options}, PROM_FRONTEND={frontend:?}"
        );
    }
}

/// The support project, in a folder of its own for each test that uses it,
/// since tests run at the same time.
fn support() -> (TempDir, Client, String) {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = project(
        &format!("support-{n}"),
        &[
            ("prom.toml", "[project]\nname = \"support\"\n"),
            ("support.prom", SUPPORT),
            ("billing.prom", BILLING),
            ("faq.md", "# FAQ\n"),
        ],
    );
    let file = uri(&dir.join("support.prom"));
    let mut c = Client::start();
    c.open(&file, SUPPORT);
    let d = c.diagnostics(&file);
    assert_eq!(d, Vec::<Value>::new());
    (dir, c, file)
}

#[test]
fn definition() {
    let (dir, mut c, file) = support();

    // `hand over to billing.handle` -> billing.prom.
    let (l, col) = pos(SUPPORT, "billing.handle");
    let def = c.at("textDocument/definition", &file, l, col + 9);
    assert_eq!(def["uri"], uri(&dir.join("billing.prom")));
    assert_eq!(def["range"]["start"], json!({"line": 0, "character": 5}));

    // `with faq` -> faq.md.
    let (l, col) = pos(SUPPORT, "with faq");
    let def = c.at("textDocument/definition", &file, l, col + 6);
    assert_eq!(def["uri"], uri(&dir.join("faq.md")));

    // `answer is reply` -> the record type.
    let (l, col) = pos(SUPPORT, "answer is reply");
    let def = c.at("textDocument/definition", &file, l, col + 11);
    let (tl, tc) = pos(SUPPORT, "reply has");
    assert_eq!(def["range"]["start"], json!({"line": tl, "character": tc}));

    // `when topic` -> the question.
    let (l, col) = pos(SUPPORT, "when topic");
    let def = c.at("textDocument/definition", &file, l, col + 6);
    let (ql, qc) = pos(SUPPORT, "topic, answer");
    assert_eq!(def["range"]["start"], json!({"line": ql, "character": qc}));

    // The `ticket` input of a test -> the flow's input.
    let (l, col) = pos(SUPPORT, "    ticket:\n        subject: \"H");
    let def = c.at("textDocument/definition", &file, l, col + 5);
    let (il, ic) = pos(SUPPORT, "ticket, gives");
    assert_eq!(def["range"]["start"], json!({"line": il, "character": ic}));
    c.stop();
}

#[test]
fn hover() {
    let (_dir, mut c, file) = support();
    let (l, col) = pos(SUPPORT, "when topic");
    let h = c.at("textDocument/hover", &file, l, col + 6);
    let v = h["contents"]["value"].as_str().unwrap();
    assert!(v.contains("one of billing, bug, other"), "{v}");

    let (l, col) = pos(SUPPORT, "billing.handle");
    let h = c.at("textDocument/hover", &file, l, col + 9);
    let v = h["contents"]["value"].as_str().unwrap();
    assert!(v.contains("flow handle ticket, gives reply"), "{v}");

    // A question whose answer is a record shows the record's fields.
    let (l, col) = pos(SUPPORT, "faq_reply, answer");
    let h = c.at("textDocument/hover", &file, l, col + 1);
    let v = h["contents"]["value"].as_str().unwrap();
    assert!(v.contains("escalate: yes/no"), "{v}");

    // Nothing to say about a keyword.
    let (l, col) = pos(SUPPORT, "otherwise");
    assert_eq!(c.at("textDocument/hover", &file, l, col + 1), Value::Null);
    c.stop();
}

#[test]
fn symbols() {
    let (_dir, mut c, file) = support();
    let syms = c.request(
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": file}}),
    );
    let names: Vec<&str> = syms
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["ticket", "reply", "handle", "billing goes to billing"]
    );
    let flow = &syms[2];
    assert_eq!(flow["kind"], 12); // Function
    let qs: Vec<&str> = flow["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(qs, ["topic", "faq_reply"]);
    c.stop();
}

#[test]
fn completion() {
    let (_dir, mut c, file) = support();
    // Type `when topic is ` on a new line in the flow.
    let edited = SUPPORT.replace("    otherwise:\n", "    when topic is \n    otherwise:\n");
    c.change(&file, 2, &edited);
    let (l, col) = pos(&edited, "when topic is \n");
    let items = c.at(
        "textDocument/completion",
        &file,
        l,
        col + "when topic is ".len() as u32,
    );
    let labels: Vec<&str> = items
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["billing", "bug", "other"]);
    c.stop();
}

#[test]
fn lone_file_rule() {
    // No prom.toml: opening main.prom reports on main.prom and helper.prom
    // (which it uses), not on the broken file next to them.
    let main = "flow main message as text, gives text:\n    set r to run helper.shout\n    finish with r\n";
    let dir = project(
        "lone",
        &[
            ("main.prom", main),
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
    let mut c = Client::start();
    let file = uri(&dir.join("main.prom"));
    c.open(&file, main);
    assert_eq!(c.diagnostics(&file), Vec::<Value>::new());

    // Go to definition works across the folder.
    let (l, col) = pos(main, "helper.shout");
    let def = c.at("textDocument/definition", &file, l, col + 8);
    assert_eq!(def["uri"], uri(&dir.join("helper.prom")));

    // Opening the broken file reports its problem.
    let broken = uri(&dir.join("broken.prom"));
    c.open(
        &broken,
        "flow broken message as text, gives text:\n    finish with nothing_here\n",
    );
    let d = c.diagnostics(&broken);
    assert_eq!(d.len(), 1, "{d:?}");
    c.stop();
}

#[test]
fn garbage_does_not_stop_the_server() {
    let dir = project("garbage", &[]);
    let file = uri(&dir.join("x.prom"));
    let mut c = Client::start();
    c.open(&file, "flow ( ask ,, when 😀\n\t  \"unclosed\n");
    let _ = c.diagnostics(&file);
    for (l, ch) in [(0, 0), (0, 3), (1, 5), (9, 9)] {
        let _ = c.at("textDocument/hover", &file, l, ch);
        let _ = c.at("textDocument/definition", &file, l, ch);
        let _ = c.at("textDocument/completion", &file, l, ch);
    }
    let _ = c.request(
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": file}}),
    );
    c.stop();
}

// ----- framing: how `prom lsp` reads and writes messages -----

/// A message as the editor frames it.
fn framed(v: &Value) -> Vec<u8> {
    let body = v.to_string();
    format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
}

fn init_messages() -> Vec<u8> {
    let mut out = framed(
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"capabilities": {}}}),
    );
    out.extend(framed(
        &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
    ));
    out
}

/// What `prom lsp` writes when given `parts`, each written after a pause
/// of `pause` ms, standard input then closed: its messages, what it wrote
/// on stderr and its exit code.
fn raw_session(parts: &[Vec<u8>], pause: u64) -> (Vec<Value>, String, Option<i32>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_prom"))
        .arg("lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for p in parts {
        // The server may have stopped already: what it did is what counts.
        let _ = stdin.write_all(p);
        let _ = stdin.flush();
        std::thread::sleep(Duration::from_millis(pause));
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    (
        messages_of(&out.stdout),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
    )
}

/// The messages in what the server wrote, each framed as the protocol says.
fn messages_of(mut out: &[u8]) -> Vec<Value> {
    let mut messages = vec![];
    while !out.is_empty() {
        let text = String::from_utf8_lossy(out);
        let head = text
            .strip_prefix("Content-Length: ")
            .unwrap_or_else(|| panic!("not a header: {text:?}"));
        let digits = &head[..head.find("\r\n\r\n").unwrap()];
        let n: usize = digits.parse().unwrap();
        let start = "Content-Length: ".len() + digits.len() + 4;
        messages.push(serde_json::from_slice(&out[start..start + n]).unwrap());
        out = &out[start + n..];
    }
    messages
}

/// Headers split across reads, a header of another name, the name in
/// another case, several messages in one read: each is read as it was sent.
#[test]
fn framing_split_and_joined() {
    let request = json!({"jsonrpc": "2.0", "id": 2, "method": "textDocument/hover", "params": {"textDocument": {"uri": "file:///nowhere/x.prom"}, "position": {"line": 0, "character": 0}}});
    let body = request.to_string();
    let header = format!(
        "content-length: {}\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n",
        body.len()
    );
    let mut parts: Vec<Vec<u8>> = vec![];
    let init = init_messages();
    // The first message in pieces of 7 bytes.
    for c in init.chunks(7) {
        parts.push(c.to_vec());
    }
    let joined = format!("{header}{body}").into_bytes();
    parts.push(joined[..10].to_vec());
    parts.push(joined[10..header.len() - 1].to_vec());
    parts.push(joined[header.len() - 1..header.len() + 3].to_vec());
    parts.push(joined[header.len() + 3..].to_vec());
    // Three messages in one write.
    let mut three = framed(
        &json!({"jsonrpc": "2.0", "id": "three", "method": "textDocument/documentSymbol", "params": {"textDocument": {"uri": "file:///nowhere/x.prom"}}}),
    );
    three.extend(framed(
        &json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
    ));
    three.extend(framed(&json!({"jsonrpc": "2.0", "method": "exit"})));
    parts.push(three);
    let (got, stderr, code) = raw_session(&parts, 5);
    assert_eq!(code, Some(0), "{stderr}");
    let ids: Vec<&Value> = got.iter().map(|m| &m["id"]).collect();
    assert_eq!(ids, [&json!(1), &json!(2), &json!("three"), &json!(4)]);
    assert_eq!(got[1]["result"], Value::Null);
    assert_eq!(got[2]["result"], Value::Null);
    assert_eq!(got[3], json!({"jsonrpc": "2.0", "id": 4, "result": null}));
}

/// A request before `initialize` is refused; `initialize` is then taken.
/// A request the server does not handle is refused with -32601. The
/// editor saying `exit` without `shutdown` ends the server too, with 0 as
/// before.
#[test]
fn framing_before_initialize_and_unknown_requests() {
    let mut first = framed(&json!({"jsonrpc": "2.0", "id": 7, "method": "textDocument/hover"}));
    first.extend(framed(
        &json!({"jsonrpc": "2.0", "method": "$/setTrace", "params": {"value": "off"}}),
    ));
    first.extend(init_messages());
    first.extend(framed(
        &json!({"jsonrpc": "2.0", "id": 8, "method": "workspace/symbol", "params": {"query": ""}}),
    ));
    first.extend(framed(&json!({"jsonrpc": "2.0", "id": 9, "result": {}})));
    first.extend(framed(&json!({"jsonrpc": "2.0", "method": "exit"})));
    let (got, stderr, code) = raw_session(&[first], 0);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(got.len(), 3, "{got:?}");
    assert_eq!(got[0]["id"], 7);
    assert_eq!(got[0]["error"]["code"], -32002);
    assert_eq!(got[1]["id"], 1);
    assert_eq!(
        got[2],
        json!({"jsonrpc": "2.0", "id": 8, "error": {"code": -32601, "message": "prom lsp does not handle `workspace/symbol`"}})
    );
}

/// Input that ends between messages ends the server with 0; before
/// `initialized`, with 1.
#[test]
fn framing_input_ends() {
    let (got, stderr, code) = raw_session(&[init_messages()], 0);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(got.len(), 1);
    let (got, stderr, code) = raw_session(&[vec![]], 0);
    assert_eq!(code, Some(1));
    assert!(got.is_empty());
    assert_eq!(stderr, "prom lsp: disconnected channel\n");
}

/// What cannot be read as a message ends the server with exit code 1,
/// saying why on stderr, after answering what came before it.
#[test]
fn framing_errors() {
    let cases: [(&[u8], &str); 8] = [
        (
            b"Content-Length: abc\r\n\r\n{}",
            "the Content-Length is not a number: abc",
        ),
        (
            b"Content-Length: -5\r\n\r\n{}",
            "the Content-Length is not a number: -5",
        ),
        (
            b"Content-Type: x\r\n\r\n{}",
            "a message has no Content-Length",
        ),
        (
            b"Content-Length: 2\n\n{}",
            "malformed header: \"Content-Length: 2\\n\"",
        ),
        (
            b"Content-Length 2\r\n\r\n{}",
            "malformed header: \"Content-Length 2\\r\\n\"",
        ),
        (
            b"Content-Length: 40\r\n\r\n{\"jsonrpc\": \"2.0\"",
            "the input ended inside a message",
        ),
        (
            b"Content-Length: 9\r\n\r\n{\"a\": 1,}",
            "malformed LSP payload: a name in quotes was expected",
        ),
        (
            b"Content-Length: 2\r\n\r\n[]",
            "malformed LSP payload: a message is an object",
        ),
    ];
    for (bad, why) in cases {
        let mut input = init_messages();
        input.extend(framed(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "nothing/here"}),
        ));
        input.extend_from_slice(bad);
        let (got, stderr, code) = raw_session(&[input], 0);
        assert_eq!(code, Some(1), "{why}: {stderr}");
        assert_eq!(got.len(), 2, "{why}: {got:?}");
        assert_eq!(got[1]["id"], 2, "{why}");
        assert_eq!(stderr, format!("prom lsp: {why}\n"), "{why}");
    }
}

/// After `shutdown` the server answers `null` and waits for `exit`: with it
/// the exit code is 0; with another message first, 1, at once, though
/// standard input is still open.
#[test]
fn framing_shutdown() {
    let mut input = init_messages();
    input.extend(framed(
        &json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown"}),
    ));
    input.extend(framed(
        &json!({"jsonrpc": "2.0", "id": 3, "method": "textDocument/hover"}),
    ));
    let mut child = Command::new(env!("CARGO_BIN_EXE_prom"))
        .arg("lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(&input).unwrap();
    stdin.flush().unwrap();
    // Standard input stays open: the server stops by itself.
    let out = child.wait_with_output().unwrap();
    drop(stdin);
    assert_eq!(out.status.code(), Some(1));
    let got = messages_of(&out.stdout);
    assert_eq!(got.len(), 2);
    assert_eq!(got[1], json!({"jsonrpc": "2.0", "id": 2, "result": null}));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "prom lsp: unexpected message during shutdown: request textDocument/hover\n"
    );
}

/// JSON as editors write it: escapes of every kind, a text as an id, white
/// space between the parts, numbers written in every way JSON allows.
#[test]
fn framing_json() {
    let good = "flow greet name as text, gives text:\n    finish with \"Hi \" + name\n";
    let dir = project("json", &[("hello.prom", good)]);
    let file = uri(&dir.join("hello.prom"));
    // The text of the file, every character escaped as `\uXXXX` (with a
    // surrogate pair for 😀), in a message written by hand.
    let text =
        "flow chào tên as text, gives text:\n    # 😀 \\ \" /\t.\n    finish with tên + nobody\n";
    let escaped: String = text.encode_utf16().map(|u| format!("\\u{u:04X}")).collect();
    let open = format!(
        "{{ \"jsonrpc\" : \"2.0\" ,\n \"method\":\"textDocument/didOpen\", \"params\": {{\"textDocument\": {{\"uri\": \"{}\", \"languageId\": \"prom\", \"version\": 1e0, \"text\": \"{escaped}\", \"extra\": [1, -2.5E+3, 0.25, true, false, null, {{}}, []]}}}}}}",
        file.replace('/', "\\/")
    );
    let mut input = init_messages();
    input.extend(format!("Content-Length: {}\r\n\r\n{open}", open.len()).into_bytes());
    input.extend(framed(&json!({"jsonrpc": "2.0", "id": "a\"\\\u{1}é", "method": "textDocument/documentSymbol", "params": {"textDocument": {"uri": file}}})));
    input.extend(framed(
        &json!({"jsonrpc": "2.0", "id": -3, "method": "shutdown"}),
    ));
    input.extend(framed(&json!({"jsonrpc": "2.0", "method": "exit"})));
    let (got, stderr, code) = raw_session(&[input], 0);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(got.len(), 4, "{got:?}");
    assert_eq!(got[1]["method"], "textDocument/publishDiagnostics");
    let d = &got[1]["params"]["diagnostics"];
    assert_eq!(d.as_array().unwrap().len(), 1, "{d}");
    assert!(d[0]["message"].as_str().unwrap().contains("nobody"), "{d}");
    assert_eq!(d[0]["range"]["start"], json!({"line": 2, "character": 22}));
    assert_eq!(got[2]["id"], "a\"\\\u{1}é");
    assert_eq!(got[2]["result"][0]["name"], "chào");
    assert_eq!(got[3]["id"], -3);
}
