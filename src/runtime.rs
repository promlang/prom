//! The interpreter: runs flows, asks the AI only at `ask`, and records the
//! path (which questions ran, in order).
//!
//! It assumes the project passed `prom check`; problems that check rules out
//! are reported as plain errors here rather than diagnosed again.

use crate::ast::*;
use crate::project::{Model, Project, name_key};
use crate::value::{FieldSchema, Schema, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path};
use std::time::Instant;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// Which question: module index, flow name, question name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StepKey {
    pub module: usize,
    pub flow: String,
    pub step: String,
}

/// Everything one `ask` sends to the AI (spec §7).
pub struct AskRequest<'a> {
    pub key: &'a StepKey,
    pub prompt: &'a str,
    pub schema: &'a Schema,
    pub documents: Vec<(String, String)>,
    pub values: Vec<(String, Value)>,
    pub model: &'a Model,
    /// A `when` right after this question has `otherwise`, so an answer
    /// outside the list goes there instead of being asked again (spec §5.4).
    pub fallback: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
}

pub struct Answer {
    pub value: Value,
    pub usage: Option<Usage>,
    pub attempts: u32,
}

/// Whatever answers questions: a provider, pretended answers in a test.
/// Shared by the branches of `together`, so it answers through `&self`.
pub trait Ai: Sync {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum Halt {
    /// `stop with "..."`: the flow ended with an error message.
    Stop(String),
    /// Something went wrong while running.
    Error(String),
    /// A question has no pretended answer and no AI is available.
    NeedsAi(String),
}

pub struct TraceEntry {
    pub key: StepKey,
    pub model: String,
    pub answer: Value,
    pub usage: Option<Usage>,
    pub attempts: u32,
    pub millis: u128,
}

enum Next {
    Go,
    Done(Value),
}

struct Frame<'p, 'o> {
    m: usize,
    flow: &'p FlowDecl,
    vars: HashMap<String, Value>,
    loops: Vec<HashMap<String, Value>>,
    /// In a branch of `together`: the values from before the block, read in
    /// place (never copied, never changed).
    outer: Option<&'o Frame<'p, 'o>>,
}

impl<'p, 'o> Frame<'p, 'o> {
    fn get(&self, name: &str) -> Option<&Value> {
        self.loops
            .iter()
            .rev()
            .find_map(|s| s.get(name))
            .or_else(|| self.vars.get(name))
            .or_else(|| self.outer.and_then(|o| o.get(name)))
    }
}

/// How deep flows may call each other (or themselves) before the run stops.
const MAX_DEPTH: usize = 1000;

/// Stack for the thread a run happens on. Each level of `run` takes a few
/// nested Rust calls (about 8 to 32 KB in a debug build), so `MAX_DEPTH`
/// levels need far more than a default thread stack. The memory is only
/// reserved, and touched as it is used.
const STACK_BYTES: usize = 256 * 1024 * 1024;

pub struct Runtime<'p, 'a> {
    p: &'p Project,
    ai: &'a dyn Ai,
    pub path: Vec<StepKey>,
    pub trace: Vec<TraceEntry>,
    depth: usize,
}

impl<'p, 'a> Runtime<'p, 'a> {
    pub fn new(p: &'p Project, ai: &'a dyn Ai) -> Self {
        Runtime {
            p,
            ai,
            path: vec![],
            trace: vec![],
            depth: 0,
        }
    }

    // ----- names -----

    pub fn flow(&self, m: usize, name: &str) -> Option<&'p FlowDecl> {
        self.p.modules[m].ast.decls.iter().find_map(|d| match d {
            Decl::Flow(f) if f.name.name == name => Some(f),
            _ => None,
        })
    }

