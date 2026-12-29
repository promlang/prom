//! `prom serve`: a project's flows over HTTP (spec/serve.md).
//!
//! A small HTTP/1.1 server on the standard library: one request per
//! connection (`Connection: close`), a fixed pool of worker threads that
//! accept connections, and every flow run on its own thread so a request can
//! time out. The project is read once at start and shared read-only.

use super::load_checked;
use crate::project::Project;
use crate::provider::Providers;
use crate::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use crate::trace::{self, Run};
use crate::value::Value;
use serde_json::{Value as Json, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

const USAGE: &str = "prom serve <file-or-folder> [--port 8080] [--host 127.0.0.1] [--workers N] \
[--max-body 1MB] [--timeout 300] [--no-trace] [--unsafe-reuse-answers]";
/// The most worker threads `--workers` takes, and the cap on the default
/// (one per CPU).
const MAX_WORKERS: usize = 256;
const DEFAULT_WORKERS_CAP: usize = 32;
/// The request line and headers together.
const MAX_HEAD: u64 = 16 * 1024;
/// How long a client may take to send its request, or to read the reply.
const IO_TIMEOUT: Duration = Duration::from_secs(30);

struct Server {
    project: Project,
    providers: Providers,
    /// `PROM_SERVE_TOKEN`, when set.
    token: Option<String>,
    /// The target is a folder: every module's flows, as `/flows/<module>/<flow>`.
    folder: bool,
    max_body: u64,
    timeout: Duration,
    trace: bool,
    /// Bound to a loopback address: requests must name it in `Host`.
    loopback: bool,
    port: u16,
    /// The body of `GET /`, made once.
    listing: String,
}

/// What to send back.
struct Reply {
    status: u16,
    body: String,
    trace: Option<String>,
}

impl Reply {
    fn json(status: u16, body: Json) -> Reply {
        Reply {
            status,
            body: body.to_string(),
            trace: None,
        }
    }

    fn error(status: u16, message: impl Into<String>) -> Reply {
        Reply::json(status, json!({"error": message.into()}))
    }
}

/// A request line and its headers.
struct Head {
    method: String,
    /// The path, without the query.
    path: String,
    /// Names in lower case.
    headers: Vec<(String, String)>,
}

impl Head {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Answers through another [`Ai`] until a deadline, then fails each
/// question, so a run that went on too long stops at its next question.
struct Deadline<'a> {
    ai: &'a dyn Ai,
    until: Instant,
    secs: u64,
}

impl Ai for Deadline<'_> {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        if Instant::now() >= self.until {
            return Err(Halt::Error(format!(
                "the run took longer than the {} s the server allows (--timeout)",
                self.secs
            )));
        }
        self.ai.ask(req)
    }
}

fn usage(why: &str) -> ExitCode {
    eprintln!("prom serve: {why}\nusage: {USAGE}");
    ExitCode::from(2)
}

/// `1048576`, `512k`, `512KB`, `1m`, `1MB`.
fn parse_size(s: &str) -> Option<u64> {
    let lower = s.trim().to_ascii_lowercase();
    let (digits, unit) = match lower.find(|c: char| !c.is_ascii_digit()) {
        Some(i) => lower.split_at(i),
        None => (lower.as_str(), ""),
    };
    let n: u64 = digits.parse().ok()?;
    let times = match unit {
        "" | "b" => 1,
        "k" | "kb" => 1024,
        "m" | "mb" => 1024 * 1024,
        _ => return None,
    };
    n.checked_mul(times)
}

