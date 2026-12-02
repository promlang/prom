//! The interpreter: runs flows, asks the AI only at `ask`, and records the
//! path (which questions ran, in order).
//!
//! It assumes the project passed `prom check`; problems that check rules out
//! are reported as plain errors here rather than diagnosed again.

use crate::ast::*;
use crate::project::{Model, Project, name_key};
use crate::value::{FieldSchema, OptionSchema, Schema, Text, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path};
use std::sync::{Arc, Weak};
#[cfg(not(target_arch = "wasm32"))]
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
    /// Filled in by the [`Ai`] that answers: the `retry` field of each
    /// attempt after the first (spec/providers.md), for the trace.
    pub retries: std::cell::RefCell<Vec<serde_json::Value>>,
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
    /// The provider named for the model in `prom.toml` (`auto` when none is).
    pub provider: String,
    pub answer: Value,
    pub usage: Option<Usage>,
    pub attempts: u32,
    pub millis: u128,
    /// What the AI saw, kept only when [`Runtime::record`] is set.
    pub asked: Option<Asked>,
    /// The question got no answer: why. Recorded only when
    /// [`Runtime::record`] is set; `answer` is then `missing`.
    pub error: Option<String>,
    /// Asked in a branch of a `together` block that failed as a whole, so
    /// its answer was never used. Recorded only when [`Runtime::record`] is
    /// set.
    pub failed_block: bool,
}

/// What one question showed the AI (spec §7), for a trace file.
pub struct Asked {
    pub prompt: String,
    /// The names of the documents given with `with`.
    pub documents: Vec<String>,
    pub values: Vec<(String, Value)>,
    /// The request as it goes to a provider: `system`, `input` and `schema`
    /// (spec/providers.md), without provider options.
    pub request: serde_json::Value,
    /// The `retry` field of each attempt after the first, in order.
    pub retries: Vec<serde_json::Value>,
}

enum Next {
    Go,
    Done(Value),
}

struct Frame<'p, 'o> {
    m: usize,
    flow: &'p FlowDecl,
    vars: Vars<'p>,
    /// The variables of the `for each` loops around the running line,
    /// innermost last.
    loops: Vec<(&'p str, Value)>,
    /// In a branch of `together`: the values from before the block, read in
    /// place (never copied, never changed).
    outer: Option<&'o Frame<'p, 'o>>,
}

impl<'p, 'o> Frame<'p, 'o> {
    fn get(&self, name: &str) -> Option<&Value> {
        self.loops
            .iter()
            .rev()
            .find_map(|(n, v)| (*n == name).then_some(v))
            .or_else(|| self.vars.get(name))
            .or_else(|| self.outer.and_then(|o| o.get(name)))
    }
}

/// The variables of a flow. A flow has few, so a list searched in order is
/// faster than hashing each name.
#[derive(Default)]
struct Vars<'p>(Vec<(&'p str, Value)>);

impl<'p> Vars<'p> {
    fn get(&self, name: &str) -> Option<&Value> {
        self.0.iter().find_map(|(n, v)| (*n == name).then_some(v))
    }

    fn get_mut(&mut self, name: &str) -> Option<&mut Value> {
        self.0
            .iter_mut()
            .find_map(|(n, v)| (*n == name).then_some(v))
    }

    fn insert(&mut self, name: &'p str, value: Value) {
        match self.get_mut(name) {
            Some(slot) => *slot = value,
            None => self.0.push((name, value)),
        }
    }
}

/// The lists and records that already have the shape of an input of a
/// flow, so that a value given to flows again and again (a long list of
/// records passed down a recursive flow) is checked once, not at every
/// `run`.
///
/// An entry is the address of a shared payload and of the input's shape,
/// with a weak pointer to the payload. Values never change in place while
/// they are shared, and the weak pointer is enough to stop that: a change
/// to a list (`add`, `+`) moves or copies it to a new address first, so the
/// entry no longer matches it. The weak pointer also keeps the address from
/// being reused by another value while the entry exists.
#[derive(Default)]
struct Checked {
    entries: HashMap<(usize, usize), Held>,
    /// The number of entries at which dead ones are removed.
    limit: usize,
}

enum Held {
    List(Weak<Vec<Value>>),
    Record(Weak<BTreeMap<String, Value>>),
}

impl Held {
    fn alive(&self) -> bool {
        match self {
            Held::List(w) => w.strong_count() > 0,
            Held::Record(w) => w.strong_count() > 0,
        }
    }
}

impl Checked {
    fn key(v: &Value, schema: &Schema) -> Option<(usize, usize)> {
        let at = match v {
            Value::List(l) => Arc::as_ptr(l) as usize,
            Value::Record(r) => Arc::as_ptr(r) as usize,
            _ => return None,
        };
        Some((at, schema as *const Schema as usize))
    }

    /// Whether `v` was given `schema` before. `schema` must live as long as
    /// the runtime (the shapes in `Runtime::input_schemas` do).
    fn has(&self, v: &Value, schema: &Schema) -> bool {
        Checked::key(v, schema).is_some_and(|k| self.entries.contains_key(&k))
    }