    pub fn flows(&self, m: usize) -> Vec<&'p FlowDecl> {
        self.p.modules[m]
            .ast
            .decls
            .iter()
            .filter_map(|d| if let Decl::Flow(f) = d { Some(f) } else { None })
            .collect()
    }

    pub fn module(&self, m: usize, name: &str) -> Option<usize> {
        for d in &self.p.modules[m].ast.decls {
            if let Decl::Use(u) = d
                && u.local_name().name == name
            {
                return self.p.modules.iter().position(|x| x.rel == u.path());
            }
        }
        let key = name_key(name);
        let hits: Vec<usize> = self
            .p
            .modules
            .iter()
            .enumerate()
            .filter(|(_, x)| x.short == key)
            .map(|(i, _)| i)
            .collect();
        if hits.len() == 1 { Some(hits[0]) } else { None }
    }

    fn type_decl(&self, m: usize, q: &QualName) -> Option<(usize, &'p Decl)> {
        let is_type = |d: &Decl, n: &str| {
            matches!(d, Decl::Record(r) if r.name.name == n)
                || matches!(d, Decl::Choice(c) if c.name.name == n)
        };
        match q.parts.as_slice() {
            [n] => {
                if let Some(d) = self.p.modules[m]
                    .ast
                    .decls
                    .iter()
                    .find(|d| is_type(d, &n.name))
                {
                    return Some((m, d));
                }
                let hits: Vec<(usize, &Decl)> = self
                    .p
                    .modules
                    .iter()
                    .enumerate()
                    .flat_map(|(i, x)| {
                        x.ast
                            .decls
                            .iter()
                            .filter(|d| is_type(d, &n.name))
                            .map(move |d| (i, d))
                    })
                    .collect();
                if hits.len() == 1 { Some(hits[0]) } else { None }
            }
            [module, n] => {
                let t = self.module(m, &module.name)?;
                self.p.modules[t]
                    .ast
                    .decls
                    .iter()
                    .find(|d| is_type(d, &n.name))
                    .map(|d| (t, d))
            }
            _ => None,
        }
    }

    pub fn schema(&self, m: usize, t: &TypeRef) -> Schema {
        match t {
            TypeRef::YesNo(_) => Schema::Bool,
            TypeRef::List(i, _) => Schema::List(Box::new(self.schema(m, i))),
            TypeRef::OneOf(opts, _) => Schema::Choice {
                name: None,
                options: opts.iter().map(|o| (o.name.clone(), None)).collect(),
            },
            TypeRef::Named(q) => {
                if let [n] = q.parts.as_slice() {
                    match n.name.as_str() {
                        "text" => return Schema::Text,
                        "number" => return Schema::Number,
                        "integer" => return Schema::Integer,
                        _ => {}
                    }
                }
                match self.type_decl(m, q) {
                    Some((dm, Decl::Record(r))) => Schema::Record {
                        name: r.name.name.clone(),
                        fields: r
                            .fields
                            .iter()
                            .map(|f| FieldSchema {
                                name: f.name.name.clone(),
                                schema: self.schema(dm, &f.ty),
                                optional: f.optional,
                                desc: f.desc.clone(),
                            })
                            .collect(),
                    },
                    Some((_, Decl::Choice(c))) => Schema::Choice {
                        name: Some(c.name.name.clone()),
                        options: c
                            .options
                            .iter()
                            .map(|o| (o.name.name.clone(), o.desc.clone()))
                            .collect(),
                    },
                    _ => Schema::Any,
                }
            }
        }
    }

    pub fn input_schema(&self, m: usize, i: &Input) -> Schema {
        match &i.ty {
            Some(t) => self.schema(m, t),
            None => self.schema(
                m,
                &TypeRef::Named(QualName {
                    parts: vec![i.name.clone()],
                    span: i.name.span,
                }),
            ),
        }
    }

    fn document(&self, m: usize, q: &QualName) -> Result<(String, String), Halt> {
        let p = self.p;
        let local = |mm: usize, n: &str| {
            p.modules[mm].ast.decls.iter().find_map(|d| match d {
                Decl::Knowledge(k) if k.name.name == n => Some(p.root.join(&k.path)),
                _ => None,
            })
        };
        let path = match q.parts.as_slice() {
            [n] => local(m, &n.name).or_else(|| {
                let key = name_key(&n.name);
                let hits: Vec<_> = p.knowledge.iter().filter(|k| k.key == key).collect();
                (hits.len() == 1).then(|| p.root.join(&hits[0].rel))
            }),
            [module, n] => self.module(m, &module.name).and_then(|t| local(t, &n.name)),
            _ => None,
        };
        let path = path.ok_or_else(|| Halt::Error(format!("document `{}` not found", q.text())))?;
        let text = std::fs::read_to_string(&path)
            .map_err(|e| Halt::Error(format!("cannot read {}: {e}", path.display())))?;
        Ok((q.text(), text))
    }

    // ----- running -----

    /// Run a flow. `Ok` is its result (`missing` for flows without `gives`);
    /// `Err(Halt::Stop)` is a `stop with`.
    ///
    /// The outermost run happens on its own thread with a large stack, so a
    /// flow that runs itself up to `MAX_DEPTH` levels deep ends with a clear
    /// error instead of overflowing the stack.
    pub fn run(
        &mut self,
        m: usize,
        flow: &'p FlowDecl,
        inputs: HashMap<String, Value>,
    ) -> Result<Value, Halt> {
        if self.depth > 0 {
            return self.run_flow(m, flow, inputs);
        }
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("prom-run".into())
                .stack_size(STACK_BYTES)
                .spawn_scoped(scope, || self.run_flow(m, flow, inputs))
                .map_err(|e| Halt::Error(format!("cannot start the run: {e}")))?
                .join()
                .unwrap_or_else(|_| Err(Halt::Error("the run crashed".into())))
        })
    }

    fn run_flow(
        &mut self,
        m: usize,
        flow: &'p FlowDecl,
        inputs: HashMap<String, Value>,
    ) -> Result<Value, Halt> {
        if self.depth >= MAX_DEPTH {
            return Err(Halt::Error(format!(
                "flows called each other more than {MAX_DEPTH} levels deep"
            )));
        }
        for i in &flow.inputs {
            if !inputs.contains_key(&i.name.name) {
                return Err(Halt::Error(format!(
                    "flow `{}` needs input `{}`",
                    flow.name.name, i.name.name
                )));
            }
        }
        // Give inputs their declared shape (e.g. choices read from JSON text).
        let mut vars = HashMap::new();
        for i in &flow.inputs {
            let v = inputs[&i.name.name].clone();
            let schema = self.input_schema(m, i);
            let v = match schema.read(&v.to_json()) {
                Ok(typed) => typed,
                Err(e) => return Err(Halt::Error(format!("input `{}`: {e}", i.name.name))),
            };
            vars.insert(i.name.name.clone(), v);
        }
        let mut fr = Frame {
            m,
            flow,
            vars,
            loops: vec![],
            outer: None,
        };
        self.depth += 1;
        let out = self.block(&mut fr, &flow.body);
        self.depth -= 1;
        match out? {
            Next::Done(v) => Ok(v),
            Next::Go if flow.gives.is_none() => Ok(Value::Missing),
            Next::Go => Err(Halt::Error(format!(
                "flow `{}` ended without `finish`",
                flow.name.name
            ))),
        }
    }

    fn block(&mut self, fr: &mut Frame<'p, '_>, stmts: &'p [Stmt]) -> Result<Next, Halt> {
        for (i, s) in stmts.iter().enumerate() {
            if let Stmt::Ask(a) = s {
                let fallback = has_fallback(&a.name.name, &stmts[i + 1..]);
                let v = self.ask(fr, a, fallback)?;
                fr.vars.insert(a.name.name.clone(), v);
                continue;
            }
            if let Stmt::Together { branches, .. } = s {
                self.together(fr, branches, &stmts[i + 1..])?;
                continue;
            }
            if let Next::Done(v) = self.stmt(fr, s)? {
                return Ok(Next::Done(v));
            }
        }
        Ok(Next::Go)
    }

    fn stmt(&mut self, fr: &mut Frame<'p, '_>, s: &'p Stmt) -> Result<Next, Halt> {
        match s {
            Stmt::Ask(a) => {
                let v = self.ask(fr, a, false)?;
                fr.vars.insert(a.name.name.clone(), v);
            }
            Stmt::Set { name, value } => {
                let v = self.eval(fr, value)?;
                fr.vars.insert(name.name.clone(), v);
            }
            Stmt::Add { value, list, .. } => {
                let v = self.eval(fr, value)?;
                match fr.vars.get_mut(&list.name) {
                    Some(Value::List(items)) => items.push(v),
                    _ => return Err(Halt::Error(format!("`{}` is not a list", list.name))),
                }
            }
            Stmt::If {
                cond,
                then,
                otherwise,
                ..
            } => {
                if self.truthy(fr, cond)? {
                    return self.block(fr, then);
                } else if let Some(b) = otherwise {
                    return self.block(fr, b);
                }
            }
            Stmt::When(g) => {
                let subject = self.eval(fr, &g.subject)?;
                for arm in &g.arms {
                    for v in &arm.values {
                        if self.eval(fr, v)? == subject {
                            return self.block(fr, &arm.body);
                        }
                    }
                }
                match &g.otherwise {
                    Some(b) => return self.block(fr, b),
                    None => return Err(Halt::Error(format!("no `when` matched `{subject}`"))),
                }
            }
            Stmt::ForEach {
                var, iter, body, ..
            } => {
                let Value::List(items) = self.eval(fr, iter)? else {
                    return Err(Halt::Error("`for each` needs a list".into()));
                };
                for item in items {
                    fr.loops.push(HashMap::from([(var.name.clone(), item)]));
                    let r = self.block(fr, body);
                    fr.loops.pop();
                    if let Next::Done(v) = r? {
                        return Ok(Next::Done(v));
                    }
                }
            }
            Stmt::ForRange {
                var,
                from,
                to,
                body,
                ..
            } => {
                let from = int_arg("for each ... from", self.eval(fr, from)?)?;
                let to = int_arg("for each ... to", self.eval(fr, to)?)?;
                for n in from..=to {
                    fr.loops
                        .push(HashMap::from([(var.name.clone(), Value::Int(n))]));
                    let r = self.block(fr, body);
                    fr.loops.pop();
                    if let Next::Done(v) = r? {
                        return Ok(Next::Done(v));
                    }
                }
            }
            Stmt::RepeatWhile { cond, body, span } => {
                let limit = self.p.config.max_repeat;
                let mut rounds: u64 = 0;
                while self.truthy(fr, cond)? {
                    if rounds >= limit {
                        let file = self.p.sources.get(span.file);
                        let (line, _) = file.line_col(span.start as usize);
                        return Err(Halt::Error(format!(
                            "the `repeat while` loop on line {line} of {} ran {limit} times and was stopped; \
                             check that its condition becomes `no`, or raise `max_repeat` under `[run]` in prom.toml",
                            file.path.display()
                        )));
                    }
                    rounds += 1;
                    if let Next::Done(v) = self.block(fr, body)? {
                        return Ok(Next::Done(v));
                    }
                }
            }
            Stmt::Finish { value, .. } => {
                let v = match value {
                    Some(e) => self.eval(fr, e)?,
                    None => Value::Missing,
                };
                return Ok(Next::Done(v));
            }
            Stmt::Stop { message, .. } => {
                let msg = self.eval(fr, message)?;
                return Err(Halt::Stop(msg.to_string()));
            }
            Stmt::HandOver { run, .. } => {
                let v = self.run_call(fr, run)?;
                return Ok(Next::Done(v));
            }
            Stmt::Together { branches, .. } => self.together(fr, branches, &[])?,
            Stmt::Expr(e) => {
                self.eval(fr, e)?;
            }
        }
        Ok(Next::Go)
    }

    fn ask(
        &mut self,
        fr: &mut Frame<'p, '_>,
        a: &'p AskStmt,
        fallback: bool,
    ) -> Result<Value, Halt> {
        let key = StepKey {
            module: fr.m,
            flow: fr.flow.name.name.clone(),
            step: a.name.name.clone(),
        };
        let values: Vec<(String, Value)> = match &a.about {
            Some(list) => {
                let mut out = vec![];
                for e in list {
                    let name = e
                        .as_path()
                        .and_then(|p| p.last().map(|s| s.to_string()))
                        .unwrap_or_else(|| "value".into());
                    out.push((name, self.eval(fr, e)?));
                }
                out
            }
            None => fr
                .flow
                .inputs
                .iter()
                .map(|i| {
                    (
                        i.name.name.clone(),
                        fr.get(&i.name.name).cloned().unwrap_or(Value::Missing),
                    )
                })
                .collect(),
        };
        let mut documents = vec![];
        for q in &a.with {
            documents.push(self.document(fr.m, q)?);
        }
        let model_name = a
            .using
            .as_ref()
            .map(|u| u.name.as_str())
            .unwrap_or("default");
        let model = self
            .p
            .config
            .models
            .get(model_name)
            .ok_or_else(|| Halt::Error(format!("unknown model `{model_name}`")))?;
        let schema = self.schema(fr.m, &a.answer);

        let started = Instant::now();
        let req = AskRequest {
            key: &key,
            prompt: &a.prompt,
            schema: &schema,
            documents,
            values,
            model,
            fallback,
        };
        let answer = self.ai.ask(&req)?;
        self.trace.push(TraceEntry {
            key: key.clone(),
            model: model.model.clone(),
            answer: answer.value.clone(),
            usage: answer.usage,
            attempts: answer.attempts,
            millis: started.elapsed().as_millis(),
        });
        self.path.push(key);
        Ok(answer.value)
    }

    /// Runs each branch of `together` on its own thread and waits for all.
    ///
    /// Branches read the values from before the block in place and each makes
    /// one new value; `prom check` makes sure no branch reads another's. The
    /// results, the path and the trace are merged in the order the branches
    /// are written, and when several fail, the first one written decides, so
    /// a run never depends on which branch happened to finish first.
    fn together(
        &mut self,
        fr: &mut Frame<'p, '_>,
        branches: &'p [Stmt],
        rest: &'p [Stmt],
    ) -> Result<(), Halt> {
        type Done = (String, Value, Vec<TraceEntry>, Vec<StepKey>);
        let (p, ai, depth) = (self.p, self.ai, self.depth);
        let shared: &Frame = fr;
        let results: Vec<Result<Done, Halt>> = std::thread::scope(|scope| {
            let handles: Vec<_> = branches
                .iter()
                .map(|s| {
                    // Branches can run flows too, so they get the same
                    // large stack as the outermost run.
                    let builder = std::thread::Builder::new().stack_size(STACK_BYTES);
                    builder.spawn_scoped(scope, move || {
                        let mut rt = Runtime {
                            p,
                            ai,
                            path: vec![],
                            trace: vec![],
                            depth,
                        };
                        let mut own = Frame {
                            m: shared.m,
                            flow: shared.flow,
                            vars: HashMap::new(),
                            loops: vec![],
                            outer: Some(shared),
                        };
                        let (name, value) = match s {
                            Stmt::Ask(a) => {
                                let fallback = has_fallback(&a.name.name, rest);
                                (a.name.name.clone(), rt.ask(&mut own, a, fallback)?)
                            }
                            Stmt::Set { name, value } => {
                                (name.name.clone(), rt.eval(&mut own, value)?)
                            }
                            _ => {
                                return Err(Halt::Error(
                                    "each line inside `together` is an `ask` or a `set`".into(),
                                ));
                            }
                        };
                        Ok((name, value, rt.trace, rt.path))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.map_err(|e| Halt::Error(format!("cannot start a branch: {e}")))?
                        .join()
                        .unwrap_or_else(|_| {
                            Err(Halt::Error("a branch of `together` crashed".into()))
                        })
                })
                .collect()
        });
        for r in results {
            let (name, value, trace, path) = r?;
            fr.vars.insert(name, value);
            self.trace.extend(trace);
            self.path.extend(path);
        }
        Ok(())
    }

    fn run_call(&mut self, fr: &mut Frame<'p, '_>, run: &'p Run) -> Result<Value, Halt> {
        let (tm, flow) = match run.target.parts.as_slice() {
            [f] => (fr.m, self.flow(fr.m, &f.name)),
            [module, f] => match self.module(fr.m, &module.name) {
                Some(t) => (t, self.flow(t, &f.name)),
                None => (fr.m, None),
            },
            _ => (fr.m, None),
        };
        let flow = flow.ok_or_else(|| Halt::Error(format!("no flow `{}`", run.target.text())))?;
        let mut inputs = HashMap::new();
        for (n, e) in &run.args {
            inputs.insert(n.name.clone(), self.eval(fr, e)?);
        }
        // Inputs not given explicitly are passed by name.
        for i in &flow.inputs {
            if !inputs.contains_key(&i.name.name)
                && let Some(v) = fr.get(&i.name.name)
            {
                inputs.insert(i.name.name.clone(), v.clone());
            }
        }
        self.run(tm, flow, inputs)
    }

    // ----- expressions -----

    fn truthy(&mut self, fr: &mut Frame<'p, '_>, e: &'p Expr) -> Result<bool, Halt> {
        match self.eval(fr, e)? {
            Value::Bool(b) => Ok(b),
            other => Err(Halt::Error(format!(
                "a condition must be yes/no, got {}",
                other.kind()
            ))),
        }
    }

    fn eval(&mut self, fr: &mut Frame<'p, '_>, e: &'p Expr) -> Result<Value, Halt> {
        Ok(match &e.kind {
            ExprKind::Int(n) => Value::Int(*n),
            ExprKind::Float(f) => Value::Num(*f),
            ExprKind::Str(s) => Value::Text(s.clone()),
            ExprKind::Bool(b) => Value::Bool(*b),
            ExprKind::Missing => Value::Missing,
            // A name that is not a variable is an answer of a choice (`billing`).
            ExprKind::Var(n) => fr
                .get(n)
                .cloned()
                .unwrap_or_else(|| Value::Choice(n.clone())),
            ExprKind::Field(base, f) => match self.eval(fr, base)? {
                Value::Record(r) => r.get(&f.name).cloned().unwrap_or(Value::Missing),
                Value::Missing => {
                    return Err(Halt::Error(format!(
                        "cannot read `.{}` of a missing value",
                        f.name
                    )));
                }
                other => {
                    return Err(Halt::Error(format!(
                        "{} has no field `{}`",
                        other.kind(),
                        f.name
                    )));
                }
            },
            // `list[i]` is `item(list, i)`: items are numbered from 1.
            ExprKind::Index(base, idx) => {
                let (list, i) = (self.eval(fr, base)?, self.eval(fr, idx)?);
                item(list, i)?
            }
            ExprKind::Call(callee, args) => self.call(fr, callee, args)?,
            ExprKind::Run(run) => self.run_call(fr, run)?,
            ExprKind::Unary(UnOp::Not, inner) => Value::Bool(!self.truthy(fr, inner)?),
            ExprKind::Unary(UnOp::Neg, inner) => match self.eval(fr, inner)? {
                Value::Int(n) => Value::Int(-n),
                Value::Num(n) => Value::Num(-n),
                other => {
                    return Err(Halt::Error(format!(
                        "`-` needs a number, got {}",
                        other.kind()
                    )));
                }
            },
            ExprKind::Binary(op, l, r) => self.binary(fr, *op, l, r)?,
            ExprKind::OneOf {
                value,
                items,
                negated,
            } => {
                let v = self.eval(fr, value)?;
                let mut found = false;
                if let [only] = items.as_slice() {
                    match self.eval(fr, only)? {
                        Value::List(list) if !matches!(v, Value::List(_)) => {
                            found = list.contains(&v);
                        }
                        other => found = other == v,
                    }
                } else {
                    for it in items {
                        if self.eval(fr, it)? == v {
                            found = true;
                            break;
                        }
                    }
                }
                Value::Bool(found != *negated)
            }
            ExprKind::List(items) => Value::List(
                items
                    .iter()
                    .map(|i| self.eval(fr, i))
                    .collect::<Result<_, _>>()?,
            ),
            ExprKind::Record { fields, .. } => {
                let mut out = BTreeMap::new();
                for (k, v) in fields {
                    out.insert(k.name.clone(), self.eval(fr, v)?);
                }
                Value::Record(out)
            }
        })
    }

    fn binary(
        &mut self,
        fr: &mut Frame<'p, '_>,
        op: BinOp,
        l: &'p Expr,
        r: &'p Expr,
    ) -> Result<Value, Halt> {
        match op {
            BinOp::And => return Ok(Value::Bool(self.truthy(fr, l)? && self.truthy(fr, r)?)),
            BinOp::Or => return Ok(Value::Bool(self.truthy(fr, l)? || self.truthy(fr, r)?)),
            _ => {}
        }
        let (a, b) = (self.eval(fr, l)?, self.eval(fr, r)?);
        Ok(match op {
            BinOp::Eq => Value::Bool(a == b),
            BinOp::Ne => Value::Bool(a != b),
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) else {
                    return Err(Halt::Error(format!(
                        "cannot compare {} and {}",
                        a.kind(),
                        b.kind()
                    )));
                };
                Value::Bool(match op {
                    BinOp::Lt => x < y,
                    BinOp::Le => x <= y,
                    BinOp::Gt => x > y,
                    _ => x >= y,
                })
            }
            BinOp::Add => match (a, b) {
                (Value::Text(x), Value::Text(y)) => Value::Text(x + &y),
                (Value::List(mut x), Value::List(y)) => {
                    x.extend(y);
                    Value::List(x)
                }
                (x, y) => arith(op, &x, &y)?,
            },
            _ => arith(op, &a, &b)?,
        })
    }

    fn call(
        &mut self,
        fr: &mut Frame<'p, '_>,
        callee: &'p Expr,
        args: &'p [Expr],
    ) -> Result<Value, Halt> {
        let name = match &callee.kind {
            ExprKind::Var(n) => n.as_str(),
            _ => return Err(Halt::Error("unknown function".into())),
        };
        match (name, args) {
            ("count", [x]) => match self.eval(fr, x)? {
                Value::List(items) => Ok(Value::Int(items.len() as i64)),
                Value::Text(s) => Ok(Value::Int(s.chars().count() as i64)),
                other => Err(Halt::Error(format!(
                    "`count` needs a list or text, got {}",
                    other.kind()
                ))),
            },
            ("sum", [list, field]) => {
                let field = match &field.kind {
                    ExprKind::Var(f) | ExprKind::Str(f) => f.clone(),
                    _ => return Err(Halt::Error("`sum` needs a field name".into())),
                };
                let Value::List(items) = self.eval(fr, list)? else {
                    return Err(Halt::Error("`sum` needs a list".into()));
                };
                let mut total = Value::Int(0);
                for it in items {
                    let v = match it {
                        Value::Record(r) => r.get(&field).cloned().unwrap_or(Value::Missing),
                        other => other,
                    };
                    total = arith(BinOp::Add, &total, &v)?;
                }
                Ok(total)
            }
            ("read_file", [path]) => {
                let path = text_arg(name, self.eval(fr, path)?)?;
                read_project_file(&self.p.root, &path).map(Value::Text)
            }
            ("first" | "last", [list]) => match self.eval(fr, list)? {
                Value::List(items) => {
                    let pick = if name == "first" {
                        items.into_iter().next()
                    } else {
                        items.into_iter().last()
                    };
                    pick.ok_or_else(|| {
                        Halt::Error(format!("`{name}` of an empty list: the list has no items"))
                    })
                }
                other => Err(Halt::Error(format!(
                    "`{name}` needs a list, got {}",
                    other.kind()
                ))),
            },
            ("part", [list, from, to]) => {
                let v = self.eval(fr, list)?;
                let from = int_arg(name, self.eval(fr, from)?)?;
                let to = int_arg(name, self.eval(fr, to)?)?;
                match v {
                    Value::List(items) => {
                        let (skip, take) = part_range(from, to);
                        Ok(Value::List(
                            items.into_iter().skip(skip).take(take).collect(),
                        ))
                    }
                    other => Ok(Value::Text(part(&text_arg(name, other)?, from, to))),
                }
            }
            ("item", [list, i]) => {
                let (list, i) = (self.eval(fr, list)?, self.eval(fr, i)?);
                item(list, i)
            }
            _ => {
                let mut values = Vec::with_capacity(args.len());
                for a in args {
                    values.push(self.eval(fr, a)?);
                }
                text_builtin(name, values)
            }
        }
    }
}