/// `prom serve <file-or-folder> [options]`.
pub fn cmd_serve(args: &[String]) -> ExitCode {
    let (mut target, mut host, mut port) = (None, "127.0.0.1".to_string(), 8080u16);
    let (mut workers, mut max_body, mut timeout, mut tracing) = (None, 1024 * 1024, 300u64, true);
    let mut reuse = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let flag = a.as_str();
        if flag == "--no-trace" {
            tracing = false;
            continue;
        }
        if flag == "--unsafe-reuse-answers" {
            reuse = true;
            continue;
        }
        if let Some(f) = super::front_flag("prom serve", flag) {
            if let Err(code) = f {
                return code;
            }
            continue;
        }
        if !flag.starts_with("--") {
            if target.is_some() {
                return usage(&format!("unexpected `{a}`"));
            }
            target = Some(a.clone());
            continue;
        }
        let Some(value) = it.next() else {
            return usage(&format!("`{flag}` needs a value"));
        };
        let bad = || usage(&format!("`{value}` is not a valid value for `{flag}`"));
        match flag {
            "--host" => host = value.trim_matches(['[', ']']).to_string(),
            "--port" => match value.parse() {
                Ok(p) => port = p,
                Err(_) => return bad(),
            },
            "--workers" => match value.parse::<usize>() {
                Ok(n) if (1..=MAX_WORKERS).contains(&n) => workers = Some(n),
                _ => return bad(),
            },
            "--max-body" => match parse_size(value) {
                Some(n) if n > 0 => max_body = n,
                _ => return bad(),
            },
            "--timeout" => match value.parse::<u64>() {
                Ok(n) if n > 0 => timeout = n,
                _ => return bad(),
            },
            _ => return usage(&format!("unknown option `{flag}`")),
        }
    }
    let Some(target) = target else {
        return usage("give a .prom file or a project folder");
    };
    let path = Path::new(&target);
    if !path.exists() {
        eprintln!("prom serve: {target} does not exist");
        return ExitCode::from(2);
    }
    let Some(project) = load_checked(path, true) else {
        return ExitCode::FAILURE;
    };
    let folder = path.is_dir();
    if !folder && project.entry.is_none() {
        eprintln!("prom serve: {target} is not a .prom file in this project");
        return ExitCode::from(2);
    }
    let workers = workers.unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(DEFAULT_WORKERS_CAP)
    });

    let listener = match TcpListener::bind((host.as_str(), port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("prom serve: cannot listen on {host} port {port}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let addr = match listener.local_addr() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("prom serve: {e}");
            return ExitCode::FAILURE;
        }
    };
    let token = std::env::var("PROM_SERVE_TOKEN")
        .ok()
        .filter(|t| !t.is_empty());
    let loopback = addr.ip().is_loopback();
    if !loopback && token.is_none() {
        eprintln!(
            "prom serve: warning: listening on {} without PROM_SERVE_TOKEN; anyone who can reach it can run these flows, with your AI provider",
            addr.ip()
        );
    }
    let mut providers = Providers::default();
    if reuse {
        // Development only: every caller gets the answer saved for the same
        // request, whoever asked it first.
        let cache = crate::cache::answers::AnswerCache::new(&project.root);
        eprintln!(
            "prom serve: warning: --unsafe-reuse-answers: answers saved in {} are given to anyone who sends the same request; never use this in production",
            cache.dir().display()
        );
        providers = providers.reuse_answers(cache);
    }
    let mut server = Server {
        project,
        providers,
        token,
        folder,
        max_body,
        timeout: Duration::from_secs(timeout),
        trace: tracing,
        loopback,
        port: addr.port(),
        listing: String::new(),
    };
    let (listing, count) = server.listing();
    server.listing = listing;
    let server = Arc::new(server);

    println!("listening on http://{addr}");
    eprintln!(
        "prom serve: {count} flow(s), {workers} worker(s), traces {}; the files were read once, so restart after editing them",
        if tracing { "in .prom-traces/" } else { "off" }
    );

    let listener = Arc::new(listener);
    let handles: Vec<_> = (0..workers)
        .filter_map(|i| {
            let (listener, server) = (Arc::clone(&listener), Arc::clone(&server));
            std::thread::Builder::new()
                .name(format!("prom-serve-{i}"))
                .spawn(move || {
                    loop {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                let s = &server;
                                let r =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        s.connection(stream)
                                    }));
                                if r.is_err() {
                                    eprintln!("prom serve: a request crashed its worker; going on");
                                }
                            }
                            Err(e) => {
                                eprintln!("prom serve: cannot accept a connection: {e}");
                                std::thread::sleep(Duration::from_millis(100));
                            }
                        }
                    }
                })
                .ok()
        })
        .collect();
    if handles.is_empty() {
        eprintln!("prom serve: cannot start any worker thread");
        return ExitCode::FAILURE;
    }
    for h in handles {
        let _ = h.join();
    }
    ExitCode::SUCCESS
}

