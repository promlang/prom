//! Trace files and replay (spec/trace.md).
//!
//! A trace records each question of one run: what the AI saw, what it
//! answered, and what it cost. Replaying a trace answers every question from
//! it instead of from the AI, so the run is reproduced exactly and for free.

use crate::project::Project;
use crate::runtime::{Ai, Answer, AskRequest, Halt, StepKey, TraceEntry};
use crate::value::Value;
use serde_json::{Map, Value as Json, json};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::Mutex;

/// The version of the trace format, the `trace` field of every file.
pub const FORMAT: u64 = 1;
/// The folder, in the project root, that trace files are written to.
pub const DIR: &str = ".prom-traces";

/// A finished run, ready to be written as a trace.
pub struct Run<'a> {
    pub project: &'a Project,
    /// The module of the flow that was run.
    pub module: usize,
    pub flow: &'a str,
    pub inputs: &'a HashMap<String, Value>,
    /// Start and end time, as from [`utc`].
    pub started: String,
    pub ended: String,
    pub millis: u128,
    pub result: &'a Result<Value, Halt>,
    pub trace: &'a [TraceEntry],
    /// `ai` when the answers came from the AI, `replay` when from a trace.
    pub source: &'a str,
    /// The provider that answered for a provider named in `prom.toml`
    /// (`auto` resolved to the one that was used).
    pub provider: &'a dyn Fn(&str) -> String,
    /// For a replay: the trace file that was replayed.
    pub replay_of: Option<&'a str>,
}

