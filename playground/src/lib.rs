//! The prom playground: `prom check`, `prom test` and a run where the person
//! at the keyboard answers each question, all inside a browser tab.
//!
//! Nothing here calls an AI. Every function takes the name and text of one
//! `.prom` file, and the documents next to it (`prices.md`, ...) as a JSON
//! object of name to text, and returns JSON as text, so the page needs no
//! other glue than the one `wasm-bindgen` writes. Text meant for the output
//! panel carries terminal colors (ANSI escapes), exactly as `prom` prints
//! them; the page turns them into HTML.
//!
//! Programs are read, checked and colored by the front end written in prom
//! (`selfhost/`), as `prom` reads them, never by the Rust lexer, parser or
//! checker, which stop the module if they are reached (spec/typed.md §6.59).

use prom::diag::{Diagnostic, Severity};
use prom::output::{self, Printed};
use prom::project::Project;
use prom::runtime::{Ai, Answer, AskRequest, Engine, Halt, Runtime};
use prom::selfhost;
use prom::testing::{self, Outcome};
use prom::value::{Schema, Value};
use serde_json::{Value as Json, json};
use std::collections::{HashMap, VecDeque};
use std::fmt::Write;
use std::sync::Mutex;
use wasm_bindgen::prelude::*;

pub mod highlight;

/// The name used when the page gives none, or one that is not a module name.
pub const FILE: &str = "main.prom";

fn file_name(name: &str) -> &str {
    let ok = name.strip_suffix(".prom").is_some_and(|stem| {
        !stem.is_empty()
            && stem
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    });
    if ok { name } else { FILE }
}

/// Whether a document name is one the playground accepts: a plain file name
/// ending in `.md` or `.txt`, like the documents of a project folder.
fn doc_name(name: &str) -> bool {
    [".md", ".txt"].iter().any(|ext| {
        name.strip_suffix(ext).is_some_and(|stem| {
            !stem.is_empty()
                && stem
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
        })
    })
}

/// The documents the page sends: a JSON object of file name to text.
/// Anything else (no documents, bad JSON, a name that is not a document) is
/// left out.
pub fn documents(docs: Option<&str>) -> Vec<(String, String)> {
    let Some(Ok(Json::Object(map))) = docs.map(serde_json::from_str::<Json>) else {
        return vec![];
    };
    map.into_iter()
        .filter_map(|(name, text)| Some((name, text.as_str()?.to_string())))
        .filter(|(name, _)| doc_name(name))
        .collect()
}

static LAST_PANIC: Mutex<String> = Mutex::new(String::new());

// The page's clock and random numbers, for `time now`, `clock now` and
// `n random bytes` (spec/system.md §16.3).
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = Date, js_name = now)]
    fn date_now() -> f64;
    #[wasm_bindgen(js_namespace = performance, js_name = now)]
    fn performance_now() -> f64;
    #[wasm_bindgen(js_namespace = crypto, js_name = getRandomValues)]
    fn get_random_values(buf: &mut [u8]);
}

/// Remember the message of a crash so the page can show it, and give the
/// prom runtime the page's clock and random numbers.
#[wasm_bindgen(start)]
pub fn start() {
    std::panic::set_hook(Box::new(|info| {
        if let Ok(mut last) = LAST_PANIC.lock() {
            *last = info.to_string();
        }
    }));
    #[cfg(target_arch = "wasm32")]
    prom::runtime::system::in_browser(prom::runtime::system::Browser {
        now: date_now,
        clock: performance_now,
        // `getRandomValues` fills at most 65536 bytes at a time.
        random: |buf| {
            for chunk in buf.chunks_mut(65536) {
                get_random_values(chunk);
            }
        },
    });
}

/// The message of the last crash, if any.
#[wasm_bindgen]
pub fn last_panic() -> String {
    LAST_PANIC.lock().map(|s| s.clone()).unwrap_or_default()
}

/// Picks the engine that runs flows from now on (`run`, `test`): `vm` (the
/// typed virtual machine, spec/typed.md §6.6, the default, and the only
/// engine in WebAssembly; `native` runs on it too). Gives whether the name
/// is one of them (`tree`, `vm-dyn` and `native-dyn`, the engines removed
/// after prom 0.17, are not). A run request may also name its engine
/// (`"engine": "vm"`).
#[wasm_bindgen]
pub fn set_engine(name: &str) -> bool {
    match Engine::named(name) {
        Some(e) => {
            Engine::set_default(e);
            true
        }
        None => false,
    }
}

/// The version of prom inside the playground.
#[wasm_bindgen]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// The colored ranges of a file for the editor: `[class, start, end, ...]`
/// with offsets in UTF-16 code units. See [`highlight::Class`] for the
/// classes. Made by the real lexer, so prompt blocks, strings and comments
/// are exactly where `prom` reads them.
#[wasm_bindgen]
pub fn tokens(source: &str) -> Vec<u32> {
    highlight::utf16(source)
}

/// `prom check main.prom`: `{text, errors, warnings, diagnostics}`.
#[wasm_bindgen]
pub fn check(file: &str, source: &str, docs: Option<String>) -> String {
    check_json(file, source, &documents(docs.as_deref())).to_string()
}

