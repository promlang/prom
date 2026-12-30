//! `prom serve`: a project's flows over HTTP (spec/serve.md).
//!
//! The server is written in prom (`selfhost/serve.prom`, spec/system.md
//! §13, typed.md §6.94): it listens, answers each connection on a pool of
//! tasks, reads and checks each request, and writes each reply and log
//! line. What stays here is what a request runs, which is the host's: the
//! options, the project (read once at start and shared read-only), the
//! body of `GET /`, and, when a worker asks on the channel it was given,
//! a flow run on a thread of its own (with its trace) or a trace read.

use super::load_checked;
use crate::project::Project;
use crate::provider::Providers;
use crate::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use crate::trace::{self, Run};
use crate::value::{Cell, Channel, Received, Value};
use serde_json::{Value as Json, json};
use std::collections::HashMap;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const USAGE: &str = "prom serve <file-or-folder> [--port 8080] [--host 127.0.0.1] [--workers N] \
[--max-body 1MB] [--timeout 300] [--no-trace] [--unsafe-reuse-answers]";
/// The most workers `--workers` takes, and the cap on the default (one per
/// CPU).
const MAX_WORKERS: usize = 256;
const DEFAULT_WORKERS_CAP: usize = 32;

struct Server {
    project: Project,
    providers: Providers,
    /// The target is a folder: every module's flows, as `/flows/<module>/<flow>`.
    folder: bool,
    timeout: Duration,
    trace: bool,
}

/// A reply: its status, body and trace, as the workers take it
/// (`serve.answer`).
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

    /// `serve.answer`.
    fn value(&self) -> Value {
        crate::selfhost::record(vec![
            ("status", Value::Int(i64::from(self.status))),
            ("body", Value::text(self.body.as_str())),
            (
                "trace",
                self.trace.as_deref().map_or(Value::Missing, Value::text),
            ),
        ])
    }
}

/// The threads that answer what the workers ask (`serve.asked`): one at a
/// time waits on the channel, the others for their turn, so that an ask
/// wakes one of them; while one answers, another waits. There is always
/// one waiting: when the last one takes an ask, another is started (a run
/// that takes longer than `--timeout` keeps its thread, as it did).
struct Runners {
    server: Arc<Server>,
    routes: Vec<Route>,
    asks: Channel,
    turn: Mutex<()>,
    /// How many are not answering.
    idle: AtomicUsize,
}

impl Runners {
    /// Starts one more; `false` when the system would not.
    fn add(self: &Arc<Self>) -> bool {
        self.idle.fetch_add(1, Ordering::AcqRel);
        let me = Arc::clone(self);
        let started = std::thread::Builder::new()
            .name("prom-serve-run".into())
            .spawn(move || me.answer_all());
        if started.is_err() {
            self.idle.fetch_sub(1, Ordering::AcqRel);
        }
        started.is_ok()
    }