    fn add(&mut self, v: &Value, schema: &Schema) {
        let Some(k) = Checked::key(v, schema) else {
            return;
        };
        let held = match v {
            Value::List(l) => Held::List(Arc::downgrade(l)),
            Value::Record(r) => Held::Record(Arc::downgrade(r)),
            _ => return,
        };
        if self.entries.len() >= self.limit {
            self.entries.retain(|_, h| h.alive());
            self.limit = (self.entries.len() * 2).max(1024);
        }
        self.entries.insert(k, held);
    }
}

/// A record or a choice with fields whose shape is being built, so that
/// where it is met again inside itself the shape points back to it.
enum Above {
    Record(Weak<Vec<FieldSchema>>),
    Variant(Weak<Vec<OptionSchema>>),
}

/// How deep flows may call each other (or themselves) before the run stops.
#[cfg(not(target_arch = "wasm32"))]
const MAX_DEPTH: usize = 1000;
/// In a browser, WebAssembly shares the JavaScript engine's stack (about
/// 1 MB in Chrome, enough for some 550 levels), and the host cannot make it
/// larger.
#[cfg(target_arch = "wasm32")]
const MAX_DEPTH: usize = 250;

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
    /// The shape of each input of each flow run so far, by the address of
    /// the flow.
    input_schemas: HashMap<usize, Arc<[Schema]>>,
    /// Lists and records already given the shape of an input; see
    /// [`Checked`].
    checked: Checked,
    /// Run the branches of `together` one after another, in written order,
    /// instead of at the same time. Same results; used where answers come
    /// from a queue in asking order (the playground), and always on wasm.
    pub in_order: bool,
    /// Keep what each question showed the AI in the trace ([`Asked`]), for
    /// trace files.
    pub record: bool,
}

