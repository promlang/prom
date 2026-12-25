//! `prom test`: run each `test` with pretended answers and compare the path
//! (or the stop message) with what the test expects.

use crate::ast::*;
use crate::project::Project;
use crate::runtime::{Ai, Answer, AskRequest, Halt, Runtime, StepKey};
use crate::span::{FileId, Span};
use crate::trace;
use crate::value::Value;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Mutex;

/// Answers fixed by `pretend`; anything else goes to `live`, if there is one.
pub struct Pretend<'a> {
    answers: Mutex<HashMap<StepKey, VecDeque<Value>>>,
    live: Option<&'a dyn Ai>,
}

impl Ai for Pretend<'_> {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        let pretended = self
            .answers
            .lock()
            .unwrap()
            .get_mut(req.key)
            .and_then(VecDeque::pop_front);
        if let Some(v) = pretended {
            // Give the pretended value the answer's shape (e.g. `billing` as a choice).
            let value = req.schema.read(&v.to_json()).unwrap_or(v);
            return Ok(Answer {
                value,
                usage: None,
                attempts: 0,
            });
        }
        match self.live {
            Some(ai) => ai.ask(req),
            None => Err(Halt::NeedsAi(req.key.step.clone())),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Pass,
    Fail(String),
    /// A question had no pretended answer and no AI was available.
    Skipped(String),
}

pub struct TestReport {
    pub module: String,
    pub name: String,
    pub outcome: Outcome,
}

/// A value written in a test (no variables: bare names are answers).
pub fn literal(e: &Expr) -> Result<Value, String> {
    literal_in(e, &|_| None)
}

/// A value written in a test, where `variant` tells the option a type
/// written out names, if it is one of a choice with fields: `node.ask`
/// in `node.ask { ... }` and `node.done`.
pub fn literal_in(
    e: &Expr,
    variant: &dyn Fn(&QualName) -> Option<String>,
) -> Result<Value, String> {
    let literal = |e: &Expr| literal_in(e, variant);
    let kind =
        |q: &QualName| variant(q).map(|k| ("kind".to_string(), Value::Choice(k.as_str().into())));
    Ok(match &e.kind {
        ExprKind::Int(n) => Value::Int(*n),
        ExprKind::Float(f) => Value::Num(*f),
        ExprKind::Str(s) => Value::text(s.as_str()),
        ExprKind::Bool(b) => Value::Bool(*b),
        ExprKind::Missing => Value::Missing,
        ExprKind::Var(n) => Value::Choice(n.as_str().into()),
        ExprKind::Unary(UnOp::Neg, i) => match literal(i)? {
            Value::Int(n) => Value::Int(n.checked_neg().ok_or(crate::runtime::says::TOO_LARGE)?),
            Value::Num(n) => Value::Num(-n),
            _ => return Err("`-` needs a number".into()),
        },
        ExprKind::List(items) => Value::list(items.iter().map(literal).collect::<Result<_, _>>()?),
        ExprKind::Record { fields, ty } => {
            let mut out = BTreeMap::new();
            for (k, v) in fields {
                out.insert(k.name.clone(), literal(v)?);
            }
            out.extend(ty.as_ref().and_then(kind));
            Value::record(out)
        }
        ExprKind::Field(..) => match e.as_qual().as_ref().and_then(kind) {
            Some(k) => Value::record(BTreeMap::from([k])),
            None => return Err("tests can only use plain values".into()),
        },
        _ => return Err("tests can only use plain values".into()),
    })
}

/// Whether a flow's result is the one a test expects, with prom's
/// equality (an answer equals text of the same spelling, numbers compare by
/// value), records field by field. A field left out of a record written in
/// the test is `missing`.
fn same_result(want: &Value, got: &Value) -> bool {
    match (want, got) {
        (Value::Record(a), Value::Record(b)) => a.keys().chain(b.keys()).all(|k| {
            same_result(
                a.get(k).unwrap_or(&Value::Missing),
                b.get(k).unwrap_or(&Value::Missing),
            )
        }),
        (Value::List(a), Value::List(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| same_result(x, y))
        }
        _ => want == got,
    }
}

fn ask_names(stmts: &[Stmt], out: &mut Vec<String>) {
    for s in stmts {
        match s {
            Stmt::Ask(a) => out.push(a.name.name.clone()),
            Stmt::If {
                then, otherwise, ..
            } => {
                ask_names(then, out);
                if let Some(b) = otherwise {
                    ask_names(b, out);
                }
            }
            Stmt::When(g) => {
                for arm in &g.arms {
                    ask_names(&arm.body, out);
                }
                if let Some(b) = &g.otherwise {
                    ask_names(b, out);
                }
            }
            Stmt::ForEach { body, .. }
            | Stmt::ForRange { body, .. }
            | Stmt::RepeatWhile { body, .. } => ask_names(body, out),
            Stmt::Together { branches, .. } => ask_names(branches, out),
            _ => {}
        }
    }
}