/// `prom test main.prom --offline`: `{text, pass, fail, skip, tests}`.
#[wasm_bindgen]
pub fn test(file: &str, source: &str, docs: Option<String>) -> String {
    test_json(file, source, &documents(docs.as_deref())).to_string()
}

/// The flows of the file, their inputs and the tests for each, so the page
/// can build the form for a run.
#[wasm_bindgen]
pub fn flows(file: &str, source: &str, docs: Option<String>) -> String {
    flows_json(file, source, &documents(docs.as_deref())).to_string()
}

/// One step of a run. `request` is JSON:
///
/// ```json
/// {"flow": "reply", "inputs": {"message": "Hi"},
///  "pretend": {"kind": ["question"]}, "answers": ["Hello!"]}
/// ```
///
/// The run starts over each time, with the answers given so far in the
/// order the questions came. It returns `status: "question"` with the next
/// question when it needs one more answer, or the end of the run.
#[wasm_bindgen]
pub fn run(file: &str, source: &str, request: &str, docs: Option<String>) -> String {
    match serde_json::from_str::<Json>(request) {
        Ok(r) => run_json(file, source, &documents(docs.as_deref()), &r).to_string(),
        Err(e) => json!({"status": "error", "message": format!("bad request: {e}")}).to_string(),
    }
}

// ----- check -----

fn paint(code: &str, s: &str) -> String {
    format!("\x1b[{code}m{s}\x1b[0m")
}

/// A file and its documents, read and checked by the front end written in
/// prom (`selfhost/`, spec/typed.md §6.59), as `prom check` reads and
/// checks a project: never by the Rust lexer, parser or checker.
struct Loaded {
    project: Project,
    /// The document of `prom check --json` (spec/diagnostics.md).
    doc: Json,
    diags: Vec<Diagnostic>,
    /// Why the checker written in prom gave no document (never, but for a
    /// bug in it): an error of its own.
    failed: Option<String>,
}

/// Documents given to a function: `(file name, text)`.
pub type Docs = [(String, String)];

fn load(file: &str, source: &str, docs: &Docs) -> Loaded {
    let mut files = vec![(file_name(file), source)];
    files.extend(docs.iter().map(|(n, t)| (n.as_str(), t.as_str())));
    let (project, doc) = selfhost::load_memory(&files);
    let (doc, failed) = match doc {
        Ok(doc) => (doc, None),
        Err(e) => (Json::Null, Some(e)),
    };
    let mut diags = selfhost::diagnostics(&project, &doc);
    diags.sort_by_key(|d| (d.span.file, d.span.start));
    diags.dedup_by(|a, b| a.code == b.code && a.span == b.span && a.message == b.message);
    Loaded {
        project,
        doc,
        diags,
        failed,
    }
}

impl Loaded {
    fn errors(&self) -> usize {
        self.diags
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
            + usize::from(self.failed.is_some())
    }

    /// The flows of module `rel` in the document, as `prom check` lists
    /// them.
    fn flows(&self, rel: &str) -> &[Json] {
        self.doc["modules"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|m| m["name"] == rel)
            .and_then(|m| m["flows"].as_array())
            .map_or(&[], Vec::as_slice)
    }

    /// What `prom check` prints of the file (`selfhost/output.prom`), in
    /// colors: its problems, then the summary of the file, as `prom check
    /// main.prom` shows it from the file's folder. When the checker failed,
    /// that first, counted as an error.
    fn printed(&self) -> Printed {
        // The file's folder shown as `.`, and its modules, each with its
        // flows as the check lists them (none when it failed).
        let mut report = match &self.failed {
            None => self.doc.clone(),
            Some(_) => json!({
                "has_config": false, "errors": 0, "warnings": 0,
                "diagnostics": [], "errors_elsewhere": 0,
            }),
        };
        report["root"] = json!(".");
        report["has_config"] = json!(false);
        report["modules"] = Json::Array(
            self.project
                .modules
                .iter()
                .map(|m| json!({"name": m.rel, "file": "", "flows": self.flows(&m.rel)}))
                .collect(),
        );
        let failed = self.failed.as_deref().unwrap_or_default();
        let report = prom::value::Value::from_json(&report);
        output::check_text(&self.project, report, &self.project.root, true, failed).unwrap_or_else(
            |e| Printed {
                problems: format!("{} {e}\n", paint("1;31", "error:")),
                errors: 1,
                ..Printed::default()
            },
        )
    }

    fn diagnostics(&self) -> Vec<Json> {
        self.diags
            .iter()
            .filter(|d| d.span.file.0 != u32::MAX)
            .map(|d| {
                let file = self.project.sources.get(d.span.file);
                let (line, col) = file.line_col(d.span.start as usize);
                let (end_line, end_col) = file.line_col(d.span.end as usize);
                json!({
                    "severity": match d.severity {
                        Severity::Error => "error",
                        Severity::Warning => "warning",
                    },
                    "code": d.code,
                    "message": d.message,
                    "line": line, "col": col, "end_line": end_line, "end_col": end_col,
                })
            })
            .collect()
    }
}