// ----- built-ins for text, lists and files (spec §5.10) -----

fn text_arg(name: &str, v: Value) -> Result<String, Halt> {
    match v {
        Value::Text(s) => Ok(s),
        other => Err(Halt::Error(format!(
            "`{name}` needs text, got {}",
            other.kind()
        ))),
    }
}

fn int_arg(name: &str, v: Value) -> Result<i64, Halt> {
    match v {
        Value::Int(n) => Ok(n),
        other => Err(Halt::Error(format!(
            "`{name}` needs a whole number, got {}",
            other.kind()
        ))),
    }
}

fn text_list(items: impl IntoIterator<Item = impl Into<String>>) -> Value {
    Value::List(items.into_iter().map(|s| Value::Text(s.into())).collect())
}

/// The `i`-th item of a list, counting from 1. Used by `item(list, i)` and
/// `list[i]`.
fn item(list: Value, i: Value) -> Result<Value, Halt> {
    let (Value::List(items), Value::Int(i)) = (list, i) else {
        return Err(Halt::Error(
            "only lists have numbered items, and the number must be whole".into(),
        ));
    };
    let n = items.len();
    usize::try_from(i)
        .ok()
        .and_then(|i| i.checked_sub(1))
        .and_then(|i| items.into_iter().nth(i))
        .ok_or_else(|| {
            Halt::Error(format!(
                "no item number {i}: the list has {n} item(s), numbered from 1"
            ))
        })
}

