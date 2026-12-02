//! `prom run --estimate` and `prom test --estimate`: what the questions of a
//! run would send to the AI, and roughly what that would cost, without
//! calling any AI.
//!
//! Every `ask` that can be reached from the flow is counted once: the asks
//! of the flow, in every branch, and those of the flows it runs or hands
//! over to (found by `prom check`). Which branch a run takes depends on the
//! answers, so this is an upper bound on the questions asked, except that
//! an `ask` inside a loop is asked once per round.
//!
//! Tokens are not counted with a tokenizer: they are estimated as the
//! number of characters divided by 4, rounded up. The input of a question
//! is its `system` parts and the values known before the run (the inputs
//! given, and values passed on by name to the flows it runs); values worked
//! out while running, like earlier answers, are not counted, and are named.
//!
//! Prices come from the provider (`prom-provider-<name> prices`,
//! spec/providers.md); the core has none.

use crate::ast::{Decl, FlowDecl, Stmt};
use crate::project::{Model, Project};
use crate::provider::{self, Providers};
use crate::runtime::{AskRequest, Runtime, StepKey};
use crate::value::{Schema, Value};
use serde_json::Value as Json;
use std::collections::{HashMap, HashSet, VecDeque};

/// Characters per token, the approximation used for every count.
pub const CHARS_PER_TOKEN: usize = 4;

/// What one `ask` would send, estimated.
pub struct AskEstimate {
    pub key: StepKey,
    pub model: Model,
    /// Tokens of the `system` parts and of the values known before the run.
    pub input_tokens: u64,
    /// Values the question is about that are only known while running.
    pub unknown: Vec<String>,
    /// Tokens of the smallest answer of the right shape.
    pub min_output_tokens: u64,
    /// Inside a `for each` or `repeat while`: asked once per round.
    pub in_loop: bool,
}

/// Tokens for `text`, estimated: characters ÷ 4, rounded up.
pub fn tokens(text: &str) -> u64 {
    text.chars().count().div_ceil(CHARS_PER_TOKEN) as u64
}

/// The asks reachable from `flow` (module `m`), given the inputs known
/// before the run. `skip` leaves out questions that will not reach the AI
/// (pretended in a test).
pub fn asks(
    p: &Project,
    calls: &HashMap<(usize, String), Vec<(usize, String)>>,
    m: usize,
    flow: &FlowDecl,
    inputs: &HashMap<String, Value>,
    skip: &dyn Fn(&StepKey) -> bool,
) -> Vec<AskEstimate> {
    let none = Providers::in_dirs(vec![]);
    let rt = Runtime::new(p, &none);
    let mut out = vec![];
    let mut seen = HashSet::new();
    let mut todo = VecDeque::from([(m, flow, inputs.clone())]);
    seen.insert((m, flow.name.name.clone()));
    while let Some((m, flow, known)) = todo.pop_front() {
        let mut found = vec![];
        collect(&flow.body, false, &mut found);
        for (ask, in_loop) in found {
            let key = StepKey {
                module: m,
                flow: flow.name.name.clone(),
                step: ask.name.name.clone(),
            };
            if skip(&key) {
                continue;
            }
            let model_name = ask.using.as_ref().map_or("default", |u| u.name.as_str());
            let Some(model) = p.config.models.get(model_name) else {
                continue;
            };
            let mut values = vec![];
            let mut unknown = vec![];
            match &ask.about {
                Some(list) => {
                    for e in list {
                        let path = e.as_path();
                        let name = path
                            .as_ref()
                            .and_then(|p| p.last().map(|s| s.to_string()))
                            .unwrap_or_else(|| "value".into());
                        match path.and_then(|p| lookup(&known, &p)) {
                            Some(v) => values.push((name, v)),
                            None => unknown.push(name),
                        }
                    }
                }
                None => {
                    for i in &flow.inputs {
                        match known.get(&i.name.name) {
                            Some(v) => values.push((i.name.name.clone(), v.clone())),
                            None => unknown.push(i.name.name.clone()),
                        }
                    }
                }
            }
            let documents = ask
                .with
                .iter()
                .filter_map(|d| rt.document(m, d).ok())
                .collect();
            let schema = rt.schema(m, &ask.answer);
            let req = AskRequest {
                key: &key,
                prompt: &ask.prompt,
                schema: &schema,
                documents,
                values,
                model,
                fallback: false,
                retries: Default::default(),
                from_cache: Default::default(),
            };
            let body = provider::request(&req);
            let system: String = body["system"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Json::as_str)
                .collect();
            let input = body["input"].as_str().unwrap_or_default();
            // The schema goes to the model too (as a tool or an output format).
            let input_tokens =
                tokens(&system) + tokens(input) + tokens(&body["schema"].to_string());
            out.push(AskEstimate {
                key,
                model: model.clone(),
                input_tokens,
                unknown,
                min_output_tokens: tokens(&format!("{{\"answer\":{}}}", smallest(&schema))),
                in_loop,
            });
        }
        // The flows it runs, with the inputs passed on by name.
        for (t, name) in calls
            .get(&(m, flow.name.name.clone()))
            .into_iter()
            .flatten()
        {
            if !seen.insert((*t, name.clone())) {
                continue;
            }
            let Some(callee) = p.modules[*t].ast.decls.iter().find_map(|d| match d {
                Decl::Flow(f) if f.name.name == *name => Some(f),
                _ => None,
            }) else {
                continue;
            };
            let passed = callee
                .inputs
                .iter()
                .filter_map(|i| {
                    known
                        .get(&i.name.name)
                        .map(|v| (i.name.name.clone(), v.clone()))
                })
                .collect();
            todo.push_back((*t, callee, passed));
        }
    }
    out
}

