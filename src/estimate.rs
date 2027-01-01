//! `prom run --estimate` and `prom test --estimate`: what the questions of a
//! run would send to the AI, and roughly what that would cost, without
//! calling any AI.
//!
//! It is worked out in prom, by `selfhost/estimate.prom` (spec/typed.md
//! §6.69), on what the prom parser read of each file of the project and the
//! flows each flow runs as the prom checker finds them: which questions can
//! be reached, with which model, documents and values, the schema of their
//! answers, the tokens and the totals per model. This module gives it the
//! project, and does what prom has no words for: it reads the documents a
//! question is given (files), writes the values known before the run as a
//! run sends them (JSON, read from `--input` or a test, with
//! [`provider::request_texts`]), and reads the price table each provider
//! gives (`prom-provider-<name> prices`, spec/providers.md; the core has
//! none). It decides nothing; src/cli/mod.rs prints what it gives.

use crate::project::Project;
use crate::provider::{self, Providers};
use crate::runtime::StepKey;
use crate::selfhost::{self, Session, record};
use crate::value::{Text, Value};
use serde_json::Value as Json;
use std::collections::HashMap;

/// For each flow (module, name), the flows it runs or hands over to, in
/// the order they are written.
pub type Calls = HashMap<(usize, String), Vec<(usize, String)>>;

/// Where an estimate starts: flow `flow` of module `module`, the values
/// known before the run, and the questions that will not reach the AI
/// (pretended in a test).
pub struct Start<'a> {
    pub module: usize,
    pub flow: &'a str,
    pub inputs: &'a HashMap<String, Value>,
    pub pretended: Vec<&'a StepKey>,
}

/// What one `ask` would send, estimated.
pub struct AskEstimate {
    /// The module of its flow.
    pub module: usize,
    pub step: String,
    /// The model the provider is asked for.
    pub model: String,
    /// Tokens of the `system` parts, the schema and the values known
    /// before the run.
    pub input_tokens: u64,
    /// Values the question is about that are only known while running.
    pub unknown: Vec<String>,
    /// Tokens of the smallest answer of the right shape.
    pub min_output_tokens: u64,
    /// Inside a `for each` or `repeat while`: asked once per round.
    pub in_loop: bool,
}

/// The estimated cost of the asks of one model.
pub struct ModelTotal {
    pub model: String,
    pub provider: String,
    pub asks: usize,
    pub input_tokens: u64,
    pub min_output_tokens: u64,
    /// The provider's limit for each answer, times the asks.
    pub max_output_tokens: Option<u64>,
    /// Low and high cost, and the currency, when the provider has a price.
    pub cost: Option<(f64, Option<f64>, String)>,
    pub as_of: Option<String>,
    /// The provider whose price table was used.
    pub priced_by: Option<String>,
}

/// The questions of each start, and the totals over all of them.
pub struct Estimate {
    /// For each start, in order, the questions it could ask.
    pub groups: Vec<Vec<AskEstimate>>,
    /// Per model, in the order the models are first met.
    pub totals: Vec<ModelTotal>,
    /// The total cost of the models with a price: low, high (unknown when
    /// a provider gives no limit for an answer) and the currency of the
    /// first; `None` when no model has a price.
    pub total: Option<(f64, Option<f64>, String)>,
    /// Whether every model has a price.
    pub complete: bool,
}