pub fn check_json(file: &str, source: &str, docs: &Docs) -> Json {
    let l = load(file, source, docs);
    let printed = l.printed();
    json!({
        "text": printed.problems + &printed.summary,
        "errors": printed.errors,
        "warnings": printed.warnings,
        "diagnostics": l.diagnostics(),
    })
}

/// The text shown when a file with errors is tested or run.
fn cannot_run(l: &Loaded) -> String {
    let printed = l.printed();
    format!(
        "{}{} {} error(s); fix them first (Check shows the same list)\n",
        printed.problems,
        paint("1;31", "cannot run:"),
        printed.errors
    )
}

// ----- test -----

pub fn test_json(file: &str, source: &str, docs: &Docs) -> Json {
    let l = load(file, source, docs);
    if l.errors() > 0 {
        return json!({
            "text": cannot_run(&l), "pass": 0, "fail": 0, "skip": 0,
            "tests": [], "diagnostics": l.diagnostics(),
        });
    }
    let mut text = paint(
        "2",
        "prom test (offline: questions without `pretend` are skipped)",
    );
    text.push('\n');
    let (mut pass, mut fail, mut skip) = (0, 0, 0);
    let mut tests = vec![];
    for r in testing::run_tests(&l.project, None) {
        let (outcome, why) = match &r.outcome {
            Outcome::Pass => {
                pass += 1;
                let _ = writeln!(
                    text,
                    "{} {}  {}",
                    paint("32", "pass"),
                    r.name,
                    paint("2", &r.module)
                );
                ("pass", String::new())
            }
            Outcome::Fail(why) => {
                fail += 1;
                let _ = writeln!(
                    text,
                    "{} {}  {}\n     {why}",
                    paint("1;31", "FAIL"),
                    r.name,
                    paint("2", &r.module)
                );
                ("fail", why.clone())
            }
            Outcome::Skipped(why) => {
                skip += 1;
                let _ = writeln!(
                    text,
                    "{} {}  {}\n     {}",
                    paint("33", "skip"),
                    r.name,
                    paint("2", &r.module),
                    paint("2", &format!("needs AI: {why}"))
                );
                ("skip", why.clone())
            }
        };
        tests.push(json!({"name": r.name, "outcome": outcome, "why": why}));
    }
    let _ = writeln!(text, "{pass} passed, {fail} failed, {skip} skipped");
    json!({
        "text": text, "pass": pass, "fail": fail, "skip": skip,
        "tests": tests, "diagnostics": [],
    })
}

// ----- flows -----

/// What the page needs to ask for an answer or an input of this shape.
fn shape(schema: &Schema) -> Json {
    match schema {
        Schema::Text | Schema::Any => json!({"kind": "text"}),
        Schema::Number => json!({"kind": "number"}),
        Schema::Integer => json!({"kind": "integer"}),
        Schema::Bool => json!({"kind": "bool"}),
        Schema::Choice { options, .. } => json!({
            "kind": "choice",
            "options": options
                .iter()
                .map(|(n, d)| json!({"name": n, "description": d}))
                .collect::<Vec<_>>(),
        }),
        Schema::List(_)
        | Schema::Bytes
        | Schema::Table(..)
        | Schema::Record { .. }
        | Schema::Again { .. }
        | Schema::Variant { .. }
        | Schema::AgainVariant { .. } => {
            json!({
                "kind": "json",
                "example": example(schema),
            })
        }
    }
}

/// A value of this shape to start from when typing JSON by hand. A record
/// met again inside itself stops there: an empty list or table, or `null`.
fn example(schema: &Schema) -> Json {
    match schema {
        Schema::List(inner) if matches!(**inner, Schema::Again { .. }) => json!([]),
        Schema::Table(inner, _) if matches!(**inner, Schema::Again { .. }) => json!({}),
        Schema::Again { .. } | Schema::AgainVariant { .. } => Json::Null,
        Schema::Text | Schema::Any => json!(""),
        Schema::Number | Schema::Integer => json!(0),
        Schema::Bool => json!(false),
        // Bytes are typed as the list of their numbers.
        Schema::Bytes => json!([]),
        Schema::Choice { options, .. } => {
            options.first().map(|(n, _)| json!(n)).unwrap_or(json!(""))
        }
        Schema::List(inner) => json!([example(inner)]),
        Schema::Table(inner, prom::types::Keys::Text) => json!({"key": example(inner)}),
        Schema::Table(inner, prom::types::Keys::Integer) => json!({"1": example(inner)}),
        Schema::Record { fields, .. } => Json::Object(
            fields
                .iter()
                .map(|f| (f.name.clone(), example(&f.schema)))
                .collect(),
        ),
        // The first option, with its `kind`.
        Schema::Variant { options, .. } => {
            let Some(o) = options.first() else {
                return Json::Null;
            };
            let mut out = serde_json::Map::new();
            out.insert("kind".into(), json!(o.name));
            for f in &o.fields {
                out.insert(f.name.clone(), example(&f.schema));
            }
            Json::Object(out)
        }
    }
}