/// Characters `from` to `to` of `t`, both counted from 1 and included,
/// clamped to the text. `from > to` gives "".
fn part(t: &str, from: i64, to: i64) -> String {
    let (skip, take) = part_range(from, to);
    t.chars().skip(skip).take(take).collect()
}

/// How many items to skip and take for `part(x, from, to)`, on text or a
/// list: counted from 1, both ends included, clamped; `from > to` takes none.
fn part_range(from: i64, to: i64) -> (usize, usize) {
    let from = from.max(1);
    if to < from {
        return (0, 0);
    }
    ((from - 1) as usize, (to - from + 1) as usize)
}

/// Reads a number the way prom writes one: `42`, `-1.5`, `1_000_000`.
/// Anything else (`1e5`, `inf`, spaces) is not a number.
fn number_of(t: &str) -> Option<Value> {
    let body = t.strip_prefix('-').unwrap_or(t);
    let (whole, frac) = match body.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (body, None),
    };
    let digits = |s: &str| {
        !s.is_empty()
            && !s.starts_with('_')
            && !s.ends_with('_')
            && s.chars().all(|c| c.is_ascii_digit() || c == '_')
    };
    if !digits(whole) || frac.is_some_and(|f| !digits(f)) {
        return None;
    }
    let clean: String = t.chars().filter(|c| *c != '_').collect();
    if frac.is_none()
        && let Ok(n) = clean.parse::<i64>()
    {
        return Some(Value::Int(n));
    }
    clean.parse::<f64>().ok().map(Value::Num)
}

