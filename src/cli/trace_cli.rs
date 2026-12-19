//! The command line for traces: saving the trace of `prom run`, and the
//! `prom trace` and `prom replay` commands (spec/trace.md).

use super::{load_checked, paint};
use crate::ast::FlowDecl;
use crate::project::Project;
use crate::runtime::{Halt, Runtime, StepKey, TraceEntry};
use crate::testing;
use crate::trace::{self, Recorded, Replay, Run};
use crate::value::Value;
use serde_json::Value as Json;
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

/// When a run started, for its trace.
pub struct Clock {
    /// Milliseconds since 1970.
    millis: u64,
    at: Instant,
}

impl Clock {
    pub fn start() -> Clock {
        Clock {
            millis: trace::now(),
            at: Instant::now(),
        }
    }
}

/// What to write in a trace besides the run itself.
pub struct Save<'a> {
    pub source: &'a str,
    pub provider: &'a dyn Fn(&str) -> String,
    pub replay_of: Option<&'a str>,
}

/// Write the trace of a run to `.prom-traces/` and say where it went. A
/// trace that cannot be written is a warning: the run itself went fine.
#[allow(clippy::too_many_arguments)]
pub fn save(
    project: &Project,
    m: usize,
    flow: &FlowDecl,
    inputs: &HashMap<String, Value>,
    result: &Result<Value, Halt>,
    entries: &[TraceEntry],
    clock: Clock,
    how: Save,
    color: bool,
) {
    let millis = clock.at.elapsed().as_millis();
    let json = trace::to_json(&Run {
        project,
        module: m,
        flow: &flow.name.name,
        inputs,
        started: trace::utc(clock.millis / 1000),
        ended: trace::utc((clock.millis + millis as u64) / 1000),
        millis,
        result,
        trace: entries,
        source: how.source,
        provider: how.provider,
        replay_of: how.replay_of,
    });
    match trace::write(&project.root, clock.millis, &flow.name.name, &json) {
        Ok(path) => {
            let cwd = std::env::current_dir().unwrap_or_default();
            let shown = path.strip_prefix(&cwd).unwrap_or(&path);
            eprintln!(
                "{}",
                paint(color, "2", &format!("trace: {}", shown.display()))
            );
        }
        Err(e) => eprintln!(
            "{} cannot write the trace to {}: {e}",
            paint(color, "1;33", "warning:"),
            project.root.join(trace::DIR).display()
        ),
    }
}

fn read_trace(cmd: &str, file: &str) -> Result<Recorded, ExitCode> {
    let text = std::fs::read_to_string(file).map_err(|e| {
        eprintln!("prom {cmd}: cannot read {file}: {e}");
        ExitCode::from(2)
    })?;
    let json: Json = serde_json::from_str(&text).map_err(|e| {
        eprintln!("prom {cmd}: {file} is not JSON: {e}");
        ExitCode::from(2)
    })?;
    Recorded::read(json).map_err(|e| {
        eprintln!("prom {cmd}: {file}: {e}");
        ExitCode::from(2)
    })
}

fn duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.1} s", ms as f64 / 1000.0)
    }
}

fn compact(j: &Json) -> String {
    serde_json::to_string(j).unwrap_or_default()
}

/// `prom trace <trace.json>`: a trace, for people.
pub fn cmd_trace(args: &[String]) -> ExitCode {
    let [file] = args else {
        eprintln!("prom trace: give one trace file, e.g. `prom trace .prom-traces/<file>.json`");
        return ExitCode::from(2);
    };
    let rec = match read_trace("trace", file) {
        Ok(r) => r,
        Err(code) => return code,
    };
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    print!("{}", show(&rec, file, color));
    ExitCode::SUCCESS
}