/// The questions reachable from each of `starts`, counted, and their
/// totals per model, with the prices of their providers. `calls` are the
/// flows each flow runs when they are known already (an executable made by
/// `prom build` carries them); otherwise the prom checker finds them.
/// Providers are asked for prices, never for answers.
pub fn estimate(
    p: &Project,
    calls: Option<&Calls>,
    starts: &[Start],
    providers: &Providers,
    use_cache: bool,
) -> Result<Estimate, String> {
    let root = p.root.display().to_string();
    selfhost::on_large_stack(|| {
        let mut s = match use_cache {
            true => Session::with_cache(crate::cache::SelfhostCache::new(
                &p.root,
                selfhost::sources_hash(),
            )),
            false => Session::new(),
        };
        let groups = plan(&mut s, p, calls, starts, &root)?;

        // What each question would send: its documents read, the values
        // known before the run written as a run writes them, measured in
        // characters.
        let mut sent = vec![];
        let mut unknowns = vec![];
        for (g, start) in groups.iter().zip(starts) {
            for a in g {
                let (system, input, unknown) = texts(p, a, start.inputs);
                let chars = |t: &str| t.chars().count() as i64;
                sent.push(record(vec![
                    ("model_id", field(a, "model_id").clone()),
                    ("provider", field(a, "provider").clone()),
                    (
                        "system_chars",
                        Value::Int(system.iter().map(|t| chars(t)).sum()),
                    ),
                    ("input_chars", Value::Int(chars(&input))),
                    ("schema_tokens", field(a, "schema_tokens").clone()),
                    ("least_tokens", field(a, "least_tokens").clone()),
                ]));
                unknowns.push(unknown);
            }
        }
        // The price table of each provider, in the order they are met.
        let mut tables = vec![];
        let mut asked: Vec<&str> = vec![];
        for a in groups.iter().flatten() {
            let provider = text(a, "provider");
            if asked.contains(&provider) {
                continue;
            }
            asked.push(provider);
            if let Some(table) = providers
                .prices(provider)
                .and_then(|(source, j)| prices(provider, &source, &j))
            {
                tables.push(table);
            }
        }
        let got = s.run(
            estimate_module()?,
            "estimate_of",
            vec![("sent", Value::list(sent)), ("prices", Value::list(tables))],
        )?;

        let mut counted = items(field(&got, "asks")).iter().zip(unknowns);
        let groups = groups
            .iter()
            .map(|g| {
                g.iter()
                    .map(|a| {
                        let (c, unknown) = counted.next().expect("one count for each question");
                        AskEstimate {
                            module: int(a, "module") as usize - 1,
                            step: text(a, "step").to_string(),
                            model: text(a, "model_id").to_string(),
                            input_tokens: int(c, "input_tokens") as u64,
                            unknown,
                            min_output_tokens: int(c, "min_output_tokens") as u64,
                            in_loop: matches!(field(a, "in_loop"), Value::Bool(true)),
                        }
                    })
                    .collect()
            })
            .collect();
        let totals = items(field(&got, "totals")).iter().map(total).collect();
        let total = match field(&got, "currency") {
            Value::Text(cur) => Some((
                number(&got, "low"),
                field(&got, "high").as_f64(),
                cur.to_string(),
            )),
            _ => None,
        };
        Ok(Estimate {
            groups,
            totals,
            total,
            complete: matches!(field(&got, "complete"), Value::Bool(true)),
        })
    })
}

fn estimate_module() -> Result<usize, String> {
    selfhost::selfhost()
        .estimate
        .ok_or_else(|| "the selfhost programs have no estimate.prom".to_string())
}

/// The questions reachable from each of `starts`, as `estimate.planned`s
/// (`asks_of`, or `asks_with` given `calls`).
fn plan(
    s: &mut Session,
    p: &Project,
    calls: Option<&Calls>,
    starts: &[Start],
    root: &str,
) -> Result<Vec<Vec<Value>>, String> {
    let m = estimate_module()?;
    // The files under the project's folder are only for problems, which
    // `calls_of` does not give: the documents stand for them, unlisted.
    let files = p
        .knowledge
        .iter()
        .map(|k| Value::text(k.rel.as_str()))
        .collect();
    let mut inputs = vec![
        (
            "project",
            s.project_value_listing(p, &[], root, Some(files))?,
        ),
        ("models", models(p)),
        ("starts", Value::list(starts.iter().map(start).collect())),
    ];
    let planned = match calls {
        Some(c) => {
            inputs.push(("calls", calls_value(p, c)));
            s.run(m, "asks_with", inputs)?
        }
        None => s.run(m, "asks_of", inputs)?,
    };
    Ok(items(&planned).iter().map(|g| items(g).to_vec()).collect())
}

/// The models of prom.toml, as `estimate.model`s.
fn models(p: &Project) -> Value {
    Value::list(
        p.config
            .models
            .iter()
            .map(|(name, m)| {
                record(vec![
                    ("name", Value::text(name.as_str())),
                    ("model", Value::text(m.model.as_str())),
                    ("provider", Value::text(m.provider.as_str())),
                ])
            })
            .collect(),
    )
}

/// A start as `estimate.start`: modules from 1.
fn start(s: &Start) -> Value {
    let key = |k: &StepKey| format!("{} {} {}", k.module + 1, k.flow, k.step);
    record(vec![
        ("module", Value::Int(s.module as i64 + 1)),
        ("flow_name", Value::text(s.flow)),
        (
            "known",
            Value::list(s.inputs.keys().map(|k| Value::text(k.as_str())).collect()),
        ),
        (
            "pretended",
            Value::list(s.pretended.iter().map(|k| Value::text(key(k))).collect()),
        ),
    ])
}