fn has_ask(flow: &FlowDecl, name: &str) -> bool {
    let mut names = vec![];
    ask_names(&flow.body, &mut names);
    names.iter().any(|n| n == name)
}

/// `q`, `module.q`, `flow.q`, `module.flow.q` → the question it names.
fn resolve_step(rt: &Runtime, m: usize, flow: &str, q: &QualName) -> Option<StepKey> {
    let key = |module: usize, f: &str, s: &str| StepKey {
        module,
        flow: f.to_string(),
        step: s.to_string(),
    };
    match q.parts.as_slice() {
        [s] => Some(key(m, flow, &s.name)),
        [a, s] => {
            if let Some(t) = rt.module(m, &a.name) {
                let hits: Vec<&FlowDecl> = rt
                    .flows(t)
                    .into_iter()
                    .filter(|f| has_ask(f, &s.name))
                    .collect();
                if let [f] = hits.as_slice() {
                    return Some(key(t, &f.name.name, &s.name));
                }
            }
            Some(key(m, &a.name, &s.name))
        }
        [a, f, s] => rt.module(m, &a.name).map(|t| key(t, &f.name, &s.name)),
        _ => None,
    }
}

/// How a test for `flow` in module `m` names the question `key`: the
/// shortest of `q`, `flow.q`, `module.q` and `module.flow.q` that a test
/// reads back as `key`. `None` when none does.
pub fn question_name(p: &Project, m: usize, flow: &str, key: &StepKey) -> Option<String> {
    let none = Pretend {
        answers: Mutex::new(HashMap::new()),
        live: None,
    };
    let rt = Runtime::new(p, &none);
    let short = &p.modules[key.module].short;
    let span = Span::new(FileId(0), 0, 0);
    let candidates: [&[&str]; 4] = [
        &[&key.step],
        &[&key.flow, &key.step],
        &[short, &key.step],
        &[short, &key.flow, &key.step],
    ];
    candidates.into_iter().find_map(|parts| {
        let q = QualName {
            parts: parts
                .iter()
                .map(|n| Ident {
                    name: n.to_string(),
                    span,
                })
                .collect(),
            span,
        };
        (resolve_step(&rt, m, flow, &q).as_ref() == Some(key)).then(|| parts.join("."))
    })
}

pub fn run_tests(p: &Project, live: Option<&dyn Ai>) -> Vec<TestReport> {
    run_tests_in(p, live, |_| true)
}

/// Run the tests of the modules `only` accepts, of those the program
/// lowers ([`Project::lowers`]): the tests of a module a run does not reach
/// are never run, as its flows are not (spec/typed.md §6.64).
pub fn run_tests_in(
    p: &Project,
    live: Option<&dyn Ai>,
    only: impl Fn(usize) -> bool,
) -> Vec<TestReport> {
    let mut reports = vec![];
    for (m, module) in p.modules.iter().enumerate() {
        if !only(m) || !p.lowers(m) {
            continue;
        }
        for d in &module.ast.decls {
            let Decl::Test(t) = d else { continue };
            let outcome = run_one(p, m, t, live);
            reports.push(TestReport {
                module: module.rel.clone(),
                name: t.name.clone(),
                outcome,
            });
        }
    }
    reports
}

/// What a test runs: its flow, its inputs and its pretended answers.
pub struct Plan<'p> {
    pub flow: &'p FlowDecl,
    pub inputs: HashMap<String, Value>,
    pub answers: HashMap<StepKey, VecDeque<Value>>,
}

/// The flow, inputs and pretended answers of test `t` in module `m`, or why
/// the test cannot run.
pub fn plan<'p>(p: &'p Project, m: usize, t: &TestDecl) -> Result<Plan<'p>, String> {
    // Resolve names with a runtime that never asks anything.
    let none = Pretend {
        answers: Mutex::new(HashMap::new()),
        live: None,
    };
    let names = Runtime::new(p, &none);
    let flow = match &t.flow {
        Some(n) => names.flow(m, &n.name),
        None => {
            let all = names.flows(m);
            if all.len() == 1 { Some(all[0]) } else { None }
        }
    };
    let Some(flow) = flow else {
        return Err("cannot tell which flow this test is for".into());
    };
    let fname = flow.name.name.clone();

    let variant = |q: &QualName| names.variant_kind(m, q).map(str::to_string);
    let literal = |e: &Expr| literal_in(e, &variant);
    let mut inputs = HashMap::new();
    for (n, e) in &t.inputs {
        match literal(e) {
            Ok(v) => {
                inputs.insert(n.name.clone(), v);
            }
            Err(err) => return Err(format!("input `{}`: {err}", n.name)),
        }
    }
    let mut answers: HashMap<StepKey, VecDeque<Value>> = HashMap::new();
    for pr in &t.pretends {
        let Some(key) = resolve_step(&names, m, &fname, &pr.target) else {
            return Err(format!("no question `{}`", pr.target.text()));
        };
        for v in &pr.values {
            match literal(v) {
                Ok(v) => answers.entry(key.clone()).or_default().push_back(v),
                Err(err) => return Err(format!("pretend `{}`: {err}", pr.target.text())),
            }
        }
    }
    Ok(Plan {
        flow,
        inputs,
        answers,
    })
}

