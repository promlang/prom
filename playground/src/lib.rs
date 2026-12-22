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

use prom::diag::{self, Diagnostic, Severity, Style};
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

/// Remember the message of a crash so the page can show it.
#[wasm_bindgen(start)]
pub fn start() {
    std::panic::set_hook(Box::new(|info| {
        if let Ok(mut last) = LAST_PANIC.lock() {
            *last = info.to_string();
        }
    }));
}

/// The message of the last crash, if any.
#[wasm_bindgen]
pub fn last_panic() -> String {
    LAST_PANIC.lock().map(|s| s.clone()).unwrap_or_default()
}

/// Picks the engine that runs flows from now on (`run`, `test`): `vm` (the
/// typed virtual machine, spec/typed.md §6.6, the default), `vm-dyn` (the
/// dynamic one, kept for one release) or `tree`. Gives whether the name is
/// one of them. A run request may also name its engine (`"engine": "vm-dyn"`).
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

fn plural(n: usize, w: &str) -> String {
    format!("{n} {w}{}", if n == 1 { "" } else { "s" })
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

    fn render(&self, d: &Diagnostic) -> String {
        if d.span.file.0 == u32::MAX {
            return format!("error[{}]: {}\n", d.code, d.message);
        }
        let style = Style {
            color: true,
            root: self.project.root.clone(),
        };
        diag::render(d, &self.project.sources, &style)
    }

    fn rendered(&self) -> String {
        let mut out = String::new();
        if let Some(e) = &self.failed {
            let _ = writeln!(
                out,
                "{} the checker written in prom failed: {e}\n",
                paint("1;31", "error:")
            );
        }
        for d in &self.diags {
            let _ = writeln!(out, "{}", self.render(d));
        }
        out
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
    let errors = l.errors();
    let warnings = l.diags.len() + usize::from(l.failed.is_some()) - errors;
    let mut text = l.rendered();
    let _ = writeln!(
        text,
        "{}",
        paint("2", "project . (no prom.toml, built-in models)")
    );
    for m in &l.project.modules {
        let _ = writeln!(text, "{}", m.rel);
        for f in l.flows(&m.rel) {
            let kind = if f["uses_ai"] == true { "ai" } else { "fixed" };
            let name = f["name"].as_str().unwrap_or_default();
            let mut line = format!("  flow {name:<12} {kind:<6}");
            let steps: Vec<&str> = f["steps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Json::as_str)
                .collect();
            if !steps.is_empty() {
                let _ = write!(line, " asks: {}", steps.join(", "));
            }
            let tests = f["tests"].as_u64().unwrap_or(0);
            if tests > 0 {
                let offline = f["offline_tests"].as_u64().unwrap_or(0);
                let _ = write!(line, "  tests: {tests} ({offline} offline)");
            }
            let _ = writeln!(text, "{line}");
        }
    }
    let label = if errors == 0 {
        paint("1;32", "ok:")
    } else {
        paint("1;31", "failed:")
    };
    let _ = writeln!(
        text,
        "{label} {}, {}",
        plural(errors, "error"),
        plural(warnings, "warning")
    );
    json!({
        "text": text,
        "errors": errors,
        "warnings": warnings,
        "diagnostics": l.diagnostics(),
    })
}

/// The text shown when a file with errors is tested or run.
fn cannot_run(l: &Loaded) -> String {
    format!(
        "{}{} {} error(s); fix them first (Check shows the same list)\n",
        l.rendered(),
        paint("1;31", "cannot run:"),
        l.errors()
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
        | Schema::Table(_)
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
        Schema::Table(inner) if matches!(**inner, Schema::Again { .. }) => json!({}),
        Schema::Again { .. } | Schema::AgainVariant { .. } => Json::Null,
        Schema::Text | Schema::Any => json!(""),
        Schema::Number | Schema::Integer => json!(0),
        Schema::Bool => json!(false),
        Schema::Choice { options, .. } => {
            options.first().map(|(n, _)| json!(n)).unwrap_or(json!(""))
        }
        Schema::List(inner) => json!([example(inner)]),
        Schema::Table(inner) => json!({"key": example(inner)}),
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

fn literal_json(e: &prom::ast::Expr) -> Json {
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
    let decls = &l.project.modules[m].ast.decls;
    let flows: Vec<Json> = all
        .iter()
        .map(|f| {
            let inputs: Vec<Json> = f
                .inputs
                .iter()
                .map(|i| {
                    let s = rt.input_schema(m, i);
                    json!({"name": i.name.name, "type": s.describe(), "shape": shape(&s)})
                })
                .collect();
            let tests: Vec<Json> = decls
                .iter()
                .filter_map(|d| match d {
                    prom::ast::Decl::Test(t) => Some(t),
                    _ => None,
                })
                .filter(|t| match &t.flow {
                    Some(n) => n.name == f.name.name,
                    None => all.len() == 1,
                })
                .map(|t| {
                    let inputs: serde_json::Map<String, Json> = t
                        .inputs
                        .iter()
                        .map(|(n, e)| (n.name.clone(), literal_json(e)))
                        .collect();
                    let mut pretend = serde_json::Map::new();
                    for p in &t.pretends {
                        let step = p
                            .target
                            .parts
                            .last()
                            .map(|s| s.name.clone())
                            .unwrap_or_default();
                        let list = pretend.entry(step).or_insert_with(|| json!([]));
                        if let Json::Array(a) = list {
                            a.extend(p.values.iter().map(literal_json));
                        }
                    }
                    json!({"name": t.name, "inputs": inputs, "pretend": pretend})
                })
                .collect();
            json!({"name": f.name.name, "inputs": inputs, "tests": tests})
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

    let result = rt.run(m, flow, inputs);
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
    match result {
        Ok(v) => json!({
            "status": "finished",
            "steps": steps,
            "result": v.to_json(),
            "text": match &v {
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
    }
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

    /// A run may name its engine: the typed virtual machine gives what the
    /// dynamic one gives, question by question, `together` included.
    #[test]
    fn the_typed_engine_runs_the_same() {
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
                let mut req = json!({"inputs": inputs, "answers": given, "engine": "vm-dyn"});
                let vm = run_json(file, src, &[], &req);
                req["engine"] = json!("vm");
                let typed = run_json(file, src, &[], &req);
                assert_eq!(typed, vm, "{file} with {k} answer(s)");
            }
        }
        assert!(set_engine("vm"));
        assert!(!set_engine("fast"));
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
}