/// Every `ask` in `stmts`, with whether it is inside a loop.
fn collect<'a>(stmts: &'a [Stmt], in_loop: bool, out: &mut Vec<(&'a crate::ast::AskStmt, bool)>) {
    for s in stmts {
        match s {
            Stmt::Ask(a) => out.push((a, in_loop)),
            Stmt::If {
                then, otherwise, ..
            } => {
                collect(then, in_loop, out);
                if let Some(b) = otherwise {
                    collect(b, in_loop, out);
                }
            }
            Stmt::When(g) => {
                for arm in &g.arms {
                    collect(&arm.body, in_loop, out);
                }
                if let Some(b) = &g.otherwise {
                    collect(b, in_loop, out);
                }
            }
            Stmt::ForEach { body, .. }
            | Stmt::ForRange { body, .. }
            | Stmt::RepeatWhile { body, .. } => collect(body, true, out),
            Stmt::Together { branches, .. } => collect(branches, in_loop, out),
            _ => {}
        }
    }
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

/// The smallest JSON of the right shape, to estimate the least output.
fn smallest(s: &Schema) -> String {
    match s {
        Schema::Text => "\"\"".into(),
        Schema::Number | Schema::Integer => "0".into(),
        Schema::Bool => "true".into(),
        Schema::List(_) => "[]".into(),
        Schema::Table(_) | Schema::Any => "{}".into(),
        Schema::Choice { options, .. } => options
            .iter()
            .map(|(o, _)| format!("\"{o}\""))
            .min_by_key(String::len)
            .unwrap_or_default(),
        Schema::Record { fields, .. } => record(fields),
        Schema::Again { fields, .. } => fields.upgrade().map_or("{}".into(), |f| record(&f)),
        Schema::Variant { options, .. } => variant(options),
        Schema::AgainVariant { options, .. } => {
            options.upgrade().map_or("{}".into(), |o| variant(&o))
        }
    }
}

fn record(fields: &[crate::value::FieldSchema]) -> String {
    let parts: Vec<String> = fields
        .iter()
        .map(|f| {
            let v = if f.optional {
                "null".into()
            } else {
                // A record that holds itself is never required (E0258).
                smallest(&f.schema)
            };
            format!("\"{}\":{v}", f.name)
        })
        .collect();
    format!("{{{}}}", parts.join(","))
}

fn variant(options: &[crate::value::OptionSchema]) -> String {
    options
        .iter()
        .map(|o| {
            let mut r = record(&o.fields);
            r.insert_str(
                1,
                &format!(
                    "\"kind\":\"{}\"{}",
                    o.name,
                    if o.fields.is_empty() { "" } else { "," }
                ),
            );
            r
        })
        .min_by_key(String::len)
        .unwrap_or_else(|| "{}".into())
}

/// The price table of a provider (`prom-provider-<name> prices`).
pub struct Prices {
    /// The provider that gave the table.
    pub source: String,
    pub currency: String,
    /// Prices are for this many tokens.
    pub per: f64,
    /// The most output tokens the provider lets one answer have.
    pub max_output_tokens: Option<u64>,
    /// The date the prices were taken, as the provider gives it.
    pub as_of: Option<String>,
    /// Input and output price of each model.
    pub models: HashMap<String, (f64, f64)>,
}

impl Prices {
    /// Read a `prices` response (spec/providers.md). `None` when it is not
    /// one.
    pub fn from_json(source: &str, j: &Json) -> Option<Prices> {
        let models = j["models"]
            .as_object()?
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), (v["input"].as_f64()?, v["output"].as_f64()?))))
            .collect();
        Some(Prices {
            source: source.to_string(),
            currency: j["currency"].as_str().unwrap_or("USD").to_string(),
            per: j["per_tokens"]
                .as_f64()
                .filter(|n| *n > 0.0)
                .unwrap_or(1_000_000.0),
            max_output_tokens: j["max_output_tokens"].as_u64(),
            as_of: j["as_of"].as_str().map(String::from),
            models,
        })
    }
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