fn literal_json(e: &prom::decls::Lit) -> Json {
    testing::literal(e)
        .map(|v| v.to_json())
        .unwrap_or(Json::Null)
}

pub fn flows_json(file: &str, source: &str, docs: &Docs) -> Json {
    let l = load(file, source, docs);
    let ok = l.errors() == 0;
    let Some(m) = l.project.entry else {
        return json!({"ok": ok, "flows": []});
    };
    let none = Answers::default();
    let rt = Runtime::new(&l.project, &none);
    let all = rt.flows(m);
    let decls = &l.project.modules[m].decls().decls;
    let flows: Vec<Json> = all
        .iter()
        .map(|f| {
            let inputs: Vec<Json> = f
                .inputs
                .iter()
                .map(|i| {
                    let s = rt.input_schema(m, i);
                    json!({"name": i.name, "type": s.describe(), "shape": shape(&s)})
                })
                .collect();
            let tests: Vec<Json> = decls
                .iter()
                .filter_map(|d| match d {
                    prom::decls::Decl::Test(t) => Some(t),
                    _ => None,
                })
                .filter(|t| match &t.flow {
                    Some(n) => *n == f.name,
                    None => all.len() == 1,
                })
                .map(|t| {
                    let inputs: serde_json::Map<String, Json> = t
                        .inputs
                        .iter()
                        .map(|(n, e)| (n.clone(), literal_json(e)))
                        .collect();
                    let mut pretend = serde_json::Map::new();
                    for p in &t.pretends {
                        let step = p.target.last().cloned().unwrap_or_default();
                        let list = pretend.entry(step).or_insert_with(|| json!([]));
                        if let Json::Array(a) = list {
                            a.extend(p.values.iter().map(literal_json));
                        }
                    }
                    json!({"name": t.name, "inputs": inputs, "pretend": pretend})
                })
                .collect();
            json!({"name": f.name, "inputs": inputs, "tests": tests})
        })
        .collect();
    json!({"ok": ok, "flows": flows})
}

// ----- run -----

/// Answers questions from `pretend` lines first, then from what the person
/// typed, in order. When there is none left, it notes the question and
/// stops the run so the page can ask it.
#[derive(Default)]
struct Answers {
    pretend: Mutex<HashMap<String, VecDeque<Json>>>,
    typed: Mutex<VecDeque<Json>>,
    /// For each question answered: where the answer came from.
    sources: Mutex<Vec<&'static str>>,
    waiting: Mutex<Option<Json>>,
}

impl Ai for Answers {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        let step = &req.key.step;
        let pretended = self
            .pretend
            .lock()
            .unwrap()
            .get_mut(step)
            .and_then(VecDeque::pop_front);
        let (given, from) = match pretended {
            Some(j) => (j, "pretend"),
            None => match self.typed.lock().unwrap().pop_front() {
                Some(j) => (j, "you"),
                None => {
                    let values: Vec<Json> = req
                        .values
                        .iter()
                        .map(|(n, v)| json!({"name": n, "value": v.to_json()}))
                        .collect();
                    let documents: Vec<&str> =
                        req.documents.iter().map(|(n, _)| n.as_str()).collect();
                    *self.waiting.lock().unwrap() = Some(json!({
                        "step": step,
                        "flow": req.key.flow,
                        "prompt": req.prompt,
                        "type": req.schema.describe(),
                        "shape": shape(req.schema),
                        "otherwise": req.fallback,
                        "values": values,
                        "documents": documents,
                    }));
                    return Err(Halt::NeedsAi(step.clone()));
                }
            },
        };
        let value = match req.schema.read(&given) {
            Ok(v) => v,
            // An answer outside the list goes to `otherwise` when there is one.
            Err(_) if req.fallback && req.schema.outside(&given).is_some() => {
                req.schema.outside(&given).unwrap()
            }
            // A pretended value keeps its own shape, as in `prom test`.
            Err(_) if from == "pretend" => Value::from_json(&given),
            Err(e) => {
                return Err(Halt::Error(format!("the answer for `{step}`: {e}")));
            }
        };
        self.sources.lock().unwrap().push(from);
        Ok(Answer {
            value,
            usage: None,
            attempts: 0,
        })
    }
}

fn queue(j: &Json) -> VecDeque<Json> {
    match j {
        Json::Array(a) => a.iter().cloned().collect(),
        Json::Null => VecDeque::new(),
        other => VecDeque::from([other.clone()]),
    }
}