/// The built-ins that only look at their values (no flow state, no files).
fn text_builtin(name: &str, args: Vec<Value>) -> Result<Value, Halt> {
    let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Missing);
    let text = |i: usize| text_arg(name, arg(i));
    Ok(match name {
        "length" => Value::Int(text(0)?.chars().count() as i64),
        "characters" => text_list(text(0)?.chars().map(String::from)),
        "trim" => Value::Text(text(0)?.trim().to_string()),
        "lower" => Value::Text(text(0)?.to_lowercase()),
        "upper" => Value::Text(text(0)?.to_uppercase()),
        // `str::lines` splits on `\n` and drops a `\r` before it.
        "lines" => text_list(text(0)?.lines().map(String::from)),
        "starts_with" => Value::Bool(text(0)?.starts_with(&text(1)?)),
        "ends_with" => Value::Bool(text(0)?.ends_with(&text(1)?)),
        "contains" => Value::Bool(text(0)?.contains(&text(1)?)),
        "split" => {
            let (t, sep) = (text(0)?, text(1)?);
            if sep.is_empty() {
                return Err(Halt::Error(
                    "`split` needs a separator that is not empty; use `characters(t)` to split into characters".into(),
                ));
            }
            text_list(t.split(&sep).map(String::from))
        }
        "join" => {
            let Value::List(items) = arg(0) else {
                return Err(Halt::Error("`join` needs a list of text".into()));
            };
            let parts = items
                .into_iter()
                .map(|v| text_arg(name, v))
                .collect::<Result<Vec<_>, _>>()?;
            Value::Text(parts.join(&text(1)?))
        }
        "text_of" => match arg(0) {
            v @ (Value::Text(_)
            | Value::Choice(_)
            | Value::Int(_)
            | Value::Num(_)
            | Value::Bool(_)) => Value::Text(v.to_string()),
            other => {
                return Err(Halt::Error(format!(
                    "`text_of` needs text, a number, yes/no or an answer, got {}",
                    other.kind()
                )));
            }
        },
        "number_of" => number_of(&text(0)?).unwrap_or(Value::Missing),
        // The same Unicode tests the lexer uses for names (spec §5.10).
        "is_letter" => every_char(&text(0)?, char::is_alphabetic),
        "is_numeric" => every_char(&text(0)?, char::is_numeric),
        "is_mark" => every_char(&text(0)?, is_combining_mark),
        "normalize" => Value::Text(text(0)?.nfc().collect()),
        "character_of" => {
            let code = int_arg(name, arg(0))?;
            let ch = u32::try_from(code).ok().and_then(char::from_u32);
            match ch {
                Some(c) => Value::Text(c.to_string()),
                None => {
                    return Err(Halt::Error(format!(
                        "`character_of`: {code} is not the number of a Unicode character"
                    )));
                }
            }
        }
        _ => return Err(Halt::Error(format!("unknown function `{name}`"))),
    })
}