/// Whether two secrets are equal, taking the same time wherever they differ.
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

/// `%2F` and the like, decoded. `None` for text that is not UTF-8 after.
fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        421 => "Misdirected Request",
        422 => "Unprocessable Content",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        504 => "Gateway Timeout",
        _ => "",
    }
}

/// Read the request line and headers. `Err(None)`: the client sent nothing.
fn read_head(r: &mut impl BufRead) -> Result<Head, Option<Reply>> {
    let mut used = 0u64;
    let mut lines: Vec<String> = vec![];
    loop {
        let mut line = Vec::new();
        let n = r
            .by_ref()
            .take(MAX_HEAD - used)
            .read_until(b'\n', &mut line)
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
                    Some(Reply::error(408, "the request took too long to arrive"))
                }
                _ => None,
            })?;
        used += n as u64;
        if n == 0 && lines.is_empty() {
            return Err(None);
        }
        if !line.ends_with(b"\n") {
            return Err(Some(if used >= MAX_HEAD {
                Reply::error(431, "the request line and headers are too long")
            } else {
                Reply::error(400, "the request ended early")
            }));
        }
        let text = String::from_utf8(line)
            .map_err(|_| Some(Reply::error(400, "the headers are not UTF-8")))?;
        let text = text.trim_end_matches(['\r', '\n']).to_string();
        if text.is_empty() {
            if lines.is_empty() {
                continue; // a stray line break before the request
            }
            break;
        }
        lines.push(text);
    }
    let bad = || Some(Reply::error(400, "this is not an HTTP request"));
    let mut parts = lines[0].split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad());
    };
    if !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return Err(bad());
    }
    let path = target.split(['?', '#']).next().unwrap_or("/").to_string();
    let mut headers = vec![];
    for l in &lines[1..] {
        let Some((name, value)) = l.split_once(':') else {
            return Err(bad());
        };
        if name.is_empty() || name.contains([' ', '\t']) {
            return Err(bad());
        }
        headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }
    Ok(Head {
        method: method.to_string(),
        path,
        headers,
    })
}

fn write_reply(stream: &mut TcpStream, reply: &Reply) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n",
        reply.status,
        reason(reply.status),
        reply.body.len()
    );
    if reply.status == 401 {
        head.push_str("WWW-Authenticate: Bearer\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(reply.body.as_bytes())?;
    stream.flush()
}

/// After replying without reading the body: let the client finish sending
/// for a moment, so it reads the reply instead of a reset connection. What
/// it sends is thrown away, and there is a limit to how much and how long.
fn drain(stream: &mut TcpStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let start = Instant::now();
    let mut buf = [0u8; 16 * 1024];
    let mut total = 0usize;
    while start.elapsed() < Duration::from_secs(2) && total < 64 * 1024 * 1024 {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => total += n,
        }
    }
}

impl Server {
    /// The body of `GET /`, and the number of flows in it.
    fn listing(&self) -> (String, usize) {
        let p = &self.project;
        let rt = Runtime::new(p, &self.providers);
        let modules: Vec<usize> = match (self.folder, p.entry) {
            (false, Some(m)) => vec![m],
            _ => (0..p.modules.len()).collect(),
        };
        let mut flows = vec![];
        for m in modules {
            for f in rt.flows(m) {
                let inputs: Vec<Json> = f
                    .inputs
                    .iter()
                    .map(|i| {
                        json!({
                            "name": i.name,
                            "schema": rt.input_schema(m, i).to_json_schema(),
                        })
                    })
                    .collect();
                let result = f
                    .gives
                    .as_ref()
                    .map(|t| {
                        let s = rt.schema(m, t).to_json_schema();
                        // `gives text, optional`: the result may be `null`.
                        if f.gives_optional {
                            json!({"anyOf": [s, {"type": "null"}]})
                        } else {
                            s
                        }
                    })
                    .unwrap_or(Json::Null);
                let path = if self.folder {
                    format!("/flows{}/{}", p.modules[m].rel, f.name)
                } else {
                    format!("/flows/{}", f.name)
                };
                flows.push(json!({
                    "module": p.modules[m].rel,
                    "flow": f.name,
                    "path": path,
                    "inputs": inputs,
                    "result": result,
                }));
            }
        }
        let n = flows.len();
        let body = json!({"prom": env!("CARGO_PKG_VERSION"), "flows": flows});
        (serde_json::to_string_pretty(&body).unwrap_or_default(), n)
    }