/// The human view of a trace.
pub fn show(rec: &Recorded, file: &str, color: bool) -> String {
    let j = &rec.json;
    let dim = |s: &str| paint(color, "2", s);
    let bold = |s: &str| paint(color, "1", s);
    let mut out = String::new();
    let mut line = |s: String| {
        out.push_str(&s);
        out.push('\n');
    };
    line(format!(
        "{} {}",
        bold("trace"),
        dim(&format!(
            "{file}  (prom {}, trace format {})",
            j["prom"].as_str().unwrap_or("?"),
            trace::FORMAT
        ))
    ));
    line(format!(
        "{}      {}, flow {}",
        dim("run"),
        rec.file,
        rec.flow
    ));
    line(format!(
        "{}  {}, took {}",
        dim("started"),
        j["started"].as_str().unwrap_or("?"),
        duration(j["millis"].as_u64().unwrap_or(0))
    ));
    if let Some(r) = j["replay_of"].as_str() {
        line(format!("{}   a replay of {r}, no AI calls", dim("replay")));
    }
    for (k, v) in &rec.inputs {
        line(format!("{}    {k}: {}", dim("input"), compact(v)));
    }

    for (i, s) in rec.steps.iter().enumerate() {
        let sj = &s.json;
        line(String::new());
        line(format!(
            "{} {}  {}",
            bold(&format!("{}.", i + 1)),
            bold(&s.step),
            dim(&format!(
                "flow {} in {}, {} via {}",
                s.flow,
                s.module,
                sj["model"].as_str().unwrap_or("?"),
                sj["provider"].as_str().unwrap_or("?")
            ))
        ));
        if let Some(prompt) = sj["prompt"].as_str() {
            line(format!("   {}", dim("prompt")));
            for l in prompt.lines() {
                line(format!("     {l}"));
            }
        }
        if let Some(values) = sj["values"].as_array() {
            if values.is_empty() {
                line(format!("   {}   none", dim("values")));
            } else {
                line(format!("   {}", dim("values")));
                for v in values {
                    line(format!(
                        "     {}: {}",
                        v["name"].as_str().unwrap_or("?"),
                        compact(&v["value"])
                    ));
                }
            }
        }
        if let Some(docs) = sj["documents"].as_array()
            && !docs.is_empty()
        {
            let names: Vec<&str> = docs.iter().filter_map(Json::as_str).collect();
            line(format!("   {}  {}", dim("documents"), names.join(", ")));
        }
        for (n, r) in sj["retries"].as_array().into_iter().flatten().enumerate() {
            line(format!(
                "   {}  {} {}",
                dim(&format!("attempt {}", n + 1)),
                compact(&r["answer"]),
                paint(
                    color,
                    "33",
                    &format!("(asked again: {})", r["problem"].as_str().unwrap_or("?"))
                )
            ));
        }
        match &s.error {
            Some(e) => line(format!(
                "   {}    {}",
                dim("error"),
                paint(color, "1;31", e)
            )),
            None => line(format!(
                "   {}   {}",
                dim("answer"),
                paint(color, "32", &compact(&s.answer))
            )),
        }
        if s.failed_block {
            line(format!(
                "   {}",
                paint(
                    color,
                    "33",
                    "in a `together` block that failed: this answer was not used"
                )
            ));
        }
        let usage = &sj["usage"];
        let tokens = if usage.is_object() {
            let n = |k: &str| usage[k].as_u64().unwrap_or(0);
            let cached = n("cache_read_tokens");
            format!(
                "{} in / {} out{}",
                n("input_tokens"),
                n("output_tokens"),
                if cached > 0 {
                    format!(", {cached} cached")
                } else {
                    String::new()
                }
            )
        } else {
            "no tokens".into()
        };
        let source = match (sj["source"].as_str(), sj["from"].as_str()) {
            (Some("replay"), _) => "replayed from a trace",
            (_, Some("cache")) => "reused from the answer cache",
            _ => "from the AI",
        };
        line(format!(
            "   {}",
            dim(&format!(
                "{tokens}, {} attempt(s), {}, {source}",
                sj["attempts"].as_u64().unwrap_or(0),
                duration(sj["millis"].as_u64().unwrap_or(0))
            ))
        ));
    }

    line(String::new());
    let o = &rec.outcome;
    let outcome = match o["kind"].as_str() {
        Some("finished") => format!("finished with {}", compact(&o["value"])),
        Some("stopped") => paint(
            color,
            "1;33",
            &format!("stopped: {}", o["message"].as_str().unwrap_or("")),
        ),
        _ => paint(
            color,
            "1;31",
            &format!("error: {}", o["message"].as_str().unwrap_or("")),
        ),
    };
    line(format!("{}  {outcome}", bold("outcome")));
    let t = &j["totals"];
    let n = |k: &str| t[k].as_u64().unwrap_or(0);
    line(format!(
        "{}   {} question(s), {} in / {} out tokens{}, {} asking of {} in all",
        bold("totals"),
        n("questions"),
        n("input_tokens"),
        n("output_tokens"),
        if n("cache_read_tokens") > 0 {
            format!(" ({} cached)", n("cache_read_tokens"))
        } else {
            String::new()
        },
        duration(n("millis")),
        duration(j["millis"].as_u64().unwrap_or(0))
    ));
    out
}