    fn answer_all(self: Arc<Self>) {
        loop {
            let asked = {
                let _turn = self.turn.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    // With a time limit, so that the watch of the run does
                    // not count the host as waiting for one of its tasks.
                    match self
                        .asks
                        .receive("prom serve", Some(Duration::from_secs(3600)))
                    {
                        Ok(Received::Value(v)) => break v,
                        Ok(Received::TimedOut) => {}
                        Ok(Received::Closed) | Err(_) => return,
                    }
                }
            };
            if self.idle.fetch_sub(1, Ordering::AcqRel) == 1 {
                self.add();
            }
            self.server.answer(&asked, &self.routes);
            self.idle.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// A flow served: the key of its path (`serve.route_key`), its module and
/// its name.
struct Route {
    key: String,
    module: usize,
    flow: String,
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

    let token = std::env::var("PROM_SERVE_TOKEN")
        .ok()
        .filter(|t| !t.is_empty());
    let mut providers = Providers::default();
    let mut reuse_warning = String::new();
    if reuse {
        // Development only: every caller gets the answer saved for the same
        // request, whoever asked it first.
        let cache = crate::cache::answers::AnswerCache::new(&project.root);
        reuse_warning = format!(
            "prom serve: warning: --unsafe-reuse-answers: answers saved in {} are given to anyone who sends the same request; never use this in production",
            cache.dir().display()
        );
        providers = providers.reuse_answers(cache);
    }
    let server = Server {
        project,
        providers,
        folder,
        timeout: Duration::from_secs(timeout),
        trace: tracing,
    };
    let (listing, count) = server.listing();
    let routes = server.routes();
    let server = Arc::new(server);
    let settings = crate::selfhost::record(vec![
        (
            "address",
            Value::text(if host.contains(':') {
                format!("[{host}]:{port}")
            } else {
                format!("{host}:{port}")
            }),
        ),
        ("host", Value::text(host.as_str())),
        ("port", Value::Int(i64::from(port))),
        ("workers", Value::Int(workers as i64)),
        ("token", Value::text(token.unwrap_or_default())),
        (
            "max_body",
            Value::Int(i64::try_from(max_body).unwrap_or(i64::MAX)),
        ),
        (
            "timeout",
            Value::Int(i64::try_from(timeout).unwrap_or(i64::MAX / 1000)),
        ),
        ("flows", Value::Int(count as i64)),
        ("traces", Value::Bool(tracing)),
        ("listing", Value::text(listing)),
        (
            "routes",
            Value::list(routes.iter().map(|r| Value::text(r.key.as_str())).collect()),
        ),
        ("reuse", Value::text(reuse_warning)),
    ]);

    // What the workers written in prom ask: a run, or a trace, which a
    // pool of runners answers, as many as the workers to begin with.
    let asks = Channel::new(None);
    let pool = Arc::new(Runners {
        server,
        routes,
        asks: asks.clone(),
        turn: Mutex::new(()),
        idle: AtomicUsize::new(0),
    });
    for _ in 0..workers {
        if !pool.add() {
            eprintln!("prom serve: cannot start any worker thread");
            return ExitCode::FAILURE;
        }
    }
    // Runs until the process is stopped, unless it cannot listen.
    match crate::selfhost::serve_run(
        "serve",
        vec![("given", settings), ("asks", Value::Channel(asks))],
    ) {
        Ok(Value::Int(0)) => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("prom serve: {e}");
            ExitCode::FAILURE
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

    /// The flows served, by the key of their path (`serve.route_key`):
    /// `/flows/<flow>` for a file's; `/flows/<module>/<flow>` for a
    /// folder's, and `/flows/<flow>` too when it has one module.
    fn routes(&self) -> Vec<Route> {
        let p = &self.project;
        let rt = Runtime::new(p, &self.providers);
        let modules: Vec<usize> = match (self.folder, p.entry) {
            (false, Some(m)) => vec![m],
            (false, None) => vec![],
            (true, _) => (0..p.modules.len()).collect(),
        };
        let mut routes = vec![];
        for m in modules {
            for f in rt.flows(m) {
                let route = |module: &str| Route {
                    key: format!("{module}\u{1}{}", f.name),
                    module: m,
                    flow: f.name.clone(),
                };
                if self.folder {
                    routes.push(route(&p.modules[m].rel));
                }
                if !self.folder || p.modules.len() == 1 {
                    routes.push(route(""));
                }
            }
        }
        routes
    }

    /// Answers what a worker asked (`serve.asked`) on the channel it gave:
    /// a trace, or a run (its trace's name put in the cell the worker gave
    /// as the run starts, for a reply that comes too late).
    fn answer(&self, asked: &Value, routes: &[Route]) {
        let Value::Record(r) = asked else { return };
        let (
            Some(Value::Int(route)),
            Some(Value::Bytes(body)),
            Some(Value::Cell(named)),
            Some(Value::Channel(back)),
        ) = (r.get("route"), r.get("body"), r.get("trace"), r.get("back"))
        else {
            return;
        };
        let send = |reply: &Reply| {
            let _ = back.send(reply.value(), "prom serve");
        };
        if *route == 0 {
            let id = String::from_utf8_lossy(body.as_slice());
            send(&self.get_trace(&id));
            return;
        }
        let Some(at) = usize::try_from(*route - 1).ok().and_then(|i| routes.get(i)) else {
            return;
        };
        let mut id = None;
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.run(at.module, at.flow.clone(), body.as_slice(), &mut id, named)
        }));
        send(&match ran {
            Ok(reply) => reply,
            Err(_) => Reply {
                status: 500,
                body: json!({"error": "the run crashed", "trace": id}).to_string(),
                trace: id,
            },
        });
        // What the run made for the store (its program and machine code,
        // the first time) is written now: a server is stopped, not ended.
        crate::cache::gc::finish();
    }

    /// Run a flow with the inputs in a request body.
    fn run(
        &self,
        m: usize,
        name: String,
        body: &[u8],
        id: &mut Option<String>,
        named: &Cell,
    ) -> Reply {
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
        *id = file
            .as_ref()
            .and_then(|f| f.file_stem())
            .map(|s| s.to_string_lossy().into_owned());
        // For the reply the worker makes if the run takes longer than
        // `--timeout`.
        if let Some(id) = id.as_deref()
            && let Ok(held) = named.hold()
        {
            held.put(Value::text(id));
        }

        let ai = Deadline {
            ai: &self.providers,
            until: Instant::now() + self.timeout,
            secs: self.timeout.as_secs(),
        };
        let mut rt = Runtime::new(&self.project, &ai);
        rt.record = file.is_some();
        let Some(flow) = rt.flow(m, &name) else {
            return Reply::error(404, format!("no flow `{name}`"));
        };
        let result = rt.run(m, flow, inputs.clone());
        if let Some(file) = file {
            let millis = clock.elapsed().as_millis();
            let provider = |p: &str| self.providers.chosen(p).unwrap_or_else(|| p.to_string());
            let json = trace::to_json(&Run {
                project: &self.project,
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
        let (status, body) = match result {
            Ok(v) => (200, json!({"result": v.to_json(), "trace": id})),
            Err(Halt::Stop(msg)) => (422, json!({"stop": msg, "trace": id})),
            Err(Halt::Error(e) | Halt::NeedsAi(e)) => (500, json!({"error": e, "trace": id})),
        };
        Reply {
            status,
            body: body.to_string(),
            trace: id.clone(),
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
}