/// `yes` when `t` is not empty and every character passes `test`.
fn every_char(t: &str, test: impl Fn(char) -> bool) -> Value {
    Value::Bool(!t.is_empty() && t.chars().all(test))
}

/// Reads a UTF-8 file inside the project. The path is relative to the
/// project root; absolute paths and paths that leave the root (with `..` or
/// through a link) are refused, so a flow only ever sees its own project.
fn read_project_file(root: &Path, rel: &str) -> Result<String, Halt> {
    let refuse = |why: &str| Halt::Error(format!("`read_file(\"{rel}\")`: {why}"));
    let given = Path::new(rel);
    if rel.is_empty() {
        return Err(refuse("the path is empty"));
    }
    if given.is_absolute() || rel.starts_with('/') || rel.starts_with('\\') {
        return Err(refuse(
            "the path must be relative to the project root, not absolute",
        ));
    }
    if given
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(refuse("the path must stay inside the project (no `..`)"));
    }
    let full = root.join(given);
    let (Ok(real_root), Ok(real)) = (root.canonicalize(), full.canonicalize()) else {
        return Err(refuse("no such file in the project"));
    };
    if !real.starts_with(&real_root) {
        return Err(refuse("the path leads outside the project"));
    }
    let bytes = std::fs::read(&real).map_err(|e| refuse(&format!("cannot read it: {e}")))?;
    String::from_utf8(bytes).map_err(|_| refuse("the file is not UTF-8 text"))
}