pub fn run_json(file: &str, source: &str, docs: &Docs, request: &Json) -> Json {
    let l = load(file, source, docs);
    if l.errors() > 0 {
        return json!({"status": "error", "text": cannot_run(&l), "steps": []});
    }
    let Some(m) = l.project.entry else {
        return json!({"status": "error", "message": "there is no flow to run", "steps": []});
    };
    let answers = Answers::default();
    if let Some(Json::Object(p)) = request.get("pretend") {
        let mut map = answers.pretend.lock().unwrap();
        for (k, v) in p {
            map.insert(k.clone(), queue(v));
        }
    }
    *answers.typed.lock().unwrap() = queue(&request["answers"]);

    let mut rt = Runtime::new(&l.project, &answers);
    // Answers typed by the user are handed out in asking order, so `together`
    // branches must ask in written order here too.
    rt.in_order = true;
    if let Some(e) = request["engine"].as_str().and_then(Engine::named) {
        rt.engine = e;
    }
    let flows = rt.flows(m);
    let flow = match (request["flow"].as_str(), flows.as_slice()) {
        (Some(n), _) => rt.flow(m, n),
        (None, [one]) => Some(*one),
        _ => None,
    };
    let Some(flow) = flow else {
        return json!({"status": "error", "message": "pick the flow to run", "steps": []});
    };
    let mut inputs = HashMap::new();
    if let Some(Json::Object(o)) = request.get("inputs") {
        for (k, v) in o {
            inputs.insert(k.clone(), Value::from_json(v));
        }
    }

    // What the program writes to standard output and error is shown in
    // the output panel, before its result (spec/system.md §16.3).
    let _ = prom::runtime::system::browser_output();
    let result = rt.run(m, flow, inputs);
    let output = prom::runtime::system::browser_output();
    let sources = answers.sources.lock().unwrap().clone();
    let steps: Vec<Json> = rt
        .trace
        .iter()
        .zip(sources.iter().chain(std::iter::repeat(&"you")))
        .map(|(t, from)| {
            json!({
                "step": t.key.step,
                "flow": t.key.flow,
                "answer": t.answer.to_json(),
                "from": from,
            })
        })
        .collect();
    let mut out = match result {
        Ok(v) => json!({
            "status": "finished",
            "steps": steps,
            "result": v.to_json(),
            "text": output.clone() + &match &v {
                Value::Missing => String::new(),
                Value::Text(s) => s.to_string(),
                v => serde_json::to_string_pretty(&v.to_json()).unwrap_or_default(),
            },
        }),
        Err(Halt::Stop(msg)) => json!({"status": "stopped", "steps": steps, "message": msg}),
        Err(Halt::NeedsAi(step)) => match answers.waiting.lock().unwrap().take() {
            Some(q) => json!({"status": "question", "steps": steps, "question": q}),
            None => {
                json!({"status": "error", "steps": steps, "message": format!("`{step}` needs the AI")})
            }
        },
        Err(Halt::Error(e)) => json!({"status": "error", "steps": steps, "message": e}),
    };
    if !output.is_empty() {
        out["output"] = Json::String(output);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPLY: &str = include_str!("../../examples/reply/reply.prom");
    const REVIEW: &str = include_str!("../../examples/review/review.prom");
    const SHOP: &str = include_str!("../../examples/shop/shop.prom");
    const PRICES: &str = include_str!("../../examples/shop/prices.md");

    fn shop_docs() -> Vec<(String, String)> {
        documents(Some(&json!({"prices.md": PRICES}).to_string()))
    }

    /// An example in the playground's picker: file, source, documents, and
    /// how many tests it has.
    type Example = (&'static str, &'static str, Vec<(String, String)>, u64);

    /// Every example in the playground's picker (promlang.dev/play and the
    /// gallery at promlang.dev/examples).
    fn picker() -> Vec<Example> {
        let faq = include_str!("../../examples/faq-bot/faq.md");
        vec![
            ("reply.prom", REPLY, vec![], 4),
            ("review.prom", REVIEW, vec![], 1),
            ("shop.prom", SHOP, shop_docs(), 3),
            (
                "email-triage.prom",
                include_str!("../../examples/email-triage/email-triage.prom"),
                vec![],
                5,
            ),
            (
                "invoice-check.prom",
                include_str!("../../examples/invoice-check/invoice-check.prom"),
                vec![],
                3,
            ),
            (
                "moderation.prom",
                include_str!("../../examples/moderation/moderation.prom"),
                vec![],
                4,
            ),
            (
                "moderation-vi.prom",
                include_str!("../../examples/moderation/moderation-vi.prom"),
                vec![],
                4,
            ),
            (
                "faq-bot.prom",
                include_str!("../../examples/faq-bot/faq-bot.prom"),
                documents(Some(&json!({ "faq.md": faq }).to_string())),
                3,
            ),
            (
                "invoice.prom",
                include_str!("../../examples/invoice/invoice.prom"),
                vec![],
                2,
            ),
        ]
    }

    #[test]
    fn every_picker_example_checks_and_passes_its_tests() {
        for (file, source, docs, tests) in picker() {
            let c = check_json(file, source, &docs);
            assert_eq!(c["errors"], 0, "{file}: {}", c["text"]);
            assert_eq!(c["warnings"], 0, "{file}: {}", c["text"]);
            let t = test_json(file, source, &docs);
            assert_eq!(t["pass"], tests, "{file}: {}", t["text"]);
            assert_eq!(t["fail"], 0, "{file}: {}", t["text"]);
        }
    }

    #[test]
    fn the_shop_example_uses_its_document() {
        let docs = shop_docs();
        assert_eq!(docs.len(), 1);
        let c = check_json("shop.prom", SHOP, &docs);
        assert_eq!(c["errors"], 0, "{}", c["text"]);
        // Without the document, `with prices` points at nothing.
        let c = check_json("shop.prom", SHOP, &[]);
        assert!(c["errors"].as_u64().unwrap() > 0, "{}", c["text"]);

        let t = test_json("shop.prom", SHOP, &docs);
        assert_eq!(t["pass"], 3, "{}", t["text"]);

        let req = json!({"inputs": {"message": "A large latte?"}, "answers": ["price"]});
        let r = run_json("shop.prom", SHOP, &docs, &req);
        assert_eq!(r["status"], "question", "{r}");
        assert_eq!(r["question"]["step"], "quote");
        assert_eq!(r["question"]["documents"], json!(["prices"]));
    }

    #[test]
    fn only_document_names_are_kept() {
        let docs = documents(Some(
            &json!({"a.md": "x", "b.txt": "y", "c.prom": "z", "../d.md": "w", "e.md": 1})
                .to_string(),
        ));
        let names: Vec<&str> = docs.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["a.md", "b.txt"]);
        assert!(documents(Some("not json")).is_empty());
        assert!(documents(None).is_empty());
    }

    #[test]
    fn tokens_are_utf16_ranges() {
        let t = tokens("flow f:\n    ask a:\n        Say hi.\n");
        assert_eq!(&t[..3], &[1, 0, 4]);
        assert!(t.chunks(3).any(|c| c[0] == highlight::Class::Prompt as u32));
    }

    #[test]
    fn examples_check_clean() {
        for src in [REPLY, REVIEW] {
            let c = check_json("x.prom", src, &[]);
            assert_eq!(c["errors"], 0, "{}", c["text"]);
        }
    }

    #[test]
    fn diagnostics_have_positions() {
        let c = check_json("x.prom", "flow f, gives text:\n    finish with nope\n", &[]);
        assert!(c["errors"].as_u64().unwrap() > 0);
        assert_eq!(c["diagnostics"][0]["line"], 2);
        assert!(c["text"].as_str().unwrap().contains("x.prom:2"));
    }

    #[test]
    fn example_tests_pass_offline() {
        let t = test_json("x.prom", REPLY, &[]);
        assert_eq!((t["pass"].clone(), t["fail"].clone()), (json!(4), json!(0)));
        let t = test_json("x.prom", REVIEW, &[]);
        assert_eq!(t["pass"], 1, "{}", t["text"]);
    }

    #[test]
    fn a_question_without_pretend_is_skipped() {
        let src = REPLY.replace("    pretend apology is \"Shop xin lỗi bạn...\"\n", "");
        let t = test_json("x.prom", &src, &[]);
        assert_eq!(t["skip"], 1, "{}", t["text"]);
        assert!(t["text"].as_str().unwrap().contains("needs AI"));
    }

    #[test]
    fn flows_lists_inputs_and_tests() {
        let f = flows_json("x.prom", REPLY, &[]);
        assert_eq!(f["flows"][0]["name"], "reply");
        assert_eq!(f["flows"][0]["inputs"][0]["shape"]["kind"], "text");
        assert_eq!(f["flows"][0]["tests"].as_array().unwrap().len(), 4);
        assert_eq!(f["flows"][0]["tests"][0]["pretend"]["kind"][0], "spam");
    }

    #[test]
    fn a_run_asks_then_finishes() {
        let mut req = json!({"inputs": {"message": "Hi"}, "answers": []});
        let r = run_json("x.prom", REPLY, &[], &req);
        assert_eq!(r["status"], "question");
        assert_eq!(r["question"]["step"], "kind");
        assert_eq!(r["question"]["shape"]["kind"], "choice");
        assert_eq!(r["question"]["otherwise"], true);

        req["answers"] = json!(["complaint"]);
        let r = run_json("x.prom", REPLY, &[], &req);
        assert_eq!(r["question"]["step"], "apology");

        req["answers"] = json!(["complaint", "Sorry!"]);
        let r = run_json("x.prom", REPLY, &[], &req);
        assert_eq!(r["status"], "finished");
        assert_eq!(r["text"], "Sorry!");
        assert_eq!(r["steps"][1]["from"], "you");

        // Spam gets no reply: the flow finishes without a result.
        req["answers"] = json!(["spam"]);
        let r = run_json("x.prom", REPLY, &[], &req);
        assert_eq!(r["status"], "finished");
        assert!(r["result"].is_null(), "{r}");
        assert_eq!(r["text"], "");
    }

    /// A run may name its engine: the typed virtual machine, named, gives
    /// what a run that names none gives, question by question, `together`
    /// included; the engines removed after prom 0.17 are not taken.
    #[test]
    fn a_run_may_name_its_engine() {
        let runs = [
            (
                "reply.prom",
                REPLY,
                json!({"message": "Hi"}),
                json!(["complaint", "Sorry!"]),
            ),
            (
                "reply.prom",
                REPLY,
                json!({"message": "Hi"}),
                json!(["spam"]),
            ),
            (
                "review.prom",
                REVIEW,
                json!({"message": "Late again."}),
                json!(["Late.", "upset", "delivery"]),
            ),
            (
                "review.prom",
                REVIEW,
                json!({"message": "Late again."}),
                json!(["Late.", "fine"]),
            ),
        ];
        for (file, src, inputs, answers) in runs {
            let n = answers.as_array().unwrap().len();
            for k in 0..=n {
                let given: Vec<Json> = answers.as_array().unwrap()[..k].to_vec();
                let mut req = json!({"inputs": inputs, "answers": given});
                let default = run_json(file, src, &[], &req);
                req["engine"] = json!("vm");
                let typed = run_json(file, src, &[], &req);
                assert_eq!(typed, default, "{file} with {k} answer(s)");
            }
        }
        assert!(set_engine("vm"));
        for gone in ["fast", "tree", "vm-dyn", "native-dyn"] {
            assert!(!set_engine(gone), "{gone}");
        }
    }

    /// A record type that holds itself shows, and runs, without going round
    /// forever.
    #[test]
    fn a_recursive_input_shows_and_runs() {
        let src = "stmt has:\n    name: text\n    body: list of stmt\n    parent: stmt, optional\n\n\
                   flow size s as stmt, gives integer:\n    set n to 1\n    for each c in s.body:\n        \
                   set size to run size with s: c\n        set n to n + size\n    finish with n\n";
        let f = flows_json("x.prom", src, &[]);
        assert_eq!(f["ok"], true, "{f}");
        let input = &f["flows"][0]["inputs"][0];
        assert_eq!(input["type"], "stmt");
        assert_eq!(
            input["shape"]["example"],
            json!({"name": "", "body": [], "parent": null})
        );
        let tree = json!({"name": "a", "body": [
            {"name": "b", "body": [{"name": "c", "body": []}]},
            {"name": "d", "body": []},
        ]});
        let req = json!({"inputs": {"s": tree}, "answers": []});
        let r = run_json("x.prom", src, &[], &req);
        assert_eq!(r["status"], "finished", "{r}");
        assert_eq!(r["result"], 4, "{r}");
    }

    #[test]
    fn a_run_uses_pretended_answers_first() {
        let req = json!({
            "inputs": {"message": "Hi"},
            "pretend": {"summary": ["s"], "mood": ["upset"]},
            "answers": ["delivery"],
        });
        let r = run_json("x.prom", REVIEW, &[], &req);
        assert_eq!(r["status"], "finished", "{r}");
        assert_eq!(r["result"]["topic"], "delivery");
        let from: Vec<&str> = r["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["from"].as_str().unwrap())
            .collect();
        assert_eq!(from, ["pretend", "pretend", "you"]);
    }

    #[test]
    fn documents_come_from_memory() {
        let (p, doc) = selfhost::load_memory(&[
            (
                "main.prom",
                "knowledge policy from \"policy.md\"\n\nflow f, gives text:\n    set t to read file \"policy.md\"\n    finish with t\n",
            ),
            ("policy.md", "Refunds within 30 days."),
        ]);
        let doc = doc.expect("a document");
        let all = selfhost::diagnostics(&p, &doc);
        assert!(all.is_empty(), "{all:?}");
        let none = Answers::default();
        let mut rt = Runtime::new(&p, &none);
        let f = rt.flow(0, "f").unwrap();
        let v = rt.run(0, f, HashMap::new()).unwrap();
        assert_eq!(v.to_string(), "Refunds within 30 days.");
    }

    /// The playground has the project's own files only (spec/system.md
    /// §16.3): it reads them, from `/`, and refuses before running what it
    /// cannot do, writing, locks and open files (E0421).
    #[test]
    fn files_in_the_playground() {
        let docs = documents(Some(&json!({"notes.txt": "hello"}).to_string()));
        let reads = "flow f, gives list of text:\n    set t to read text of file \"notes.txt\"\n    set e to file \"none.txt\" exists\n    set d to folder \".\" exists\n    finish with t, project folder, current folder, e as text and d as text\n";
        let checked = check_json("main.prom", reads, &docs);
        assert_eq!(checked["errors"], 0, "{checked}");
        let ran = run_json("main.prom", reads, &docs, &json!({"flow": "f"}));
        assert_eq!(
            ran["result"],
            json!(["hello", "/", "/", "no", "yes"]),
            "{ran}"
        );
        for line in [
            "write \"x\" to file \"notes.txt\"",
            "make folder \"out\"",
            "set s to open file \"notes.txt\" for reading",
            "hold lock on file \"notes.txt\":\n        set y to 1",
            "set t to temporary folder",
        ] {
            let source = format!("flow f:\n    {line}\n");
            let checked = check_json("main.prom", &source, &docs);
            let codes: Vec<&str> = checked["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|d| d["code"].as_str())
                .collect();
            assert!(codes.contains(&"E0421"), "{line}: {checked}");
        }
    }

    /// A program in the playground (spec/system.md §16.3): it has no
    /// arguments, writes standard output and error written out as such,
    /// and refuses before running what the browser cannot give or do:
    /// environment variables, standard input, the program's file, a stream
    /// held in a name, and ending early (E0421).
    #[test]
    fn programs_in_the_playground() {
        let docs = documents(None);
        let fine = "flow f, gives integer:\n    write \"a\" to standard output\n    write \"b\" to standard error\n    flush standard output\n    set t to standard error is a terminal\n    finish with count of program arguments\n";
        let checked = check_json("main.prom", fine, &docs);
        assert_eq!(checked["errors"], 0, "{checked}");
        let ran = run_json("main.prom", fine, &docs, &json!({"flow": "f"}));
        assert_eq!(ran["result"], json!(0), "{ran}");
        for line in [
            "set v to environment variable \"HOME\"",
            "set v to environment variables",
            "set v to read line from standard input",
            "set v to program path",
            "exit with code 1",
            "set s to standard output\n    write \"x\" to s",
        ] {
            let source = format!("flow f:\n    {line}\n");
            let checked = check_json("main.prom", &source, &docs);
            let codes: Vec<&str> = checked["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|d| d["code"].as_str())
                .collect();
            assert!(codes.contains(&"E0421"), "{line}: {checked}");
        }
    }

    /// Child processes in the playground (spec/system.md §10, §16.3): the
    /// browser runs no other program, so each of them is refused before
    /// running (E0421).
    #[test]
    fn processes_in_the_playground() {
        let docs = documents(None);
        for line in [
            "set r to run command { program: \"ls\" }",
            "set r to try run command { program: \"ls\" }, waiting at most 100",
            "set p to start command { program: \"ls\" }\n    set r to wait for p",
            "set p to start command { program: \"ls\" }\n    end process p",
        ] {
            let source = format!("flow f:\n    {line}\n");
            let checked = check_json("main.prom", &source, &docs);
            let codes: Vec<&str> = checked["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|d| d["code"].as_str())
                .collect();
            assert!(codes.contains(&"E0421"), "{line}: {checked}");
            assert!(
                checked.to_string().contains("cannot run other programs"),
                "{line}: {checked}"
            );
        }
    }

    /// Tasks, channels and shared cells in the playground (spec/system.md
    /// §12, §16.3): the page runs one thing at a time, so each of them is
    /// refused before running (E0421).
    #[test]
    fn tasks_in_the_playground() {
        let docs = documents(None);
        for line in [
            "set c to channel of text",
            "set c to channel of text, holding 2\n    send \"a\" to c",
            "set c to channel of text\n    set r to receive from c",
            "set c to channel of text\n    close c",
            "set t to start run g\n    set r to wait for t",
            "start run g",
            "set s to shared 0\n    set n to snapshot of s",
        ] {
            let source =
                format!("flow f:\n    {line}\n\nflow g, gives integer:\n    finish with 1\n");
            let checked = check_json("main.prom", &source, &docs);
            let codes: Vec<&str> = checked["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|d| d["code"].as_str())
                .collect();
            assert!(codes.contains(&"E0421"), "{line}: {checked}");
            assert!(
                checked.to_string().contains("runs one thing at a time"),
                "{line}: {checked}"
            );
        }
    }

    /// Sockets in the playground (spec/system.md §13, §16.3): the page has
    /// no network, so listening and connecting are refused before running
    /// (E0421), as are the reads and writes with a time limit only a
    /// connection takes.
    #[test]
    fn sockets_in_the_playground() {
        let docs = documents(None);
        for line in [
            "set l to listen on \"127.0.0.1:0\"",
            "set c to connect to \"127.0.0.1:80\", waiting at most 100",
            "set l to listen on \"127.0.0.1:0\"\n    set c to try accept from l",
            "set c to connect to \"127.0.0.1:80\"\n    close writing of c",
            "set c to connect to \"127.0.0.1:80\"\n    set r to read line from c, waiting at most 10",
        ] {
            let source = format!("flow f:\n    {line}\n");
            let checked = check_json("main.prom", &source, &docs);
            let codes: Vec<&str> = checked["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|d| d["code"].as_str())
                .collect();
            assert!(codes.contains(&"E0421"), "{line}: {checked}");
            assert!(
                checked.to_string().contains("has no network"),
                "{line}: {checked}"
            );
        }
    }

    /// Raw memory and calls to C in the playground (spec/system.md §14,
    /// §16.3): every form is refused before running (E0421), whatever
    /// `[permissions] unsafe` would say.
    #[test]
    fn unsafe_in_the_playground() {
        let docs = documents(None);
        for source in [
            "flow f:\n    unsafe:\n        fence\n",
            "foreign flow c_abs n as signed 32 bit, gives signed 32 bit, named \"abs\"\n",
            "flow k a as address, gives signed 64 bit, exported as \"k\":\n    finish with a\n",
            "head has, in memory:\n    count: signed 64 bit\n",
        ] {
            let checked = check_json("main.prom", source, &docs);
            let codes: Vec<&str> = checked["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|d| d["code"].as_str())
                .collect();
            assert!(codes.contains(&"E0421"), "{source}: {checked}");
            assert!(
                !codes.contains(&"E0430") && !codes.contains(&"E0432"),
                "{source}: {checked}"
            );
        }
    }
}