/// `calls` as `checker.calls_of` gives them: `<module> <flow>` to the
/// flows it runs.
fn calls_value(p: &Project, calls: &Calls) -> Value {
    let name = |(m, flow): &(usize, String)| format!("{} {flow}", p.modules[*m].rel);
    Value::table_of(
        calls
            .iter()
            .map(|(caller, callees)| {
                let callees = callees.iter().map(|c| Value::text(name(c))).collect();
                (Text::from(name(caller)), Value::list(callees))
            })
            .collect(),
    )
}

/// The `system` parts and the `input` of planned question `a` as a run
/// would send them, and the values it is about that are known only while
/// running. `known` are the values given before the run: a flow it runs is
/// given those of them its inputs name, unchanged.
fn texts(
    p: &Project,
    a: &Value,
    known: &HashMap<String, Value>,
) -> (Vec<String>, String, Vec<String>) {
    let mut values = vec![];
    let mut unknown = vec![];
    for x in items(field(a, "about")) {
        let name = text(x, "name").to_string();
        let path: Vec<&str> = items(field(x, "path")).iter().map(as_text).collect();
        let found = match field(x, "known") {
            Value::Bool(true) if matches!(field(x, "whole"), Value::Bool(true)) => {
                known.get(path[0]).cloned()
            }
            Value::Bool(true) => lookup(known, &path),
            _ => None,
        };
        match found {
            Some(v) => values.push((name, v)),
            None => unknown.push(name),
        }
    }
    // A document that cannot be read is left out, as a run would stop on it.
    let documents: Vec<(String, String)> = items(field(a, "documents"))
        .iter()
        .filter_map(|d| {
            let text_of = crate::runtime::read_text(p, &p.root.join(text(d, "path"))).ok()?;
            Some((text(d, "name").to_string(), text_of))
        })
        .collect();
    let (system, input) = provider::request_texts(text(a, "prompt"), &documents, &values);
    (system, input, unknown)
}

/// The value at `path` (a name and fields) among the known values.
fn lookup(known: &HashMap<String, Value>, path: &[&str]) -> Option<Value> {
    let (first, rest) = path.split_first()?;
    let mut j = known.get(*first)?.to_json();
    for f in rest {
        j = j.get(*f)?.clone();
    }
    Some(Value::from_json(&j))
}

/// A `prices` response (spec/providers.md) as `estimate.prices`, for
/// `provider` of prom.toml. `None` when it is not one.
fn prices(provider: &str, source: &str, j: &Json) -> Option<Value> {
    let models = j["models"]
        .as_object()?
        .iter()
        .filter_map(|(k, v)| {
            let price = record(vec![
                ("input", Value::Num(v["input"].as_f64()?)),
                ("output", Value::Num(v["output"].as_f64()?)),
            ]);
            Some((Text::from(k.as_str()), price))
        })
        .collect();
    let optional = |v: Option<Value>| v.unwrap_or(Value::Missing);
    Some(record(vec![
        ("provider", Value::text(provider)),
        ("source", Value::text(source)),
        (
            "currency",
            Value::text(j["currency"].as_str().unwrap_or("USD")),
        ),
        (
            "per",
            Value::Num(
                j["per_tokens"]
                    .as_f64()
                    .filter(|n| *n > 0.0)
                    .unwrap_or(1_000_000.0),
            ),
        ),
        (
            "max_output_tokens",
            optional(
                j["max_output_tokens"]
                    .as_u64()
                    .and_then(|n| i64::try_from(n).ok())
                    .map(Value::Int),
            ),
        ),
        ("as_of", optional(j["as_of"].as_str().map(Value::text))),
        ("models", Value::table_of(models)),
    ]))
}

/// A `model_total` of `estimate.prom`.
fn total(t: &Value) -> ModelTotal {
    let optional_text = |name: &str| match field(t, name) {
        Value::Text(s) => Some(s.to_string()),
        _ => None,
    };
    let cost = matches!(field(t, "priced"), Value::Bool(true)).then(|| {
        (
            number(t, "low"),
            field(t, "high").as_f64(),
            text(t, "currency").to_string(),
        )
    });
    ModelTotal {
        model: text(t, "model").to_string(),
        provider: text(t, "provider").to_string(),
        asks: int(t, "asks") as usize,
        input_tokens: int(t, "input_tokens") as u64,
        min_output_tokens: int(t, "min_output_tokens") as u64,
        max_output_tokens: match field(t, "max_output_tokens") {
            Value::Int(n) => Some(*n as u64),
            _ => None,
        },
        cost,
        as_of: optional_text("as_of"),
        priced_by: optional_text("priced_by"),
    }
}