impl<'p, 'a> Runtime<'p, 'a> {
    pub fn new(p: &'p Project, ai: &'a dyn Ai) -> Self {
        Runtime {
            p,
            ai,
            path: vec![],
            trace: vec![],
            depth: 0,
            input_schemas: HashMap::new(),
            checked: Checked::default(),
            in_order: false,
            record: false,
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
                    // The first declaration of each file, as `prom check`
                    // reads a name declared twice in one file.
                    .filter_map(|(i, x)| {
                        x.ast
                            .decls
                            .iter()
                            .find(|d| is_type(d, &n.name))
                            .map(|d| (i, d))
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
        self.schema_in(m, t, &mut vec![])
    }

    /// `node.ask`, the type of a record written out: the option `ask` when
    /// `node` is a choice with fields that has it.
    pub fn variant_kind(&self, m: usize, q: &QualName) -> Option<&'p str> {
        let (last, prefix) = q.parts.split_last()?;
        if prefix.is_empty() {
            return None;
        }
        let pq = QualName {
            parts: prefix.to_vec(),
            span: q.span,
        };
        match self.type_decl(m, &pq)? {
            (_, Decl::Choice(c)) if c.has_fields() => c
                .options
                .iter()
                .find(|o| o.name.name == last.name)
                .map(|o| o.name.name.as_str()),
            _ => None,
        }
    }

    /// The shape of a written type. `above` are the records being built
    /// around it: a record met again inside itself points back to the one
    /// above ([`Schema::Again`]) instead of being built again, forever.
    fn schema_in(&self, m: usize, t: &TypeRef, above: &mut Vec<(usize, Above)>) -> Schema {
        match t {
            TypeRef::YesNo(_) => Schema::Bool,
            TypeRef::List(i, _) => Schema::List(Box::new(self.schema_in(m, i, above))),
            TypeRef::Table(i, _) => Schema::Table(Box::new(self.schema_in(m, i, above))),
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
                    Some((dm, Decl::Record(r))) => {
                        let at = r as *const RecordDecl as usize;
                        if let Some((_, Above::Record(fields))) =
                            above.iter().find(|(a, _)| *a == at)
                        {
                            return Schema::Again {
                                name: r.name.name.clone(),
                                fields: fields.clone(),
                            };
                        }
                        let fields = Arc::new_cyclic(|me| {
                            above.push((at, Above::Record(me.clone())));
                            let fields = r
                                .fields
                                .iter()
                                .map(|f| FieldSchema {
                                    name: f.name.name.clone(),
                                    schema: self.schema_in(dm, &f.ty, above),
                                    optional: f.optional,
                                    desc: f.desc.clone(),
                                })
                                .collect();
                            above.pop();
                            fields
                        });
                        Schema::Record {
                            name: r.name.name.clone(),
                            fields,
                        }
                    }
                    Some((dm, Decl::Choice(c))) if c.has_fields() => {
                        let at = c as *const ChoiceDecl as usize;
                        if let Some((_, Above::Variant(options))) =
                            above.iter().find(|(a, _)| *a == at)
                        {
                            return Schema::AgainVariant {
                                name: c.name.name.clone(),
                                options: options.clone(),
                            };
                        }
                        let options = Arc::new_cyclic(|me| {
                            above.push((at, Above::Variant(me.clone())));
                            let options = c
                                .options
                                .iter()
                                .map(|o| OptionSchema {
                                    name: o.name.name.clone(),
                                    desc: o.desc.clone(),
                                    fields: o
                                        .fields
                                        .iter()
                                        .flatten()
                                        .map(|f| FieldSchema {
                                            name: f.name.name.clone(),
                                            schema: self.schema_in(dm, &f.ty, above),
                                            optional: f.optional,
                                            desc: f.desc.clone(),
                                        })
                                        .collect(),
                                })
                                .collect();
                            above.pop();
                            options
                        });
                        Schema::Variant {
                            name: c.name.name.clone(),
                            options,
                        }
                    }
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
        let text = read_text(p, &path)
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
        let inputs: Vec<Option<Value>> = flow
            .inputs
            .iter()
            .map(|i| inputs.get(&i.name.name).cloned())
            .collect();
        if self.depth > 0 || cfg!(target_arch = "wasm32") {
            // In WebAssembly there are no threads; the host sets the stack size.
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

    /// The shapes of the inputs of `flow`, in order.
    fn input_schemas(&mut self, m: usize, flow: &'p FlowDecl) -> Arc<[Schema]> {
        let key = flow as *const FlowDecl as usize;
        if let Some(s) = self.input_schemas.get(&key) {
            return s.clone();
        }
        let schemas: Arc<[Schema]> = flow
            .inputs
            .iter()
            .map(|i| self.input_schema(m, i))
            .collect();
        self.input_schemas.insert(key, schemas.clone());
        schemas
    }

    /// Runs `flow` with `inputs`, one for each input it declares, in order.
    fn run_flow(
        &mut self,
        m: usize,
        flow: &'p FlowDecl,
        inputs: Vec<Option<Value>>,
    ) -> Result<Value, Halt> {
        if self.depth >= MAX_DEPTH {
            return Err(Halt::Error(format!(
                "flows called each other more than {MAX_DEPTH} levels deep"
            )));
        }
        for (i, v) in flow.inputs.iter().zip(&inputs) {
            if v.is_none() {
                return Err(Halt::Error(format!(
                    "flow `{}` needs input `{}`",
                    flow.name.name, i.name.name
                )));
            }
        }
        // Give inputs their declared shape (e.g. choices read from JSON text).
        let schemas = self.input_schemas(m, flow);
        let mut vars = Vars(Vec::with_capacity(flow.inputs.len() + 8));
        for ((i, v), schema) in flow.inputs.iter().zip(inputs).zip(schemas.iter()) {
            let v = v.unwrap_or(Value::Missing);
            let v = if self.checked.has(&v, schema) {
                v
            } else {
                match schema.conform(&v) {
                    Ok(typed) => {
                        self.checked.add(&typed, schema);
                        typed
                    }
                    Err(e) => return Err(Halt::Error(format!("input `{}`: {e}", i.name.name))),
                }
            };
            vars.insert(&i.name.name, v);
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
                fr.vars.insert(&a.name.name, v);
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
                fr.vars.insert(&a.name.name, v);
            }
            Stmt::Set { name, value } => {
                if !self.set_add(fr, &name.name, value)? {
                    let v = self.eval(fr, value)?;
                    fr.vars.insert(&name.name, v);
                }
            }
            Stmt::Add { value, list, .. } => {
                let v = self.eval(fr, value)?;
                match fr.vars.get_mut(list.name.as_str()) {
                    // Copies the items first if another name shares them.
                    Some(Value::List(items)) => Arc::make_mut(items).push(v),
                    _ => return Err(Halt::Error(format!("`{}` is not a list", list.name))),
                }
            }
            Stmt::SetEntry {
                table, key, value, ..
            } => {
                let key = text_arg("set ...[...] to", self.eval(fr, key)?)?;
                let v = self.eval(fr, value)?;
                if matches!(v, Value::Missing) {
                    return Err(Halt::Error(format!(
                        "cannot keep `missing` in table `{}` (key \"{key}\"); use `remove` to take a key out",
                        table.name
                    )));
                }
                match fr.vars.get_mut(table.name.as_str()) {
                    // Copies the entries first if another name shares them.
                    Some(Value::Table(t)) => {
                        Arc::make_mut(t).insert(key.to_string(), v);
                    }
                    _ => return Err(Halt::Error(format!("`{}` is not a table", table.name))),
                }
            }
            Stmt::Remove { key, table, .. } => {
                let key = text_arg("remove ... from", self.eval(fr, key)?)?;
                match fr.vars.get_mut(table.name.as_str()) {
                    Some(Value::Table(t)) => {
                        // Nothing to copy when the key is not there.
                        if t.contains_key(key.as_str()) {
                            Arc::make_mut(t).remove(key.as_str());
                        }
                    }
                    _ => return Err(Halt::Error(format!("`{}` is not a table", table.name))),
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
                        if self.equals(fr, v, &subject)? {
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
                for item in items.iter() {
                    fr.loops.push((&var.name, item.clone()));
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
                    fr.loops.push((&var.name, Value::Int(n)));
                    let r = self.block(fr, body);
                    fr.loops.pop();
                    if let Next::Done(v) = r? {
                        return Ok(Next::Done(v));
                    }
                }
            }
            Stmt::RepeatWhile {
                cond, body, span, ..
            } => {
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

        #[cfg(not(target_arch = "wasm32"))]
        let started = Instant::now();
        let req = AskRequest {
            key: &key,
            prompt: &a.prompt,
            schema: &schema,
            documents,
            values,
            model,
            fallback,
            retries: Default::default(),
        };
        let answer = self.ai.ask(&req);
        if answer.is_err() && !self.record {
            return answer.map(|a| a.value);
        }
        let asked = self.record.then(|| {
            let full = crate::provider::request(&req);
            Asked {
                prompt: a.prompt.clone(),
                documents: req.documents.iter().map(|(n, _)| n.clone()).collect(),
                values: req.values.clone(),
                request: serde_json::json!({
                    "system": full["system"],
                    "input": full["input"],
                    "schema": full["schema"],
                }),
                retries: req.retries.take(),
            }
        });
        let tries = asked.as_ref().map_or(0, |a| a.retries.len() as u32);
        let (value, usage, attempts, failed) = match answer {
            Ok(a) => (a.value, a.usage, a.attempts, None),
            Err(h @ (Halt::Error(_) | Halt::NeedsAi(_))) => {
                (Value::Missing, None, tries + 1, Some(h))
            }
            Err(stop) => return Err(stop),
        };
        self.trace.push(TraceEntry {
            key: key.clone(),
            model: model.model.clone(),
            provider: model.provider.clone(),
            answer: value.clone(),
            asked,
            usage,
            attempts,
            #[cfg(not(target_arch = "wasm32"))]
            millis: started.elapsed().as_millis(),
            // No clock in WebAssembly without a host.
            #[cfg(target_arch = "wasm32")]
            millis: 0,
            error: failed.as_ref().map(|h| match h {
                Halt::Stop(e) | Halt::Error(e) | Halt::NeedsAi(e) => e.clone(),
            }),
            failed_block: false,
        });
        if let Some(h) = failed {
            return Err(h);
        }
        self.path.push(key);
        Ok(value)
    }

    /// Runs each branch of `together` on its own thread and waits for all.
    ///
    /// Branches read the values from before the block in place and each makes
    /// one new value; `prom check` makes sure no branch reads another's. The
    /// results, the path and the trace are merged in the order the branches
    /// are written, and when several fail, the first one written decides, so
    /// a run never depends on which branch happened to finish first. When
    /// one fails, the questions the others asked are still recorded (when
    /// [`Runtime::record`] is set), in written order, marked `failed_block`.
    #[cfg(not(target_arch = "wasm32"))]
    fn together(
        &mut self,
        fr: &mut Frame<'p, '_>,
        branches: &'p [Stmt],
        rest: &'p [Stmt],
    ) -> Result<(), Halt> {
        if self.in_order {
            return self.together_in_order(fr, branches, rest);
        }
        type Done<'p> = (
            Result<(&'p str, Value), Halt>,
            Vec<TraceEntry>,
            Vec<StepKey>,
        );
        let (p, ai, depth, record) = (self.p, self.ai, self.depth, self.record);
        let shared: &Frame = fr;
        let results: Vec<Done<'p>> = std::thread::scope(|scope| {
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
                            input_schemas: HashMap::new(),
                            checked: Checked::default(),
                            in_order: false,
                            record,
                        };
                        let mut own = Frame {
                            m: shared.m,
                            flow: shared.flow,
                            vars: Vars::default(),
                            loops: vec![],
                            outer: Some(shared),
                        };
                        let done = match s {
                            Stmt::Ask(a) => {
                                let fallback = has_fallback(&a.name.name, rest);
                                rt.ask(&mut own, a, fallback)
                                    .map(|v| (a.name.name.as_str(), v))
                            }
                            Stmt::Set { name, value } => {
                                rt.eval(&mut own, value).map(|v| (name.name.as_str(), v))
                            }
                            _ => Err(Halt::Error(
                                "each line inside `together` is an `ask` or a `set`".into(),
                            )),
                        };
                        (done, rt.trace, rt.path)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    let failed = |why: String| (Err(Halt::Error(why)), vec![], vec![]);
                    match h {
                        Ok(h) => h
                            .join()
                            .unwrap_or_else(|_| failed("a branch of `together` crashed".into())),
                        Err(e) => failed(format!("cannot start a branch: {e}")),
                    }
                })
                .collect()
        });
        if let Some(halt) = results.iter().find_map(|(r, ..)| r.as_ref().err().cloned()) {
            for (_, trace, _) in results.into_iter().filter(|_| self.record) {
                self.trace.extend(trace.into_iter().map(|mut t| {
                    t.failed_block = true;
                    t
                }));
            }
            return Err(halt);
        }
        for (r, trace, path) in results {
            if let Ok((name, value)) = r {
                fr.vars.insert(name, value);
            }
            self.trace.extend(trace);
            self.path.extend(path);
        }
        Ok(())
    }

    /// In WebAssembly there are no threads: the branches run one after the
    /// other, in the order they are written, with the same rules (each reads
    /// only the values from before the block; results are merged in written
    /// order; the first branch written that fails decides).
    #[cfg(target_arch = "wasm32")]
    fn together(
        &mut self,
        fr: &mut Frame<'p, '_>,
        branches: &'p [Stmt],
        rest: &'p [Stmt],
    ) -> Result<(), Halt> {
        self.together_in_order(fr, branches, rest)
    }

    fn together_in_order(
        &mut self,
        fr: &mut Frame<'p, '_>,
        branches: &'p [Stmt],
        rest: &'p [Stmt],
    ) -> Result<(), Halt> {
        let mut done = Vec::with_capacity(branches.len());
        let mark = self.trace.len();
        let failed = |rt: &mut Self, halt: Halt| {
            for t in &mut rt.trace[mark..] {
                t.failed_block = rt.record;
            }
            Err(halt)
        };
        {
            let shared: &Frame = fr;
            for s in branches {
                let mut own = Frame {
                    m: shared.m,
                    flow: shared.flow,
                    vars: Vars::default(),
                    loops: vec![],
                    outer: Some(shared),
                };
                let r = match s {
                    Stmt::Ask(a) => {
                        let fallback = has_fallback(&a.name.name, rest);
                        self.ask(&mut own, a, fallback)
                            .map(|v| (a.name.name.as_str(), v))
                    }
                    Stmt::Set { name, value } => {
                        self.eval(&mut own, value).map(|v| (name.name.as_str(), v))
                    }
                    _ => Err(Halt::Error(
                        "each line inside `together` is an `ask` or a `set`".into(),
                    )),
                };
                match r {
                    Ok(d) => done.push(d),
                    Err(halt) => return failed(self, halt),
                }
            }
        }
        for (name, value) in done {
            fr.vars.insert(name, value);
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
        let mut given = Vec::with_capacity(run.args.len());
        for (n, e) in &run.args {
            given.push((n.name.as_str(), self.eval(fr, e)?));
        }
        // Inputs not given explicitly are passed by name. When one is given
        // twice, the last one counts.
        let inputs = flow
            .inputs
            .iter()
            .map(|i| {
                let name = i.name.name.as_str();
                match given.iter().rposition(|(n, _)| *n == name) {
                    Some(k) => Some(std::mem::replace(&mut given[k].1, Value::Missing)),
                    None => fr.get(name).cloned(),
                }
            })
            .collect();
        // Only a running flow runs another, so this is never the outermost
        // run and needs no thread of its own.
        self.run_flow(tm, flow, inputs)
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
            ExprKind::Str(s) => Value::text(s.as_str()),
            ExprKind::Bool(b) => Value::Bool(*b),
            ExprKind::Missing => Value::Missing,
            // A name that is not a variable is an answer of a choice (`billing`).
            ExprKind::Var(n) => fr
                .get(n)
                .cloned()
                .unwrap_or_else(|| Value::Choice(n.as_str().into())),
            // `node.done`: an option of a choice with fields, written
            // without fields. Its first name is not a value here.
            ExprKind::Field(base, f) if root_name(base).is_some_and(|n| fr.get(n).is_none()) => {
                let q = e.as_qual();
                match q.as_ref().and_then(|q| self.variant_kind(fr.m, q)) {
                    Some(kind) => Value::record(BTreeMap::from([(
                        "kind".to_string(),
                        Value::Choice(kind.into()),
                    )])),
                    None => {
                        return Err(Halt::Error(format!(
                            "cannot read `.{}` of an answer",
                            f.name
                        )));
                    }
                }
            }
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
            // `table[k]` is the value of key `k`, or `missing`.
            ExprKind::Index(base, idx) => {
                let (base, i) = (self.eval(fr, base)?, self.eval(fr, idx)?);
                match &base {
                    Value::Table(t) => {
                        let key = text_arg("table[...]", i)?;
                        t.get(key.as_str()).cloned().unwrap_or(Value::Missing)
                    }
                    _ => item(&base, &i)?,
                }
            }
            ExprKind::NewTable(_) => Value::table(BTreeMap::new()),
            ExprKind::Has(table, key) => {
                let t = self.eval(fr, table)?;
                let key = text_arg("has", self.eval(fr, key)?)?;
                match t {
                    Value::Table(t) => Value::Bool(t.contains_key(key.as_str())),
                    other => {
                        return Err(Halt::Error(format!(
                            "`has` needs a table, got {}",
                            other.kind()
                        )));
                    }
                }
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
                if let [only] = items.as_slice()
                    && !matches!(only.kind, ExprKind::Str(_))
                {
                    match self.eval(fr, only)? {
                        Value::List(list) if !matches!(v, Value::List(_)) => {
                            found = list.contains(&v);
                        }
                        other => found = other == v,
                    }
                } else {
                    for it in items {
                        if self.equals(fr, it, &v)? {
                            found = true;
                            break;
                        }
                    }
                }
                Value::Bool(found != *negated)
            }
            ExprKind::List(items) => Value::list(
                items
                    .iter()
                    .map(|i| self.eval(fr, i))
                    .collect::<Result<_, _>>()?,
            ),
            ExprKind::Record { ty, fields } => {
                let mut out = BTreeMap::new();
                for (k, v) in fields {
                    out.insert(k.name.clone(), self.eval(fr, v)?);
                }
                // `node.ask { ... }`: a value of a choice with fields says
                // which option it is.
                if let Some(q) = ty
                    && q.parts.len() > 1
                    && let Some(kind) = self.variant_kind(fr.m, q)
                {
                    out.insert("kind".into(), Value::Choice(kind.into()));
                }
                Value::record(out)
            }
            ExprKind::Update(base, fields) => {
                let Value::Record(mut r) = self.eval(fr, base)? else {
                    return Err(Halt::Error("`with` needs a record".into()));
                };
                for (k, v) in fields {
                    let v = self.eval(fr, v)?;
                    // Copies the fields first if another name shares them.
                    Arc::make_mut(&mut r).insert(k.name.clone(), v);
                }
                Value::Record(r)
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
        if let (BinOp::Eq | BinOp::Ne, ExprKind::Str(s)) = (op, &r.kind) {
            let a = self.eval(fr, l)?;
            return Ok(Value::Bool(is_text(&a, s) == (op == BinOp::Eq)));
        }
        let (a, b) = (self.eval(fr, l)?, self.eval(fr, r)?);
        if op == BinOp::Add {
            return add(a, b);
        }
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
                Value::Text(s) => Ok(Value::Int(s.char_len() as i64)),
                Value::Table(t) => Ok(Value::Int(t.len() as i64)),
                other => Err(Halt::Error(format!(
                    "`count` needs a list, text or a table, got {}",
                    other.kind()
                ))),
            },
            // The keys in Unicode code point order (`BTreeMap` keeps them
            // sorted by their UTF-8 bytes, which is the same order).
            ("keys", [x]) => match self.eval(fr, x)? {
                Value::Table(t) => Ok(Value::list(
                    t.keys().map(|k| Value::text(k.as_str())).collect(),
                )),
                other => Err(Halt::Error(format!(
                    "`keys` needs a table, got {}",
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
                for it in items.iter() {
                    let v = match it {
                        Value::Record(r) => r.get(&field).cloned().unwrap_or(Value::Missing),
                        other => other.clone(),
                    };
                    total = arith(BinOp::Add, &total, &v)?;
                }
                Ok(total)
            }
            ("read_file", [path]) => {
                let path = text_arg(name, self.eval(fr, path)?)?;
                read_project_file(self.p, &path).map(Value::text)
            }
            ("first" | "last", [list]) => match self.eval(fr, list)? {
                Value::List(items) => {
                    let pick = if name == "first" {
                        items.first()
                    } else {
                        items.last()
                    };
                    let pick = pick.cloned();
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
                        Ok(Value::list(
                            items.iter().skip(skip).take(take).cloned().collect(),
                        ))
                    }
                    other => {
                        let (skip, take) = part_range(from, to);
                        let t = text_arg(name, other)?;
                        Ok(Value::Text(t.chars_range(skip, skip.saturating_add(take))))
                    }
                }
            }
            ("item", [list, i]) => {
                let (list, i) = (self.eval(fr, list)?, self.eval(fr, i)?);
                item(&list, &i)
            }
            // The default is worked out only when it is needed.
            ("value_or", [x, default]) => match self.eval(fr, x)? {
                Value::Missing => self.eval(fr, default),
                v => Ok(v),
            },
            ("sort", [list, rest @ ..]) => {
                let field = match rest {
                    [] => None,
                    [f] => match &f.kind {
                        ExprKind::Var(f) | ExprKind::Str(f) => Some(f.as_str()),
                        _ => return Err(Halt::Error("`sort` needs a field name".into())),
                    },
                    _ => return Err(Halt::Error("`sort` takes 1 or 2 values".into())),
                };
                let Value::List(items) = self.eval(fr, list)? else {
                    return Err(Halt::Error("`sort` needs a list".into()));
                };
                sort(&items, field).map(Value::list)
            }
            ("div" | "rem", [a, b]) => {
                let a = int_arg(name, self.eval(fr, a)?)?;
                let b = int_arg(name, self.eval(fr, b)?)?;
                div_rem(name, a, b)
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

    /// Whether `e` equals `v`, without making a value for a text written in
    /// the program (`c is "#"`, `when c is "("`, `is one of "a", "b"`).
    fn equals(&mut self, fr: &mut Frame<'p, '_>, e: &'p Expr, v: &Value) -> Result<bool, Halt> {
        Ok(match &e.kind {
            ExprKind::Str(s) => is_text(v, s),
            _ => self.eval(fr, e)? == *v,
        })
    }

    /// `set x to x + more`, where `x` is a variable of this flow: appends to
    /// the text or list of `x` in place when no other name shares it, instead
    /// of copying it. Gives `false` (and does nothing) for any other `set`.
    ///
    /// The result is the one `eval` gives: reading a variable cannot fail
    /// and does nothing else, so `more` can be read first.
    fn set_add(
        &mut self,
        fr: &mut Frame<'p, '_>,
        name: &'p str,
        value: &'p Expr,
    ) -> Result<bool, Halt> {
        let ExprKind::Binary(BinOp::Add, l, r) = &value.kind else {
            return Ok(false);
        };
        let own_variable = matches!(&l.kind, ExprKind::Var(n) if n == name)
            && !fr.loops.iter().any(|(n, _)| *n == name)
            && fr.vars.get(name).is_some();
        if !own_variable {
            return Ok(false);
        }
        let more = self.eval(fr, r)?;
        let Some(slot) = fr.vars.get_mut(name) else {
            return Err(Halt::Error(format!("`{name}` has no value")));
        };
        let current = std::mem::replace(slot, Value::Missing);
        *slot = add(current, more)?;
        Ok(true)
    }
}

/// Whether `v` is text (or an answer) spelled `s`, or a value of a choice
/// with fields whose option is `s`.
fn is_text(v: &Value, s: &str) -> bool {
    match v {
        Value::Text(t) | Value::Choice(t) => t.as_str() == s,
        Value::Record(r) => {
            matches!(r.get("kind"), Some(Value::Text(t) | Value::Choice(t)) if t.as_str() == s)
        }
        _ => false,
    }
}

/// The first name of `a.b.c`, for a value that is only a name and fields.
fn root_name(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Var(n) => Some(n),
        ExprKind::Field(base, _) => root_name(base),
        _ => None,
    }
}

/// `sort(list)` and `sort(list, field)`: ascending and stable. Text is
/// ordered by Unicode code point (the byte order of UTF-8), numbers by
/// value; every item must be one or the other.
fn sort(items: &[Value], field: Option<&str>) -> Result<Vec<Value>, Halt> {
    let key = |v: &Value| -> Result<Value, Halt> {
        let k = match (field, v) {
            (None, v) => v.clone(),
            (Some(f), Value::Record(r)) => r.get(f).cloned().unwrap_or(Value::Missing),
            (Some(_), other) => {
                return Err(Halt::Error(format!(
                    "`sort` with a field needs records, got {}",
                    other.kind()
                )));
            }
        };
        match k {
            Value::Text(_) | Value::Choice(_) | Value::Int(_) | Value::Num(_) => Ok(k),
            other => Err(Halt::Error(format!(
                "`sort` puts text or numbers in order, got {}",
                other.kind()
            ))),
        }
    };
    let mut keyed = Vec::with_capacity(items.len());
    for v in items {
        keyed.push((key(v)?, v.clone()));
    }
    let mut mixed = false;
    keyed.sort_by(|(a, _), (b, _)| match (a, b) {
        (Value::Text(x) | Value::Choice(x), Value::Text(y) | Value::Choice(y)) => {
            x.as_str().cmp(y.as_str())
        }
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (x, y) => match (x.as_f64(), y.as_f64()) {
            (Some(x), Some(y)) => x.total_cmp(&y),
            _ => {
                mixed = true;
                std::cmp::Ordering::Equal
            }
        },
    });
    if mixed {
        return Err(Halt::Error(
            "`sort` cannot put text and numbers in one order".into(),
        ));
    }
    Ok(keyed.into_iter().map(|(_, v)| v).collect())
}

/// `div(a, b)` and `rem(a, b)` on integers, rounding down: `div(-7, 2)` is
/// -4 and `rem(-7, 2)` is 1, so `a` is always `div(a, b) * b + rem(a, b)`.
fn div_rem(name: &str, a: i64, b: i64) -> Result<Value, Halt> {
    if b == 0 {
        return Err(Halt::Error(format!("`{name}`: division by zero")));
    }
    let (Some(q), Some(r)) = (a.checked_div(b), a.checked_rem(b)) else {
        return Err(Halt::Error("number too large".into()));
    };
    let (q, r) = if r != 0 && ((r < 0) != (b < 0)) {
        (q - 1, r + b)
    } else {
        (q, r)
    };
    Ok(Value::Int(if name == "div" { q } else { r }))
}

/// `a + b`: joins texts and lists, adds numbers. Appends in place when `a`
/// is the only name for its text or list.
fn add(a: Value, b: Value) -> Result<Value, Halt> {
    match (a, b) {
        (Value::Text(mut x), Value::Text(y)) => {
            x.push_str(&y);
            Ok(Value::Text(x))
        }
        (Value::List(mut x), Value::List(y)) => {
            // `make_mut` only copies when another name shares the items: a
            // list that is only held weakly (see `Checked`) is moved.
            match Arc::strong_count(&x) {
                1 => Arc::make_mut(&mut x).extend(y.iter().cloned()),
                _ => {
                    let mut items = Vec::with_capacity(x.len() + y.len());
                    items.extend(x.iter().cloned());
                    items.extend(y.iter().cloned());
                    x = Arc::new(items);
                }
            }
            Ok(Value::List(x))
        }
        (x, y) => arith(BinOp::Add, &x, &y),
    }
}

// ----- built-ins for text, lists and files (spec §5.10) -----

fn text_arg(name: &str, v: Value) -> Result<Text, Halt> {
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

fn text_list(items: Vec<Text>) -> Value {
    Value::list(items.into_iter().map(Value::Text).collect())
}

/// The `i`-th item of a list, counting from 1. Used by `item(list, i)` and
/// `list[i]`.
fn item(list: &Value, i: &Value) -> Result<Value, Halt> {
    let (Value::List(items), &Value::Int(i)) = (list, i) else {
        return Err(Halt::Error(
            "only lists have numbered items, and the number must be whole".into(),
        ));
    };
    let n = items.len();
    usize::try_from(i)
        .ok()
        .and_then(|i| i.checked_sub(1))
        .and_then(|i| items.get(i).cloned())
        .ok_or_else(|| {
            Halt::Error(format!(
                "no item number {i}: the list has {n} item(s), numbered from 1"
            ))
        })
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
        "length" => Value::Int(text(0)?.char_len() as i64),
        "characters" => {
            let t = text(0)?;
            text_list(t.pieces(t.char_indices().map(|(i, c)| &t[i..i + c.len_utf8()])))
        }
        "trim" => {
            let t = text(0)?;
            Value::Text(t.pieces([t.trim()]).remove(0))
        }
        "lower" => Value::text(text(0)?.to_lowercase()),
        "upper" => Value::text(text(0)?.to_uppercase()),
        // `str::lines` splits on `\n` and drops a `\r` before it.
        "lines" => {
            let t = text(0)?;
            text_list(t.pieces(t.lines()))
        }
        "starts_with" => Value::Bool(text(0)?.starts_with(text(1)?.as_str())),
        "ends_with" => Value::Bool(text(0)?.ends_with(text(1)?.as_str())),
        "contains" => Value::Bool(text(0)?.contains(text(1)?.as_str())),
        "split" => {
            let (t, sep) = (text(0)?, text(1)?);
            if sep.is_empty() {
                return Err(Halt::Error(
                    "`split` needs a separator that is not empty; use `characters(t)` to split into characters".into(),
                ));
            }
            text_list(t.pieces(t.split(sep.as_str())))
        }
        "join" => {
            let Value::List(items) = arg(0) else {
                return Err(Halt::Error("`join` needs a list of text".into()));
            };
            let parts = items
                .iter()
                .map(|v| text_arg(name, v.clone()))
                .collect::<Result<Vec<_>, _>>()?;
            let parts: Vec<&str> = parts.iter().map(Text::as_str).collect();
            Value::text(parts.join(&text(1)?))
        }
        "text_of" => match arg(0) {
            v @ (Value::Text(_)
            | Value::Choice(_)
            | Value::Int(_)
            | Value::Num(_)
            | Value::Bool(_)) => Value::text(v.to_string()),
            other => {
                return Err(Halt::Error(format!(
                    "`text_of` needs text, a number, yes/no or an answer, got {}",
                    other.kind()
                )));
            }
        },
        "number_of" => number_of(&text(0)?).unwrap_or(Value::Missing),
        // `number_of` gives an integer exactly for a whole number written
        // without a `.` that fits in 64 bits.
        "integer_of" => match number_of(&text(0)?) {
            Some(n @ Value::Int(_)) => n,
            _ => Value::Missing,
        },
        // The same Unicode tests the lexer uses for names (spec §5.10).
        "is_letter" => every_char(&text(0)?, char::is_alphabetic),
        "is_numeric" => every_char(&text(0)?, char::is_numeric),
        "is_mark" => every_char(&text(0)?, is_combining_mark),
        "normalize" => Value::text(text(0)?.nfc().collect::<String>()),
        "decompose" => Value::text(text(0)?.nfd().collect::<String>()),
        "character_of" => {
            let code = int_arg(name, arg(0))?;
            let ch = u32::try_from(code).ok().and_then(char::from_u32);
            match ch {
                Some(c) => Value::text(c.to_string()),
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
fn read_project_file(p: &Project, rel: &str) -> Result<String, Halt> {
    let root = p.root.as_path();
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
    // A project built in memory (see `project::from_memory`) has no folder.
    if p.in_memory {
        return read_text(p, &full).map_err(|_| refuse("no such file in the project"));
    }
    let (Ok(real_root), Ok(real)) = (root.canonicalize(), full.canonicalize()) else {
        return Err(refuse("no such file in the project"));
    };
    if !real.starts_with(&real_root) {
        return Err(refuse("the path leads outside the project"));
    }
    let bytes = std::fs::read(&real).map_err(|e| refuse(&format!("cannot read it: {e}")))?;
    String::from_utf8(bytes).map_err(|_| refuse("the file is not UTF-8 text"))
}

/// The text of a file of the project: from memory for a project built in
/// memory, otherwise from disk.
fn read_text(p: &Project, path: &Path) -> std::io::Result<String> {
    if p.in_memory {
        return match p.sources.find(path) {
            Some(id) => Ok(p.sources.get(id).text.clone()),
            None => Err(std::io::ErrorKind::NotFound.into()),
        };
    }
    std::fs::read_to_string(path)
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