    /// Handle one connection: one request, one reply, one log line.
    fn connection(self: &Arc<Self>, stream: TcpStream) {
        let start = Instant::now();
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        let Ok(read_half) = stream.try_clone() else {
            return;
        };
        let mut stream = stream;
        let mut reader = BufReader::new(read_half);
        let (method, path, reply, unread) = match read_head(&mut reader) {
            Err(None) => return,
            Err(Some(reply)) => ("-".to_string(), "-".to_string(), reply, true),
            Ok(head) => {
                let mut unread = true;
                let reply = self.route(&head, &mut reader, &mut stream, &mut unread);
                (head.method, head.path, reply, unread)
            }
        };
        let _ = write_reply(&mut stream, &reply);
        if unread {
            drain(&mut stream);
        }
        eprintln!(
            "{method} {path} {} {}ms {}",
            reply.status,
            start.elapsed().as_millis(),
            reply.trace.as_deref().unwrap_or("-")
        );
        // What the run made for the store (its program and machine code, the
        // first time) is written now: a server is stopped, not ended.
        crate::cache::gc::finish();
    }

    fn route(
        self: &Arc<Self>,
        head: &Head,
        reader: &mut impl BufRead,
        stream: &mut TcpStream,
        unread: &mut bool,
    ) -> Reply {
        if let Some(t) = &self.token {
            let given = head
                .header("authorization")
                .and_then(|v| v.strip_prefix("Bearer "))
                .unwrap_or("");
            if !same_secret(given.trim().as_bytes(), t.as_bytes()) {
                return Reply::error(
                    401,
                    "this server needs `Authorization: Bearer <token>` with the token in PROM_SERVE_TOKEN",
                );
            }
        } else if self.loopback && !self.local_host(head.header("host")) {
            // A web page could otherwise reach a local server through a
            // name that points at 127.0.0.1 (DNS rebinding).
            return Reply::error(
                421,
                "the Host header must name this computer (localhost or 127.0.0.1); set PROM_SERVE_TOKEN to serve other names",
            );
        }
        let Some(parts) = head
            .path
            .split('/')
            .skip(1)
            .map(percent_decode)
            .collect::<Option<Vec<String>>>()
        else {
            return Reply::error(400, "the path is not valid UTF-8");
        };
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        let method = head.method.as_str();
        match (method, parts.as_slice()) {
            ("GET", [""]) => Reply {
                status: 200,
                body: self.listing.clone(),
                trace: None,
            },
            ("GET", ["traces", id]) => self.get_trace(id),
            ("POST", ["flows", rest @ ..]) if !rest.is_empty() => {
                let Some((m, flow)) = self.find_flow(rest) else {
                    return Reply::error(
                        404,
                        format!("no flow at {}; GET / lists the flows", head.path),
                    );
                };
                let body = match self.read_body(head, reader, stream) {
                    Ok(b) => b,
                    Err(reply) => return reply,
                };
                *unread = false;
                self.run(m, flow, &body)
            }
            (_, [""]) | (_, ["traces", _]) | (_, ["flows", ..]) => Reply::error(
                405,
                format!("{method} is not used here; GET / lists the flows"),
            ),
            _ => Reply::error(
                404,
                "nothing here: GET / lists the flows, POST /flows/<flow> runs one",
            ),
        }
    }

    /// Whether `Host` names this computer, at the port the server listens on.
    fn local_host(&self, host: Option<&str>) -> bool {
        let Some(host) = host else { return false };
        let host = host.to_ascii_lowercase();
        let (name, port) = match host.rsplit_once(':') {
            Some((n, p)) if !p.contains(']') => (n.to_string(), Some(p.to_string())),
            _ => (host.clone(), None),
        };
        let port_ok = port.is_none_or(|p| p.parse::<u16>().ok() == Some(self.port));
        port_ok && matches!(name.as_str(), "localhost" | "127.0.0.1" | "[::1]")
    }