fn field<'v>(v: &'v Value, name: &str) -> &'v Value {
    match v {
        Value::Record(r) => r.get(name).unwrap_or(&Value::Missing),
        _ => &Value::Missing,
    }
}

fn items(v: &Value) -> &[Value] {
    match v {
        Value::List(items) => items,
        _ => &[],
    }
}

fn as_text(v: &Value) -> &str {
    match v {
        Value::Text(t) | Value::Choice(t) => t,
        _ => "",
    }
}

fn text<'v>(v: &'v Value, name: &str) -> &'v str {
    as_text(field(v, name))
}

fn int(v: &Value, name: &str) -> i64 {
    match field(v, name) {
        Value::Int(n) => *n,
        _ => 0,
    }
}

fn number(v: &Value, name: &str) -> f64 {
    field(v, name).as_f64().unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decls::Decl;
    use crate::runtime::{AskRequest, Runtime};
    use std::path::{Path, PathBuf};

    fn repo() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    /// Every `.prom`, `.md` and `prom.toml` file of a folder, as (name,
    /// text).
    fn folder_files(dir: &Path) -> Vec<(String, String)> {
        let mut out = vec![];
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with(".prom") || name.ends_with(".md") || name == "prom.toml" {
                out.push((name, std::fs::read_to_string(e.path()).unwrap()));
            }
        }
        out.sort();
        out
    }

    /// Every `ask` of `stmts` (lines of the prom parser's tree), in every
    /// branch.
    fn asks_in<'a>(stmts: &'a [Value], out: &mut Vec<&'a Value>) {
        let block = |s: &'a Value, name: &str, out: &mut Vec<&'a Value>| {
            if let Value::List(b) = field(s, name) {
                asks_in(b, out);
            }
        };
        for s in stmts {
            match text(s, "kind") {
                "ask" => out.push(s),
                "if" => {
                    block(s, "body", out);
                    block(s, "else_body", out);
                }
                "when" => {
                    if let Value::List(arms) = field(s, "arms") {
                        for arm in arms.iter() {
                            block(arm, "body", out);
                        }
                    }
                    block(s, "otherwise_body", out);
                }
                "for_each" | "for_range" | "repeat_while" => block(s, "body", out),
                "together" => block(s, "branches", out),
                _ => {}
            }
        }
    }

    /// A project with the shapes the examples have few of: choices with
    /// fields and descriptions, optional fields, types of other modules
    /// (by `use ... as` and by name), lists of lists, quotes, backslashes,
    /// control characters and letters beyond ASCII in descriptions and
    /// answers.
    const SYNTHETIC_0: &str = r#"use /shapes as sh
use /other

mood is one of:
    happy    "Glad \"really\" — ữ"
    sad
    "so so"  "tab	and ctrl"

step is one of:
    done has:
        at: integer
        note: text, optional    "why \\ it ended"
    waiting
    failed has:
        reason: text
        cause: text

part has:
    name: text   "the name"
    size: number, optional
    flag: yes/no
    tags: list of text
    moods: list of mood
    inner: sh.box, optional

flow go message as part, gives text:
    ask a about message, answer is part:
        Hi.
    ask b about name of message and message, answer is one of "yes ok", nope, "maybe so", "ữ":
        Which?
    ask c, answer is step:
        Go.
    ask d, answer is list of sh.box, using fast:
        Go.
    ask e, answer is other.thing:
        Go.
    ask f, answer is mood:
        Go.
    ask h, answer is integer:
        Go.
    ask i, answer is number:
        Go.
    ask j, answer is yes/no:
        Go.
    ask k, answer is list of list of step:
        Go.
    for each x in [1, 2]:
        ask l, answer is text:
            Go.
    finish with "ok"
"#;
    const SYNTHETIC_1: &str = r#"thing has:
    parts: list of thing_part
    s: step2

thing_part has:
    x: integer

step2 is one of:
    a has:
        k: text
    b
"#;
    const SYNTHETIC_2: &str = r#"[models.default]
provider = "auto"
model = "m1"

[models.fast]
provider = "fakep"
model = "m2"
"#;
    const SYNTHETIC_3: &str = r#"box has:
    w: integer
    h: integer, optional  "height"
    label: text