/// The path of a file relative to the project root, with `/` separators.
pub fn relative(p: &Project, file: &Path) -> String {
    let rel = file.strip_prefix(&p.root).unwrap_or(file);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// A short fingerprint of a text (64-bit FNV-1a), enough to tell whether a
/// file changed. Not a security measure.
pub fn hash(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("fnv1a64:{h:016x}")
}

/// How a run ended, as JSON.
pub fn outcome(result: &Result<Value, Halt>) -> Json {
    match result {
        Ok(v) => json!({"kind": "finished", "value": v.to_json()}),
        Err(Halt::Stop(m)) => json!({"kind": "stopped", "message": m}),
        Err(Halt::Error(m) | Halt::NeedsAi(m)) => json!({"kind": "error", "message": m}),
    }
}

/// The trace of a run as JSON (spec/trace.md).
pub fn to_json(run: &Run) -> Json {
    let p = run.project;
    let modules: Vec<Json> = p
        .modules
        .iter()
        .map(|m| {
            json!({
                "module": m.rel,
                "file": relative(p, &m.path),
                "hash": hash(p.sources.get(m.file).text()),
            })
        })
        .collect();
    let mut inputs = Map::new();
    for (k, v) in run.inputs {
        inputs.insert(k.clone(), v.to_json());
    }
    let (mut tokens_in, mut tokens_out, mut cached, mut millis) = (0, 0, 0, 0);
    let steps: Vec<Json> = run
        .trace
        .iter()
        .map(|t| {
            let usage = t.usage.as_ref().map(|u| {
                tokens_in += u.input_tokens;
                tokens_out += u.output_tokens;
                cached += u.cache_read_tokens;
                json!({
                    "input_tokens": u.input_tokens,
                    "output_tokens": u.output_tokens,
                    "cache_read_tokens": u.cache_read_tokens,
                })
            });
            millis += t.millis;
            let mut step = json!({
                "module": p.modules[t.key.module].rel,
                "flow": t.key.flow,
                "step": t.key.step,
                "model": t.model,
                "provider": (run.provider)(&t.provider),
            });
            if let Some(a) = &t.asked {
                step["prompt"] = json!(a.prompt);
                step["documents"] = json!(a.documents);
                step["values"] = Json::Array(
                    a.values
                        .iter()
                        .map(|(n, v)| json!({"name": n, "value": v.to_json()}))
                        .collect(),
                );
                step["request"] = a.request.clone();
                if !a.retries.is_empty() {
                    step["retries"] = Json::Array(a.retries.clone());
                }
            }
            step["answer"] = match t.error {
                Some(_) => Json::Null,
                None => t.answer.to_json(),
            };
            step["usage"] = usage.unwrap_or(Json::Null);
            step["attempts"] = json!(t.attempts);
            step["millis"] = json!(t.millis as u64);
            step["source"] = json!(run.source);
            if t.from_cache {
                step["from"] = json!("cache");
            }
            if let Some(e) = &t.error {
                step["error"] = json!(e);
            }
            if t.failed_block {
                step["failed_block"] = json!(true);
            }
            step
        })
        .collect();
    let entry = &p.modules[run.module];
    let mut out = json!({
        "trace": FORMAT,
        "prom": env!("CARGO_PKG_VERSION"),
        "file": relative(p, &entry.path),
        "module": entry.rel,
        "flow": run.flow,
        "inputs": inputs,
        "started": run.started,
        "ended": run.ended,
        "millis": run.millis as u64,
        "outcome": outcome(run.result),
        "modules": modules,
        "steps": steps,
        "totals": {
            "questions": run.trace.len(),
            "input_tokens": tokens_in,
            "output_tokens": tokens_out,
            "cache_read_tokens": cached,
            "millis": millis as u64,
        },
    });
    if let Some(r) = run.replay_of {
        out["replay_of"] = json!(r);
    }
    // What the run was granted beyond the defaults (spec/system.md §7.2):
    // `[permissions]` of prom.toml, or `prom run --allow`.
    if !p.config.permissions.is_empty() {
        out["permissions"] = p.config.permissions.to_json();
    }
    out
}

/// A time as `2026-12-01T14:03:22Z`, from seconds since 1970 (UTC).
pub fn utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The start of a file name for a time given in milliseconds since 1970:
/// `2026-12-01T14-03-22.123Z`. Names made this way sort by time.
pub fn stamp(millis: u64) -> String {
    let t = utc(millis / 1000).replace(':', "-");
    format!("{}.{:03}Z", t.trim_end_matches('Z'), millis % 1000)
}

/// Milliseconds since 1970, now.
#[cfg(not(target_arch = "wasm32"))]
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Write a trace to `<root>/.prom-traces/<time>-<flow>.json` (see
/// [`stamp`]); `started` is in milliseconds since 1970. Returns the path
/// written.
#[cfg(not(target_arch = "wasm32"))]
pub fn write(
    root: &Path,
    started: u64,
    flow: &str,
    trace: &Json,
) -> std::io::Result<std::path::PathBuf> {
    let path = reserve(root, started, flow)?;
    fill(&path, trace)?;
    Ok(path)
}

/// Make an empty trace file for a run that is starting, so its name is
/// known (and taken) before the run ends: `<root>/.prom-traces/<time>-<flow>.json`,
/// or `...-<flow>-2.json` and so on when runs start in the same millisecond.
/// [`fill`] writes the trace into it.
#[cfg(not(target_arch = "wasm32"))]
pub fn reserve(root: &Path, started: u64, flow: &str) -> std::io::Result<std::path::PathBuf> {
    let dir = root.join(DIR);
    std::fs::create_dir_all(&dir)?;
    let stamp = stamp(started);
    for n in 1.. {
        let name = if n == 1 {
            format!("{stamp}-{flow}.json")
        } else {
            format!("{stamp}-{flow}-{n}.json")
        };
        let path = dir.join(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

/// Write a trace into a file made by [`reserve`]. The file changes from
/// empty to complete at once (a new file renamed over it), so a reader never
/// sees half a trace.
#[cfg(not(target_arch = "wasm32"))]
pub fn fill(path: &Path, trace: &Json) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(trace).unwrap_or_default() + "\n";
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = std::path::PathBuf::from(part);
    std::fs::write(&part, text)?;
    std::fs::rename(&part, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&part);
    })
}

/// A question as a trace file records it.
pub struct Step {
    pub module: String,
    pub flow: String,
    pub step: String,
    pub answer: Json,
    /// The question got no answer: why (`error` in the file).
    pub error: Option<String>,
    /// Asked in a `together` block that failed (`failed_block`).
    pub failed_block: bool,
    pub json: Json,
}

impl Step {
    /// Whether the question is on the run's path: answered, and its answer
    /// used. Steps of a failed `together` block, and questions that got no
    /// answer, are recorded but are not on the path.
    pub fn on_path(&self) -> bool {
        self.error.is_none() && !self.failed_block
    }

    /// `assess` (flow `handle` in /billing)
    pub fn describe(&self) -> String {
        describe(&self.module, &self.flow, &self.step)
    }
}

/// How a question is named in messages: `` `assess` (flow `handle` in /billing) ``.
pub fn describe(module: &str, flow: &str, step: &str) -> String {
    format!("`{step}` (flow `{flow}` in {module})")
}

/// A trace file, read back.
pub struct Recorded {
    pub json: Json,
    /// The entry file, relative to the project root.
    pub file: String,
    pub flow: String,
    pub inputs: Map<String, Json>,
    pub outcome: Json,
    /// Module and source hash of each module when the trace was recorded.
    pub modules: Vec<(String, String)>,
    pub steps: Vec<Step>,
}

impl Recorded {
    pub fn read(json: Json) -> Result<Recorded, String> {
        match json["trace"].as_u64() {
            Some(FORMAT) => {}
            Some(n) => {
                return Err(format!(
                    "this is a trace of version {n}; this prom reads version {FORMAT}"
                ));
            }
            None => return Err("this is not a prom trace (no `\"trace\": 1`)".into()),
        }
        let text = |j: &Json, k: &str| -> Result<String, String> {
            j[k].as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("the trace has no `{k}`"))
        };
        let mut steps = vec![];
        for s in json["steps"].as_array().into_iter().flatten() {
            steps.push(Step {
                module: text(s, "module")?,
                flow: text(s, "flow")?,
                step: text(s, "step")?,
                answer: s["answer"].clone(),
                error: s["error"].as_str().map(str::to_string),
                failed_block: s["failed_block"].as_bool().unwrap_or(false),
                json: s.clone(),
            });
        }
        let modules = json["modules"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| Some((m["module"].as_str()?.into(), m["hash"].as_str()?.into())))
            .collect();
        Ok(Recorded {
            file: text(&json, "file")?,
            flow: text(&json, "flow")?,
            inputs: json["inputs"].as_object().cloned().unwrap_or_default(),
            outcome: json["outcome"].clone(),
            modules,
            steps,
            json,
        })
    }

    /// The inputs of the run, as values.
    pub fn input_values(&self) -> HashMap<String, Value> {
        self.inputs
            .iter()
            .map(|(k, v)| (k.clone(), Value::from_json(v)))
            .collect()
    }

    /// The question a recorded step names in `p`, if its module is there.
    pub fn key(&self, p: &Project, s: &Step) -> Option<StepKey> {
        p.modules
            .iter()
            .position(|m| m.rel == s.module)
            .map(|m| StepKey {
                module: m,
                flow: s.flow.clone(),
                step: s.step.clone(),
            })
    }

    /// The modules whose source differs from when the trace was recorded,
    /// and those that are gone or new.
    pub fn changed_modules(&self, p: &Project) -> Vec<String> {
        let mut out = vec![];
        for (rel, h) in &self.modules {
            match p.modules.iter().find(|m| &m.rel == rel) {
                Some(m) if hash(p.sources.get(m.file).text()) == *h => {}
                _ => out.push(rel.clone()),
            }
        }
        for m in &p.modules {
            if !self.modules.iter().any(|(rel, _)| *rel == m.rel) {
                out.push(m.rel.clone());
            }
        }
        out
    }

    /// The steps on the run's path ([`Step::on_path`]), in order.
    pub fn path_steps(&self) -> impl Iterator<Item = &Step> {
        self.steps.iter().filter(|s| s.on_path())
    }

    /// The first place where the questions asked by a replay (`path`) part
    /// from the trace, described for a person. `None` when they are the same.
    pub fn divergence(&self, p: &Project, path: &[StepKey]) -> Option<String> {
        let steps: Vec<&Step> = self.path_steps().collect();
        for (i, s) in steps.iter().enumerate() {
            let Some(asked) = path.get(i) else {
                return Some(format!(
                    "question {} in the trace, {}, was not asked",
                    i + 1,
                    s.describe()
                ));
            };
            if self.key(p, s).as_ref() != Some(asked) {
                return Some(format!(
                    "question {} is {}, but the trace has {} there",
                    i + 1,
                    describe(&p.modules[asked.module].rel, &asked.flow, &asked.step),
                    s.describe()
                ));
            }
        }
        path.get(steps.len()).map(|asked| {
            format!(
                "question {} is {}, but the trace ends before it",
                steps.len() + 1,
                describe(&p.modules[asked.module].rel, &asked.flow, &asked.step)
            )
        })
    }
}

/// Answers each question from a trace, in the order the trace has them for
/// that question (like `pretend ... then ...`). Never calls the AI. A
/// question that got no answer in the trace fails again with the same
/// message, so a run that failed replays the same way.
pub struct Replay {
    answers: Mutex<HashMap<StepKey, VecDeque<Result<Json, String>>>>,
    rels: Vec<String>,
    /// The first question that could not be answered from the trace.
    pub diverged: Mutex<Option<String>>,
}

impl Replay {
    pub fn new(p: &Project, rec: &Recorded) -> Replay {
        let mut answers: HashMap<StepKey, VecDeque<Result<Json, String>>> = HashMap::new();
        for s in &rec.steps {
            if let Some(k) = rec.key(p, s) {
                let answer = match &s.error {
                    Some(e) => Err(e.clone()),
                    None => Ok(s.answer.clone()),
                };
                answers.entry(k).or_default().push_back(answer);
            }
        }
        Replay {
            answers: Mutex::new(answers),
            rels: p.modules.iter().map(|m| m.rel.clone()).collect(),
            diverged: Mutex::new(None),
        }
    }

    fn diverge(&self, why: String) -> Halt {
        let mut d = self.diverged.lock().unwrap();
        if d.is_none() {
            *d = Some(why.clone());
        }
        Halt::Error(format!("replay: {why}"))
    }
}

impl Ai for Replay {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        let key = req.key;
        let name = describe(&self.rels[key.module], &key.flow, &key.step);
        let next = self
            .answers
            .lock()
            .unwrap()
            .get_mut(key)
            .and_then(VecDeque::pop_front);
        let j = match next {
            Some(Ok(j)) => j,
            Some(Err(e)) => return Err(Halt::Error(e)),
            None => {
                return Err(self.diverge(format!(
                    "{name} is asked, but the trace has no answer for it"
                )));
            }
        };
        let value = match req.schema.read(&j) {
            Ok(v) => v,
            // An answer outside the list that went to `otherwise`.
            Err(e) if req.fallback => match req.schema.outside(&j) {
                Some(v) => v,
                None => {
                    return Err(self.diverge(format!(
                        "the recorded answer to {name} does not fit its type now: {e}"
                    )));
                }
            },
            Err(e) => {
                return Err(self.diverge(format!(
                    "the recorded answer to {name} does not fit its type now: {e}"
                )));
            }
        };
        Ok(Answer {
            value,
            usage: None,
            attempts: 0,
        })
    }
}