fn arith(op: BinOp, a: &Value, b: &Value) -> Result<Value, Halt> {
    if let (Value::Int(x), Value::Int(y)) = (a, b)
        && op != BinOp::Div
    {
        let r = match op {
            BinOp::Add => x.checked_add(*y),
            BinOp::Sub => x.checked_sub(*y),
            _ => x.checked_mul(*y),
        };
        return r
            .map(Value::Int)
            .ok_or_else(|| Halt::Error("number too large".into()));
    }
    let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) else {
        return Err(Halt::Error(format!(
            "cannot do arithmetic with {} and {}",
            a.kind(),
            b.kind()
        )));
    };
    Ok(Value::Num(match op {
        BinOp::Add => x + y,
        BinOp::Sub => x - y,
        BinOp::Mul => x * y,
        _ => {
            if y == 0.0 {
                return Err(Halt::Error("division by zero".into()));
            }
            x / y
        }
    }))
}

/// Whether the first `when` on `name` after its question has `otherwise`.
fn has_fallback(name: &str, rest: &[Stmt]) -> bool {
    rest.iter()
        .find_map(|s| match s {
            Stmt::When(g) if g.subject.as_path().is_some_and(|p| p == [name]) => {
                Some(g.otherwise.is_some())
            }
            _ => None,
        })
        .unwrap_or(false)
}