/// Totals per model, with the price table each provider gives (`None` when
/// it gives none). Providers are asked for prices, never for answers.
pub fn totals(asks: &[&AskEstimate], prices: &dyn Fn(&str) -> Option<Prices>) -> Vec<ModelTotal> {
    let mut out: Vec<ModelTotal> = vec![];
    let mut tables: HashMap<String, Option<Prices>> = HashMap::new();
    for a in asks {
        let i = match out
            .iter()
            .position(|t| t.model == a.model.model && t.provider == a.model.provider)
        {
            Some(i) => i,
            None => {
                out.push(ModelTotal {
                    model: a.model.model.clone(),
                    provider: a.model.provider.clone(),
                    asks: 0,
                    input_tokens: 0,
                    min_output_tokens: 0,
                    max_output_tokens: Some(0),
                    cost: None,
                    as_of: None,
                    priced_by: None,
                });
                out.len() - 1
            }
        };
        let t = &mut out[i];
        let table = tables
            .entry(a.model.provider.clone())
            .or_insert_with(|| prices(&a.model.provider));
        t.asks += 1;
        t.input_tokens += a.input_tokens;
        t.min_output_tokens += a.min_output_tokens;
        t.max_output_tokens = match (
            t.max_output_tokens,
            table.as_ref().and_then(|p| p.max_output_tokens),
        ) {
            (Some(sum), Some(max)) => Some(sum + max),
            _ => None,
        };
    }
    for t in &mut out {
        let Some(Some(table)) = tables.get(&t.provider) else {
            t.max_output_tokens = None;
            continue;
        };
        t.as_of = table.as_of.clone();
        t.priced_by = Some(table.source.clone());
        if let Some((pin, pout)) = table.models.get(&t.model) {
            let cost = |out_tokens: u64| {
                (t.input_tokens as f64 * pin + out_tokens as f64 * pout) / table.per
            };
            t.cost = Some((
                cost(t.min_output_tokens),
                t.max_output_tokens.map(cost),
                table.currency.clone(),
            ));
        }
    }
    out
}