/// A value written as prom source, for a test: `"text"`, `12`, `yes`,
/// `billing`, `[1, 2]`, `{ a: 1 }`.
pub fn literal(v: &Value) -> String {
    match v {
        Value::Text(t) => quote(t.as_str()),
        Value::Choice(c) if is_plain_name(c.as_str()) => c.to_string(),
        Value::Choice(c) => quote(c.as_str()),
        Value::Int(n) => n.to_string(),
        Value::Num(n) if n.fract() == 0.0 => format!("{n:.1}"),
        Value::Num(n) => n.to_string(),
        Value::Bool(true) => "yes".into(),
        Value::Bool(false) => "no".into(),
        Value::Missing => "missing".into(),
        Value::List(items) => format!(
            "[{}]",
            items.iter().map(literal).collect::<Vec<_>>().join(", ")
        ),
        Value::Record(fields) if fields.is_empty() => "{}".into(),
        Value::Table(entries) if entries.is_empty() => "{}".into(),
        Value::Record(fields) => entries(fields.iter().map(|(k, v)| (&**k, v))),
        Value::Table(entries) => self::entries(entries.iter().map(|(k, v)| (k.as_str(), v))),
        // No literal is bytes: the list of their numbers, as `as bytes`
        // takes it.
        Value::Bytes(b) => format!(
            "[{}] as bytes",
            b.as_slice()
                .iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        // No literal is an open file.
        Value::Stream(s) => format!("missing # an open stream of {}", quote(s.path())),
        Value::Process(p) => format!("missing # a process of {}", quote(p.program())),
        Value::Channel(_) => "missing # a channel".into(),
        Value::Task(t) => format!("missing # a task of {}", quote(t.flow())),
        Value::Cell(_) => "missing # a shared cell".into(),
        Value::Listener(l) => format!(
            "missing # a listener on {}",
            quote(&l.address().to_string())
        ),
    }
}

/// `{ k: v, ... }`
fn entries<'v>(entries: impl Iterator<Item = (&'v str, &'v Value)>) -> String {
    format!(
        "{{ {} }}",
        entries
            .map(|(k, v)| format!("{k}: {}", literal(v)))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// Text in quotes, with the escapes prom reads (core.md §3.4).
pub fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:X}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Whether a choice answer can be written as a bare name.
fn is_plain_name(s: &str) -> bool {
    const WORDS: &[&str] = &[
        "use",
        "flow",
        "ask",
        "set",
        "add",
        "if",
        "else",
        "when",
        "otherwise",
        "for",
        "finish",
        "stop",
        "test",
        "pretend",
        "expect",
        "knowledge",
        "and",
        "or",
        "not",
        "is",
        "yes",
        "no",
        "true",
        "false",
        "missing",
        "together",
        "repeat",
        "break",
        "ensure",
        "wait",
        "as",
        "gives",
        "has",
        "one",
        "of",
        "list",
        "optional",
        "about",
        "answer",
        "using",
        "with",
        "to",
        "each",
        "in",
        "run",
        "hand",
        "over",
        "then",
        "steps",
        "from",
        "while",
    ];
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !WORDS.contains(&s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_utc() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc(1_796_135_002), "2026-12-01T14:23:22Z");
        assert_eq!(stamp(1_796_135_002_045), "2026-12-01T14-23-22.045Z");
    }

    #[test]
    fn literals_read_back_as_the_same_value() {
        let v = Value::list(vec![
            Value::text("a \"b\"\n"),
            Value::Choice("billing".into()),
            Value::Choice("không rõ".into()),
            Value::Choice("then".into()),
            Value::Int(-3),
            Value::Num(2.0),
            Value::Bool(true),
            Value::Missing,
        ]);
        assert_eq!(
            literal(&v),
            r#"["a \"b\"\n", billing, "không rõ", "then", -3, 2.0, yes, missing]"#
        );
    }
}