    /// The module and name of the flow at `/flows/<rest>`.
    fn find_flow(&self, rest: &[&str]) -> Option<(usize, String)> {
        let p = &self.project;
        let (flow, module) = rest.split_last()?;
        let m = match (self.folder, module) {
            (false, []) => p.entry?,
            (false, _) => return None,
            (true, []) if p.modules.len() == 1 => 0,
            (true, []) => return None,
            (true, parts) => {
                let rel = format!("/{}", parts.join("/"));
                p.modules.iter().position(|x| x.rel == rel)?
            }
        };
        let rt = Runtime::new(p, &self.providers);
        rt.flow(m, flow).map(|f| (m, f.name.clone()))
    }

    fn read_body(
        &self,
        head: &Head,
        reader: &mut impl BufRead,
        stream: &mut TcpStream,
    ) -> Result<Vec<u8>, Reply> {
        let json_type = head.header("content-type").is_some_and(|t| {
            t.split(';')
                .next()
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
        });
        if !json_type {
            return Err(Reply::error(
                415,
                "send the inputs as JSON, with `Content-Type: application/json`",
            ));
        }
        if head.header("transfer-encoding").is_some() {
            return Err(Reply::error(
                411,
                "send the body with a Content-Length, not in chunks",
            ));
        }
        let lengths: Vec<&str> = head
            .headers
            .iter()
            .filter(|(n, _)| n == "content-length")
            .map(|(_, v)| v.as_str())
            .collect();
        let len = match lengths.as_slice() {
            [] => 0,
            [one] => match one.parse::<u64>() {
                Ok(n) => n,
                Err(_) => return Err(Reply::error(400, "Content-Length is not a number")),
            },
            _ => return Err(Reply::error(400, "more than one Content-Length")),
        };
        if len > self.max_body {
            return Err(Reply::error(
                413,
                format!(
                    "the body is {len} bytes; this server takes at most {} (--max-body)",
                    self.max_body
                ),
            ));
        }
        if head
            .header("expect")
            .is_some_and(|e| e.eq_ignore_ascii_case("100-continue"))
        {
            let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        }
        let mut body = vec![0u8; len as usize];
        reader
            .read_exact(&mut body)
            .map_err(|_| Reply::error(400, "the body ended before its Content-Length"))?;
        Ok(body)
    }