/// The project root of a trace: the folder that holds `.prom-traces/`, or
/// the current folder for a trace kept somewhere else.
fn root_of(file: &str) -> PathBuf {
    let path = Path::new(file);
    match path.parent() {
        Some(dir) if dir.file_name().is_some_and(|n| n == trace::DIR) => {
            dir.parent().map(Path::to_path_buf).unwrap_or_default()
        }
        _ => std::env::current_dir().unwrap_or_default(),
    }
}

/// `prom replay <trace.json> [--to-test] [--show] [--no-trace]
/// [--rust-frontend | --selfhost | --selfhost=compare]`.
pub fn cmd_replay(args: &[String]) -> ExitCode {
    let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let (mut file, mut to_test, mut show_only, mut no_trace) = (None, false, false, false);
    let mut front = super::Front::standard();
    for a in args {
        match a.as_str() {
            _ if let Some(f) = super::Front::from_flag(a) => front = f,
            "--to-test" => to_test = true,
            "--show" => show_only = true,
            "--no-trace" => no_trace = true,
            _ if file.is_none() && !a.starts_with("--") => file = Some(a.clone()),
            _ => {
                eprintln!("prom replay: unexpected `{a}`");
                return ExitCode::from(2);
            }
        }
    }
    let Some(file) = file else {
        eprintln!("prom replay: give a trace file, e.g. `prom replay .prom-traces/<file>.json`");
        return ExitCode::from(2);
    };
    if show_only {
        return cmd_trace(&[file]);
    }
    let rec = match read_trace("replay", &file) {
        Ok(r) => r,
        Err(code) => return code,
    };
    let program = root_of(&file).join(&rec.file);
    if !program.is_file() {
        eprintln!(
            "{} the traced program {} is not there",
            paint(color, "1;31", "error:"),
            program.display()
        );
        return ExitCode::FAILURE;
    }
    let Some(project) = load_checked(&program, true, front) else {
        return ExitCode::FAILURE;
    };
    let Some(m) = project.entry else {
        eprintln!("prom replay: {} is not in its project", program.display());
        return ExitCode::FAILURE;
    };

    let replay = Replay::new(&project, &rec);
    let mut rt = Runtime::new(&project, &replay);
    rt.record = true;
    let Some(flow) = rt.flow(m, &rec.flow) else {
        eprintln!(
            "{} diverged: the flow `{}` is no longer in {}",
            paint(color, "1;31", "replay"),
            rec.flow,
            rec.file
        );
        return ExitCode::FAILURE;
    };
    let inputs = rec.input_values();
    let clock = Clock::start();
    let result = rt.run(m, flow, inputs.clone());

    // The earliest difference: a question asked in another place, or the
    // first question the trace could not answer.
    let prefix_same = rt
        .path
        .iter()
        .zip(rec.path_steps())
        .all(|(k, s)| rec.key(&project, s).as_ref() == Some(k));
    let diverged = match (replay.diverged.lock().unwrap().take(), prefix_same) {
        (Some(d), true) => Some(d),
        _ => rec.divergence(&project, &rt.path),
    };

    if to_test {
        return print_test(&project, m, flow, &rec, &rt, &result, diverged, color);
    }

    eprintln!(
        "{}",
        paint(
            color,
            "2",
            &format!(
                "replay {file}: {}, flow {} (no AI calls)",
                rec.file, rec.flow
            )
        )
    );
    compare_steps(&project, &rec, &rt.trace, color);
    let now = trace::outcome(&result);
    let same = diverged.is_none() && now == rec.outcome;
    if let Some(d) = &diverged {
        eprintln!("{} {d}", paint(color, "1;31", "diverged:"));
    } else {
        let changed = rec.changed_modules(&project);
        if !changed.is_empty() {
            eprintln!(
                "{} the program changed since this trace was recorded ({}); the questions asked are the same",
                paint(color, "1;33", "note:"),
                changed.join(", ")
            );
        }
    }
    if same {
        eprintln!("{} the same as recorded", paint(color, "32", "outcome:"));
    } else {
        eprintln!(
            "{} recorded {}, now {}",
            paint(color, "1;31", "outcome differs:"),
            describe_outcome(&rec.outcome),
            describe_outcome(&now)
        );
    }
    if !no_trace {
        save(
            &project,
            m,
            flow,
            &inputs,
            &result,
            &rt.trace,
            clock,
            Save {
                source: "replay",
                provider: &|p: &str| p.to_string(),
                replay_of: Some(&file),
            },
            color,
        );
    }
    print_result(&result, color);
    if same {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn describe_outcome(o: &Json) -> String {
    match o["kind"].as_str() {
        Some("finished") => format!("finished with {}", compact(&o["value"])),
        Some(kind) => format!("{kind}: {}", o["message"].as_str().unwrap_or("")),
        None => "nothing".into(),
    }
}

/// One line per question: what was answered, and whether the AI would have
/// seen the same request as when the trace was recorded.
fn compare_steps(p: &Project, rec: &Recorded, now: &[TraceEntry], color: bool) {
    let n = rec.steps.len().max(now.len());
    for i in 0..n {
        let (label, status) = match (rec.steps.get(i), now.get(i)) {
            (Some(s), Some(t)) if rec.key(p, s).as_ref() == Some(&t.key) => {
                let before = &s.json["request"];
                let after = t.asked.as_ref().map(|a| &a.request);
                let changed: Vec<&str> = ["system", "input", "schema"]
                    .into_iter()
                    .filter(|k| after.is_some_and(|a| a[*k] != before[*k]))
                    .collect();
                let status = if before.is_null() {
                    paint(color, "2", "replayed")
                } else if changed.is_empty() {
                    paint(color, "2", "replayed, same request")
                } else {
                    paint(
                        color,
                        "1;33",
                        &format!("replayed, request changed: {}", changed.join(", ")),
                    )
                };
                let answer = match &t.error {
                    Some(_) => "no answer".to_string(),
                    None => short(&t.answer),
                };
                (format!("{} -> {answer}", s.step), status)
            }
            (Some(s), Some(t)) => (
                t.key.step.clone(),
                paint(color, "1;31", &format!("asked instead of {}", s.describe())),
            ),
            (Some(s), None) => (s.step.clone(), paint(color, "1;31", "not asked")),
            (None, Some(t)) => (t.key.step.clone(), paint(color, "1;31", "not in the trace")),
            (None, None) => unreachable!(),
        };
        eprintln!("  {}. {label}  {status}", i + 1);
    }
}

fn short(v: &Value) -> String {
    let s = trace::literal(v);
    if s.chars().count() > 60 {
        format!("{}…", s.chars().take(60).collect::<String>())
    } else {
        s
    }
}

fn print_result(result: &Result<Value, Halt>, color: bool) {
    match result {
        Ok(Value::Missing) => {}
        Ok(Value::Text(s)) => println!("{s}"),
        Ok(v) => println!(
            "{}",
            serde_json::to_string_pretty(&v.to_json()).unwrap_or_default()
        ),
        Err(Halt::Stop(msg)) => eprintln!("{} {msg}", paint(color, "1;33", "stopped:")),
        Err(Halt::Error(e) | Halt::NeedsAi(e)) => {
            eprintln!("{} {e}", paint(color, "1;31", "error:"))
        }
    }
}

/// `prom replay <trace> --to-test`: print a `test` block with the trace's
/// inputs, a `pretend` for every question, and the path and result, or the
/// stop message.
#[allow(clippy::too_many_arguments)]
fn print_test(
    p: &Project,
    m: usize,
    flow: &FlowDecl,
    rec: &Recorded,
    rt: &Runtime,
    result: &Result<Value, Halt>,
    diverged: Option<String>,
    color: bool,
) -> ExitCode {
    let fail = |why: String| {
        eprintln!("{} {why}", paint(color, "1;31", "cannot make a test:"));
        ExitCode::FAILURE
    };
    if let Some(d) = diverged {
        return fail(format!("the replay diverged: {d}"));
    }
    let expect = match result {
        Ok(_) if rt.path.is_empty() => {
            return fail("no question was asked, so there is nothing to pretend".into());
        }
        Ok(_) => None,
        Err(Halt::Stop(msg)) => Some(format!("expect stop: {}", trace::quote(msg))),
        Err(Halt::Error(e) | Halt::NeedsAi(e)) => {
            return fail(format!("the run ended with an error, not a result: {e}"));
        }
    };
    if trace::outcome(result) != rec.outcome {
        eprintln!(
            "{} the program now ends differently than when the trace was recorded; the test follows the program as it is now",
            paint(color, "1;33", "note:")
        );
    }
    let fname = flow.name.name.as_str();
    let name = |k: &StepKey| testing::question_name(p, m, fname, k);

    let started = rec.json["started"].as_str().unwrap_or("a past run");
    let several = rt.flows(m).len() > 1;
    let mut out = format!(
        "test {}{}:\n",
        trace::quote(&format!("recorded run {started}")),
        if several {
            format!(" for {fname}")
        } else {
            String::new()
        }
    );
    let inputs = rec.input_values();
    for i in &flow.inputs {
        let v = inputs
            .get(&i.name.name)
            .map(|v| {
                rt.input_schema(m, i)
                    .conform(v)
                    .unwrap_or_else(|_| v.clone())
            })
            .unwrap_or(Value::Missing);
        out.push_str(&format!("    {}: {}\n", i.name.name, trace::literal(&v)));
    }
    let mut order: Vec<&StepKey> = vec![];
    let mut answers: HashMap<&StepKey, Vec<String>> = HashMap::new();
    for t in &rt.trace {
        if !answers.contains_key(&t.key) {
            order.push(&t.key);
        }
        answers
            .entry(&t.key)
            .or_default()
            .push(trace::literal(&t.answer));
    }
    for k in &order {
        let Some(n) = name(k) else {
            return fail(format!(
                "a test cannot name {}",
                trace::describe(&p.modules[k.module].rel, &k.flow, &k.step)
            ));
        };
        out.push_str(&format!(
            "    pretend {n} is {}\n",
            answers[k].join(" then ")
        ));
    }
    let expect = match expect {
        Some(e) => e,
        None => {
            let mut steps = vec![];
            for k in &rt.path {
                match name(k) {
                    Some(n) => steps.push(n),
                    None => return fail(format!("a test cannot name `{}`", k.step)),
                }
            }
            format!("expect steps: {}", steps.join(", "))
        }
    };
    out.push_str(&format!("    {expect}\n"));
    if let (Ok(v), Some(_)) = (result, &flow.gives) {
        out.push_str(&format!("    expect result: {}\n", trace::literal(v)));
    }
    print!("{out}");
    ExitCode::SUCCESS
}