fn run_one(p: &Project, m: usize, t: &TestDecl, live: Option<&dyn Ai>) -> Outcome {
    let Plan {
        flow,
        inputs,
        answers,
    } = match plan(p, m, t) {
        Ok(plan) => plan,
        Err(e) => return Outcome::Fail(e),
    };
    let none = Pretend {
        answers: Mutex::new(HashMap::new()),
        live: None,
    };
    let names = Runtime::new(p, &none);
    let fname = flow.name.name.clone();
    let variant = |q: &QualName| names.variant_kind(m, q).map(str::to_string);
    let literal = |e: &Expr| literal_in(e, &variant);
    let expected: Result<Vec<StepKey>, String> = match &t.expect {
        Some(Expect::Steps(steps)) => steps
            .iter()
            .map(|q| {
                resolve_step(&names, m, &fname, q)
                    .ok_or_else(|| format!("no question `{}`", q.text()))
            })
            .collect(),
        _ => Ok(vec![]),
    };
    let expected = match expected {
        Ok(e) => e,
        Err(e) => return Outcome::Fail(e),
    };

    let ai = Pretend {
        answers: Mutex::new(answers),
        live,
    };
    let mut rt = Runtime::new(p, &ai);
    let result = rt.run(m, flow, inputs);
    let path = rt.path.clone();
    let show = |keys: &[StepKey]| {
        keys.iter()
            .map(|k| k.step.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };

    let want_result = match t.expect_result.as_ref().map(literal) {
        None => None,
        Some(Ok(v)) => Some(v),
        Some(Err(err)) => return Outcome::Fail(format!("expect result: {err}")),
    };
    // The flow finished: compare the path, if the test expects one, and
    // the result, if it expects one.
    let finished = |v: Value| {
        if t.expect.is_some() && path != expected {
            return Outcome::Fail(format!(
                "expected steps: {}\n     actual steps:   {}",
                show(&expected),
                show(&path)
            ));
        }
        match &want_result {
            // Equality as prom sees it: an answer equals text with the same
            // spelling, numbers compare by value, records field by field.
            Some(want) if !same_result(want, &v) => Outcome::Fail(format!(
                "expected result: {}\n     actual result:   {}",
                trace::literal(want),
                trace::literal(&v)
            )),
            _ => Outcome::Pass,
        }
    };
    match (&t.expect, result) {
        (_, Err(Halt::NeedsAi(step))) => Outcome::Skipped(format!(
            "`{step}` needs the AI (add `pretend {step} is ...` to run it offline)"
        )),
        (_, Err(Halt::Error(e))) => Outcome::Fail(format!("error: {e}")),
        (Some(Expect::Steps(_)), Ok(v)) => finished(v),
        (None, Ok(v)) if want_result.is_some() => finished(v),
        (None, Err(Halt::Stop(msg))) if want_result.is_some() => {
            Outcome::Fail(format!("stopped with \"{msg}\" after: {}", show(&path)))
        }
        (Some(Expect::Steps(_)), Err(Halt::Stop(msg))) => {
            Outcome::Fail(format!("stopped with \"{msg}\" after: {}", show(&path)))
        }
        (Some(Expect::Stop(e)), Err(Halt::Stop(msg))) => match literal(e) {
            Ok(want) if want.to_string() == msg => Outcome::Pass,
            Ok(want) => Outcome::Fail(format!("expected stop \"{want}\", got \"{msg}\"")),
            Err(err) => Outcome::Fail(err),
        },
        (Some(Expect::Stop(e)), Ok(v)) => Outcome::Fail(format!(
            "expected stop {}, but finished with {v} after: {}",
            literal(e).map(|w| format!("\"{w}\"")).unwrap_or_default(),
            show(&path)
        )),
        (None, _) => Outcome::Fail("no `expect` line".into()),
    }
}