    /// Run a flow with the inputs in a request body.
    fn run(self: &Arc<Self>, m: usize, name: String, body: &[u8]) -> Reply {
        let given: Json = if body.iter().all(u8::is_ascii_whitespace) {
            json!({})
        } else {
            match serde_json::from_slice(body) {
                Ok(j) => j,
                Err(e) => return Reply::error(400, format!("the body is not JSON: {e}")),
            }
        };
        let Json::Object(given) = given else {
            return Reply::error(
                400,
                "the body must be a JSON object of inputs, like {\"message\": \"Hi\"}",
            );
        };
        let inputs: HashMap<String, Value> = given
            .iter()
            .map(|(k, v)| (k.clone(), Value::from_json(v)))
            .collect();
        // The same checks, and messages, as `prom run`.
        {
            let rt = Runtime::new(&self.project, &self.providers);
            let Some(flow) = rt.flow(m, &name) else {
                return Reply::error(404, format!("no flow `{name}`"));
            };
            for i in &flow.inputs {
                let Some(v) = inputs.get(&i.name) else {
                    return Reply::error(
                        400,
                        format!("flow `{}` needs input `{}`", flow.name, i.name),
                    );
                };
                if let Err(e) = rt.input_schema(m, i).conform(v) {
                    return Reply::error(400, format!("input `{}`: {e}", i.name));
                }
            }
        }

        let started = trace::now();
        let clock = Instant::now();
        let file = if self.trace {
            match trace::reserve(&self.project.root, started, &name) {
                Ok(f) => Some(f),
                Err(e) => {
                    eprintln!("prom serve: warning: cannot write a trace: {e}");
                    None
                }
            }
        } else {
            None
        };
        let id = file
            .as_ref()
            .and_then(|f| f.file_stem())
            .map(|s| s.to_string_lossy().into_owned());

        let (tx, rx) = mpsc::channel();
        let me = Arc::clone(self);
        let until = Instant::now() + self.timeout;
        let spawned = std::thread::Builder::new()
            .name("prom-serve-run".into())
            .spawn(move || {
                let ai = Deadline {
                    ai: &me.providers,
                    until,
                    secs: me.timeout.as_secs(),
                };
                let mut rt = Runtime::new(&me.project, &ai);
                rt.record = file.is_some();
                let Some(flow) = rt.flow(m, &name) else {
                    return;
                };
                let result = rt.run(m, flow, inputs.clone());
                if let Some(file) = file {
                    let millis = clock.elapsed().as_millis();
                    let provider =
                        |p: &str| me.providers.chosen(p).unwrap_or_else(|| p.to_string());
                    let json = trace::to_json(&Run {
                        project: &me.project,
                        module: m,
                        flow: &name,
                        inputs: &inputs,
                        started: trace::utc(started / 1000),
                        ended: trace::utc((started + millis as u64) / 1000),
                        millis,
                        result: &result,
                        trace: &rt.trace,
                        source: "ai",
                        provider: &provider,
                        replay_of: None,
                    });
                    if let Err(e) = trace::fill(&file, &json) {
                        eprintln!(
                            "prom serve: warning: cannot write the trace {}: {e}",
                            file.display()
                        );
                    }
                }
                let _ = tx.send(result);
            });
        if let Err(e) = spawned {
            return Reply::error(500, format!("cannot start the run: {e}"));
        }
        let (status, body) = match rx.recv_timeout(self.timeout) {
            Ok(Ok(v)) => (200, json!({"result": v.to_json(), "trace": id})),
            Ok(Err(Halt::Stop(msg))) => (422, json!({"stop": msg, "trace": id})),
            Ok(Err(Halt::Error(e) | Halt::NeedsAi(e))) => (500, json!({"error": e, "trace": id})),
            Err(mpsc::RecvTimeoutError::Timeout) => (
                504,
                json!({
                    "error": format!(
                        "the flow did not finish within {} s (--timeout); it stops before its next question",
                        self.timeout.as_secs()
                    ),
                    "trace": id,
                }),
            ),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                (500, json!({"error": "the run crashed", "trace": id}))
            }
        };
        Reply {
            status,
            body: body.to_string(),
            trace: id,
        }
    }

    /// `GET /traces/<id>`: the trace file `.prom-traces/<id>.json`.
    fn get_trace(&self, id: &str) -> Reply {
        if !self.trace {
            return Reply::error(404, "this server keeps no traces (--no-trace)");
        }
        let valid = !id.is_empty()
            && id.len() <= 200
            && !id.starts_with('.')
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !valid {
            return Reply::error(404, "no such trace");
        }
        let file = self
            .project
            .root
            .join(trace::DIR)
            .join(format!("{id}.json"));
        match std::fs::read_to_string(&file) {
            Ok(text) if text.trim().is_empty() => {
                Reply::error(404, "this run has not finished yet; ask again later")
            }
            Ok(text) => Reply {
                status: 200,
                body: text,
                trace: Some(id.to_string()),
            },
            Err(_) => Reply::error(404, "no such trace"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("1048576"), Some(1_048_576));
        assert_eq!(parse_size("512k"), Some(524_288));
        assert_eq!(parse_size("1MB"), Some(1_048_576));
        assert_eq!(parse_size("1 GB"), None);
        assert_eq!(parse_size("MB"), None);
    }

    #[test]
    fn secrets_compare_whole() {
        assert!(same_secret(b"abc", b"abc"));
        assert!(!same_secret(b"abc", b"abd"));
        assert!(!same_secret(b"abc", b"abcd"));
        assert!(!same_secret(b"", b"a"));
        assert!(same_secret(b"", b""));
    }

    #[test]
    fn paths_are_decoded() {
        assert_eq!(percent_decode("a%20b").as_deref(), Some("a b"));
        assert_eq!(percent_decode("c%C3%A2u").as_deref(), Some("câu"));
        assert_eq!(percent_decode("bad%2"), None);
        assert_eq!(percent_decode("bad%zz"), None);
    }
}