"#;
    const SYNTHETIC: &[(&str, &str)] = &[
        ("main.prom", SYNTHETIC_0),
        ("other.prom", SYNTHETIC_1),
        ("prom.toml", SYNTHETIC_2),
        ("shapes.prom", SYNTHETIC_3),
    ];

    /// The schema `estimate.prom` writes for each question is the one a
    /// run sends, character for character, for every question of every
    /// flow of the example projects and the test fixtures.
    #[test]
    fn schemas_are_the_ones_a_run_sends() {
        // Each folder with a prom.toml as one project, and each file of
        // the others alone, with the documents next to it.
        let mut projects: Vec<(PathBuf, Vec<(String, String)>)> = vec![];
        let mut todo = vec![repo().join("examples"), repo().join("tests/fixtures")];
        while let Some(dir) = todo.pop() {
            let files = folder_files(&dir);
            if files.iter().any(|(n, _)| n == "prom.toml") {
                projects.push((dir.clone(), files));
            } else {
                for (n, t) in &files {
                    if n.ends_with(".prom") {
                        let mut one: Vec<(String, String)> = files
                            .iter()
                            .filter(|(m, _)| m.ends_with(".md"))
                            .cloned()
                            .collect();
                        one.push((n.clone(), t.clone()));
                        projects.push((dir.join(n), one));
                    }
                }
            }
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                if e.path().is_dir() {
                    todo.push(e.path());
                }
            }
        }
        projects.push((
            PathBuf::from("synthetic"),
            SYNTHETIC
                .iter()
                .map(|(n, t)| (n.to_string(), t.to_string()))
                .collect(),
        ));
        let mut compared = 0;
        for (dir, files) in projects {
            let refs: Vec<(&str, &str)> = files
                .iter()
                .map(|(n, t)| (n.as_str(), t.as_str()))
                .collect();
            let (p, _) = crate::project::from_memory(&refs);
            let none = Providers::in_dirs(vec![]);
            let rt = Runtime::new(&p, &none);
            let inputs = HashMap::new();
            let mut starts = vec![];
            for (m, module) in p.modules.iter().enumerate() {
                for d in &module.decls().decls {
                    if let Decl::Flow(f) = d {
                        starts.push(Start {
                            module: m,
                            flow: &f.name,
                            inputs: &inputs,
                            pretended: vec![],
                        });
                    }
                }
            }
            // A project the checker finds errors in is never estimated.
            let Ok(groups) = selfhost::on_large_stack(|| {
                plan(&mut Session::new(), &p, Some(&Calls::new()), &starts, "")
            }) else {
                continue;
            };
            for (s, planned) in starts.iter().zip(&groups) {
                // The questions as written: this test reads the prom
                // parser's tree.
                let source = p.sources.get(p.modules[s.module].file).text();
                let read = selfhost::read_once(source).unwrap();
                let Value::List(decls) = field(field(&read, "tree"), "declarations") else {
                    panic!("a tree");
                };
                let flow = decls
                    .iter()
                    .find(|d| text(d, "kind") == "flow" && text(d, "name") == s.flow)
                    .unwrap();
                let Value::List(body) = field(flow, "body") else {
                    panic!("a body");
                };
                let mut asks = vec![];
                asks_in(body, &mut asks);
                // Those whose model prom.toml has, in order.
                asks.retain(|x| {
                    let model = match field(x, "using") {
                        Value::Missing => "default",
                        _ => text(x, "using"),
                    };
                    p.config.models.contains_key(model)
                });
                assert_eq!(asks.len(), planned.len(), "{} {}", dir.display(), s.flow);
                for (a, ask) in planned.iter().zip(asks) {
                    assert_eq!(text(a, "step"), text(ask, "name"));
                    let key = StepKey {
                        module: s.module,
                        flow: s.flow.to_string(),
                        step: text(ask, "name").to_string(),
                    };
                    let answer = crate::decls_read::type_name(field(ask, "answer")).unwrap();
                    let schema = rt.schema(s.module, &answer);
                    let model = p.config.models.values().next().unwrap();
                    let req = AskRequest {
                        key: &key,
                        prompt: text(ask, "prompt"),
                        schema: &schema,
                        documents: vec![],
                        values: vec![],
                        model,
                        fallback: false,
                        retries: Default::default(),
                        from_cache: Default::default(),
                    };
                    let body = provider::request(&req);
                    assert_eq!(
                        text(a, "schema"),
                        body["schema"].to_string(),
                        "{} {}",
                        dir.display(),
                        key.step
                    );
                    assert_eq!(text(a, "prompt"), text(ask, "prompt"));
                    compared += 1;
                }
            }
        }
        assert!(compared > 90, "only {compared} questions compared");
    }
}
