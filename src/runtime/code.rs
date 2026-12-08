//! A flow made ready to run: the syntax tree of its body with every name
//! looked up once, when the flow is first run, instead of at every line.
//!
//! - Each variable, input and loop item has a numbered slot in the frame
//!   (`Frame::slots`). A name is looked up as the running line sees it: the
//!   item of the innermost `for each` that has the name, else the variable
//!   of the flow. Each loop has its own slot, so a loop item hides a
//!   variable of the same name only inside the loop, and `set` always sets
//!   the variable.
//! - A name that is never a variable of the flow is an answer of a choice,
//!   made once.
//! - Text written in the program, the flows that `run` names and the
//!   built-in functions a call names are found once.
//!
//! Nothing here changes what a program does: errors are the same, at the
//! same moment, with the same message.

use super::{Runtime, has_fallback};
use crate::ast::*;
use crate::value::{Name, Schema, Value, name};
use std::collections::{BTreeMap, HashMap};

/// A slot of a frame.
pub(super) type Slot = usize;

/// A flow, ready to run.
pub(super) struct Code<'p> {
    pub m: usize,
    pub flow: &'p FlowDecl,
    /// How many slots its frame has.
    pub slots: usize,
    /// The slot of each input, in order.
    pub inputs: Vec<Slot>,
    /// The shape of each input, in order, and what a value that has it
    /// remembers (see [`Schema::shape_key`]).
    pub schemas: Vec<(Schema, Option<u64>)>,
    pub body: Vec<St<'p>>,
}

pub(super) enum St<'p> {
    Ask(AskCode<'p>),
    Set {
        slot: Slot,
        value: Ex<'p>,
    },
    /// `set x to x + more`, `x` a variable of the flow: appends in place
    /// when `x` has a value (see `Runtime::set_add`), otherwise `value`.
    SetAdd {
        slot: Slot,
        more: Ex<'p>,
        value: Ex<'p>,
    },
    /// `add value to list`; `slot` is `None` when no variable has the name.
    Add {
        value: Ex<'p>,
        slot: Option<Slot>,
        name: &'p str,
    },
    SetEntry {
        slot: Option<Slot>,
        name: &'p str,
        key: Ex<'p>,
        value: Ex<'p>,
    },
    Remove {
        key: Ex<'p>,
        slot: Option<Slot>,
        name: &'p str,
    },
    If {
        cond: Ex<'p>,
        then: Vec<St<'p>>,
        otherwise: Option<Vec<St<'p>>>,
    },
    When {
        subject: Ex<'p>,
        arms: Vec<(Vec<Ex<'p>>, Vec<St<'p>>)>,
        otherwise: Option<Vec<St<'p>>>,
    },
    ForEach {
        slot: Slot,
        iter: Ex<'p>,
        body: Vec<St<'p>>,
    },
    ForRange {
        slot: Slot,
        from: Ex<'p>,
        to: Ex<'p>,
        body: Vec<St<'p>>,
    },
    RepeatWhile {
        cond: Ex<'p>,
        body: Vec<St<'p>>,
        span: crate::span::Span,
    },
    Finish(Option<Ex<'p>>),
    Stop(Ex<'p>),
    HandOver(Box<RunCode<'p>>),
    Together(Vec<Branch<'p>>),
    Expr(Ex<'p>),
}

/// One line of `together`.
pub(super) enum Branch<'p> {
    Ask(AskCode<'p>),
    Set {
        slot: Slot,
        value: Ex<'p>,
    },
    /// Anything else, which `prom check` does not let through.
    Other,
}

pub(super) struct AskCode<'p> {
    pub ask: &'p AskStmt,
    /// Where the answer goes.
    pub slot: Slot,
    /// A `when` right after the question has `otherwise`.
    pub fallback: bool,
    /// The values the question is about, with their names: those after
    /// `about`, or else every input of the flow, read as the question sees
    /// them.
    pub about: About<'p>,
}

pub(super) enum About<'p> {
    Given(Vec<(String, Ex<'p>)>),
    Inputs(Vec<(&'p str, Option<Slot>)>),
}

pub(super) struct RunCode<'p> {
    /// The flow run, and its module; or why there is none.
    pub target: Result<(usize, &'p FlowDecl), String>,
    /// The values after `with`, in written order.
    pub args: Vec<Ex<'p>>,
    /// Where each input of the flow comes from.
    pub inputs: Vec<From>,
}

pub(super) enum From {
    /// The value after `with` with that number (the last one given for the
    /// input).
    Arg(usize),
    /// The value of the same name, if there is one.
    Name(Option<Slot>),
}

pub(super) enum Ex<'p> {
    /// A number, yes/no, `missing`, an answer of a choice, a table or list
    /// made once.
    Const(Value),
    /// Text written in the program (a [`Value::Text`]).
    Text(Value),
    /// A variable, an input or a loop item; when it has no value, the name
    /// is an answer of a choice: `label`.
    Var {
        slot: Slot,
        label: Value,
    },
    /// `base.name`. When `base` is a name and fields and the name has no
    /// value (`root` has none, or there is no slot), the whole is an option
    /// of a choice with fields written without fields: `unset`.
    Field {
        base: Box<Ex<'p>>,
        name: Name,
        root: Option<Slot>,
        unset: Result<Value, String>,
    },
    /// What a field of a name that is never a value gives (see `Field`).
    Unset(Result<Value, String>),
    Index(Box<Ex<'p>>, Box<Ex<'p>>),
    Has(Box<Ex<'p>>, Box<Ex<'p>>),
    Call(Call<'p>),
    Run(Box<RunCode<'p>>),
    Not(Box<Ex<'p>>),
    Neg(Box<Ex<'p>>),
    And(Box<Ex<'p>>, Box<Ex<'p>>),
    Or(Box<Ex<'p>>, Box<Ex<'p>>),
    /// `x is "text"` (`eq`) or `x is not "text"`.
    IsText {
        value: Box<Ex<'p>>,
        text: &'p str,
        eq: bool,
    },
    Binary(BinOp, Box<Ex<'p>>, Box<Ex<'p>>),
    /// `x is one of list`: one value after `one of`, not written text.
    OneOfValue {
        value: Box<Ex<'p>>,
        only: Box<Ex<'p>>,
        negated: bool,
    },
    OneOf {
        value: Box<Ex<'p>>,
        items: Vec<Ex<'p>>,
        negated: bool,
    },
    List(Vec<Ex<'p>>),
    /// `{ ... }`: the values of the fields, in written order, then the
    /// fields of the record in the order of their names, each from the
    /// value with that number (the last one written for the name) or
    /// `kind`.
    Record {
        values: Vec<Ex<'p>>,
        layout: Vec<(Name, Option<usize>)>,
        /// `node.ask { ... }`: the option it is.
        kind: Option<Value>,
    },
    Update(Box<Ex<'p>>, Vec<(Name, Ex<'p>)>),
    /// An error found when the flow was made ready, given when the value
    /// is worked out.
    Fail(String),
}

/// A call of a built-in function.
pub(super) enum Call<'p> {
    Count(Box<Ex<'p>>),
    Keys(Box<Ex<'p>>),
    Sum(Box<Ex<'p>>, &'p str),
    ReadFile(Box<Ex<'p>>),
    First(Box<Ex<'p>>),
    Last(Box<Ex<'p>>),
    Part(Box<[Ex<'p>; 3]>),
    Item(Box<Ex<'p>>, Box<Ex<'p>>),
    ValueOr(Box<Ex<'p>>, Box<Ex<'p>>),
    Sort(Box<Ex<'p>>, Option<&'p str>),
    Div(Box<Ex<'p>>, Box<Ex<'p>>),
    Rem(Box<Ex<'p>>, Box<Ex<'p>>),
    /// The built-ins that only look at their values: every value is
    /// worked out, then the function runs (an unknown one fails then).
    Plain(&'p str, TextFn, Vec<Ex<'p>>),
}

/// The built-ins that only look at their values (spec §5.10).
#[derive(Clone, Copy, Debug)]
pub(super) enum TextFn {
    Length,
    Characters,
    Trim,
    Lower,
    Upper,
    Lines,
    StartsWith,
    EndsWith,
    Contains,
    Split,
    Join,
    TextOf,
    NumberOf,
    IntegerOf,
    IsLetter,
    IsNumeric,
    IsMark,
    Normalize,
    Decompose,
    CharacterOf,
    Unknown,
}

impl TextFn {
    pub(super) fn of(name: &str) -> TextFn {
        match name {
            "length" => TextFn::Length,
            "characters" => TextFn::Characters,
            "trim" => TextFn::Trim,
            "lower" => TextFn::Lower,
            "upper" => TextFn::Upper,
            "lines" => TextFn::Lines,
            "starts_with" => TextFn::StartsWith,
            "ends_with" => TextFn::EndsWith,
            "contains" => TextFn::Contains,
            "split" => TextFn::Split,
            "join" => TextFn::Join,
            "text_of" => TextFn::TextOf,
            "number_of" => TextFn::NumberOf,
            "integer_of" => TextFn::IntegerOf,
            "is_letter" => TextFn::IsLetter,
            "is_numeric" => TextFn::IsNumeric,
            "is_mark" => TextFn::IsMark,
            "normalize" => TextFn::Normalize,
            "decompose" => TextFn::Decompose,
            "character_of" => TextFn::CharacterOf,
            _ => TextFn::Unknown,
        }
    }
}

/// Makes a flow ready to run.
struct Compiler<'r, 'p, 'a> {
    rt: &'r Runtime<'p, 'a>,
    m: usize,
    flow: &'p FlowDecl,
    /// The slot of each variable of the flow.
    vars: HashMap<&'p str, Slot>,
    /// The loop items around the line being made ready, innermost last.
    loops: Vec<(&'p str, Slot)>,
    slots: usize,
}

impl<'p, 'a> Runtime<'p, 'a> {
    /// Makes `flow`, of module `m`, ready to run.
    pub(super) fn compile(&self, m: usize, flow: &'p FlowDecl) -> Code<'p> {
        let mut c = Compiler {
            rt: self,
            m,
            flow,
            vars: HashMap::new(),
            loops: vec![],
            slots: 0,
        };
        let inputs = flow.inputs.iter().map(|i| c.var(&i.name.name)).collect();
        c.declare(&flow.body);
        let body = c.block(&flow.body);
        let schemas = flow
            .inputs
            .iter()
            .map(|i| {
                let s = self.input_schema_in(m, i, true);
                let key = s.shape_key();
                (s, key)
            })
            .collect();
        Code {
            m,
            flow,
            slots: c.slots,
            inputs,
            schemas,
            body,
        }
    }
}

impl<'p> Compiler<'_, 'p, '_> {
    /// The slot of variable `name`, new if it has none yet.
    fn var(&mut self, name: &'p str) -> Slot {
        if let Some(&s) = self.vars.get(name) {
            return s;
        }
        let s = self.slots;
        self.slots += 1;
        self.vars.insert(name, s);
        s
    }

    /// Gives a slot to every name a line of `stmts` sets.
    fn declare(&mut self, stmts: &'p [Stmt]) {
        for s in stmts {
            match s {
                Stmt::Ask(a) => {
                    self.var(&a.name.name);
                }
                Stmt::Set { name, .. } => {
                    self.var(&name.name);
                }
                Stmt::If {
                    then, otherwise, ..
                } => {
                    self.declare(then);
                    if let Some(b) = otherwise {
                        self.declare(b);
                    }
                }
                Stmt::When(g) => {
                    for arm in &g.arms {
                        self.declare(&arm.body);
                    }
                    if let Some(b) = &g.otherwise {
                        self.declare(b);
                    }
                }
                Stmt::ForEach { body, .. }
                | Stmt::ForRange { body, .. }
                | Stmt::RepeatWhile { body, .. } => self.declare(body),
                Stmt::Together { branches, .. } => self.declare(branches),
                Stmt::Add { .. }
                | Stmt::SetEntry { .. }
                | Stmt::Remove { .. }
                | Stmt::Finish { .. }
                | Stmt::Stop { .. }
                | Stmt::HandOver { .. }
                | Stmt::Expr(_) => {}
            }
        }
    }

    /// The slot `name` reads where the line being made ready runs: the
    /// innermost loop item of that name, else the variable.
    fn lookup(&self, name: &str) -> Option<Slot> {
        self.loops
            .iter()
            .rev()
            .find_map(|(n, s)| (*n == name).then_some(*s))
            .or_else(|| self.vars.get(name).copied())
    }

    /// The variable `name` (never a loop item), for `add`, `remove` and
    /// `set t[k]`.
    fn variable(&self, name: &str) -> Option<Slot> {
        self.vars.get(name).copied()
    }

    fn block(&mut self, stmts: &'p [Stmt]) -> Vec<St<'p>> {
        stmts
            .iter()
            .enumerate()
            .map(|(i, s)| self.stmt(s, &stmts[i + 1..]))
            .collect()
    }

    fn ask(&mut self, a: &'p AskStmt, rest: &'p [Stmt]) -> AskCode<'p> {
        let about = match &a.about {
            Some(list) => About::Given(
                list.iter()
                    .map(|e| {
                        let name = e
                            .as_path()
                            .and_then(|p| p.last().map(|s| s.to_string()))
                            .unwrap_or_else(|| "value".into());
                        (name, self.expr(e))
                    })
                    .collect(),
            ),
            None => About::Inputs(
                self.flow
                    .inputs
                    .iter()
                    .map(|i| (i.name.name.as_str(), self.lookup(&i.name.name)))
                    .collect(),
            ),
        };
        AskCode {
            ask: a,
            slot: self.var(&a.name.name),
            fallback: has_fallback(&a.name.name, rest),
            about,
        }
    }

    /// `rest` are the lines after `s` in its block.
    fn stmt(&mut self, s: &'p Stmt, rest: &'p [Stmt]) -> St<'p> {
        match s {
            Stmt::Ask(a) => St::Ask(self.ask(a, rest)),
            Stmt::Set { name, value } => {
                let slot = self.var(&name.name);
                if let ExprKind::Binary(BinOp::Add, l, r) = &value.kind
                    && matches!(&l.kind, ExprKind::Var(n) if *n == name.name)
                    && !self.loops.iter().any(|(n, _)| *n == name.name)
                {
                    return St::SetAdd {
                        slot,
                        more: self.expr(r),
                        value: self.expr(value),
                    };
                }
                St::Set {
                    slot,
                    value: self.expr(value),
                }
            }
            Stmt::Add { value, list, .. } => St::Add {
                value: self.expr(value),
                slot: self.variable(&list.name),
                name: &list.name,
            },
            Stmt::SetEntry {
                table, key, value, ..
            } => St::SetEntry {
                slot: self.variable(&table.name),
                name: &table.name,
                key: self.expr(key),
                value: self.expr(value),
            },
            Stmt::Remove { key, table, .. } => St::Remove {
                key: self.expr(key),
                slot: self.variable(&table.name),
                name: &table.name,
            },
            Stmt::If {
                cond,
                then,
                otherwise,
                ..
            } => St::If {
                cond: self.expr(cond),
                then: self.block(then),
                otherwise: otherwise.as_ref().map(|b| self.block(b)),
            },
            Stmt::When(g) => St::When {
                subject: self.expr(&g.subject),
                arms: g
                    .arms
                    .iter()
                    .map(|arm| {
                        let values = arm.values.iter().map(|v| self.expr(v)).collect();
                        (values, self.block(&arm.body))
                    })
                    .collect(),
                otherwise: g.otherwise.as_ref().map(|b| self.block(b)),
            },
            Stmt::ForEach {
                var, iter, body, ..
            } => {
                let iter = self.expr(iter);
                let (slot, body) = self.in_loop(&var.name, body);
                St::ForEach { slot, iter, body }
            }
            Stmt::ForRange {
                var,
                from,
                to,
                body,
                ..
            } => {
                let (from, to) = (self.expr(from), self.expr(to));
                let (slot, body) = self.in_loop(&var.name, body);
                St::ForRange {
                    slot,
                    from,
                    to,
                    body,
                }
            }
            Stmt::RepeatWhile {
                cond, body, span, ..
            } => St::RepeatWhile {
                cond: self.expr(cond),
                body: self.block(body),
                span: *span,
            },
            Stmt::Finish { value, .. } => St::Finish(value.as_ref().map(|e| self.expr(e))),
            Stmt::Stop { message, .. } => St::Stop(self.expr(message)),
            Stmt::HandOver { run, .. } => St::HandOver(Box::new(self.run(run))),
            Stmt::Together { branches, .. } => St::Together(
                branches
                    .iter()
                    .map(|b| match b {
                        Stmt::Ask(a) => Branch::Ask(self.ask(a, rest)),
                        Stmt::Set { name, value } => Branch::Set {
                            slot: self.var(&name.name),
                            value: self.expr(value),
                        },
                        _ => Branch::Other,
                    })
                    .collect(),
            ),
            Stmt::Expr(e) => St::Expr(self.expr(e)),
        }
    }

    /// The body of a loop whose item is `name`, and the item's slot.
    fn in_loop(&mut self, name: &'p str, body: &'p [Stmt]) -> (Slot, Vec<St<'p>>) {
        let slot = self.slots;
        self.slots += 1;
        self.loops.push((name, slot));
        let body = self.block(body);
        self.loops.pop();
        (slot, body)
    }

    fn run(&mut self, run: &'p Run) -> RunCode<'p> {
        let rt = self.rt;
        let target = match run.target.parts.as_slice() {
            [f] => rt.flow(self.m, &f.name).map(|f| (self.m, f)),
            [module, f] => rt
                .module(self.m, &module.name)
                .and_then(|t| rt.flow(t, &f.name).map(|f| (t, f))),
            _ => None,
        }
        .ok_or_else(|| format!("no flow `{}`", run.target.text()));
        let args = run.args.iter().map(|(_, e)| self.expr(e)).collect();
        let inputs = match &target {
            Ok((_, flow)) => flow
                .inputs
                .iter()
                .map(|i| {
                    let name = i.name.name.as_str();
                    // When an input is given twice, the last one counts.
                    match run.args.iter().rposition(|(n, _)| n.name == name) {
                        Some(k) => From::Arg(k),
                        None => From::Name(self.lookup(name)),
                    }
                })
                .collect(),
            Err(_) => vec![],
        };
        RunCode {
            target,
            args,
            inputs,
        }
    }

    fn boxed(&mut self, e: &'p Expr) -> Box<Ex<'p>> {
        Box::new(self.expr(e))
    }

    fn expr(&mut self, e: &'p Expr) -> Ex<'p> {
        match &e.kind {
            ExprKind::Int(n) => Ex::Const(Value::Int(*n)),
            ExprKind::Float(f) => Ex::Const(Value::Num(*f)),
            // Quoted text spelled like an answer, where a value of a choice
            // is wanted: that answer (core.md §4.2).
            ExprKind::Str(s) if self.rt.quoted_answer(e) => {
                Ex::Const(Value::Choice(s.as_str().into()))
            }
            ExprKind::Str(s) => Ex::Text(Value::text(s.as_str())),
            ExprKind::Bool(b) => Ex::Const(Value::Bool(*b)),
            ExprKind::Missing => Ex::Const(Value::Missing),
            // A name that is not a variable is an answer of a choice (`billing`).
            ExprKind::Var(n) => {
                let label = Value::Choice(n.as_str().into());
                match self.lookup(n) {
                    Some(slot) => Ex::Var { slot, label },
                    None => Ex::Const(label),
                }
            }
            ExprKind::Field(base, f) => match root_name(base) {
                Some(root) => {
                    // `node.done`: an option of a choice with fields,
                    // written without fields, when the first name is not a
                    // value.
                    let unset = match e.as_qual().and_then(|q| self.rt.variant_kind(self.m, &q)) {
                        Some(kind) => Ok(Value::record(BTreeMap::from([(
                            "kind".to_string(),
                            Value::Choice(kind.into()),
                        )]))),
                        None => Err(format!("cannot read `.{}` of an answer", f.name)),
                    };
                    match self.lookup(root) {
                        Some(slot) => Ex::Field {
                            base: self.boxed(base),
                            name: name(&f.name),
                            root: Some(slot),
                            unset,
                        },
                        None => Ex::Unset(unset),
                    }
                }
                None => Ex::Field {
                    base: self.boxed(base),
                    name: name(&f.name),
                    root: None,
                    unset: Ok(Value::Missing),
                },
            },
            ExprKind::Index(base, idx) => Ex::Index(self.boxed(base), self.boxed(idx)),
            ExprKind::NewTable(_) => Ex::Const(Value::table(BTreeMap::new())),
            ExprKind::Has(table, key) => Ex::Has(self.boxed(table), self.boxed(key)),
            ExprKind::Call(callee, args) => self.call(callee, args),
            ExprKind::Run(run) => Ex::Run(Box::new(self.run(run))),
            ExprKind::Unary(UnOp::Not, inner) => Ex::Not(self.boxed(inner)),
            ExprKind::Unary(UnOp::Neg, inner) => Ex::Neg(self.boxed(inner)),
            ExprKind::Binary(BinOp::And, l, r) => Ex::And(self.boxed(l), self.boxed(r)),
            ExprKind::Binary(BinOp::Or, l, r) => Ex::Or(self.boxed(l), self.boxed(r)),
            ExprKind::Binary(op @ (BinOp::Eq | BinOp::Ne), l, r)
                if matches!(r.kind, ExprKind::Str(_)) =>
            {
                let ExprKind::Str(s) = &r.kind else {
                    unreachable!()
                };
                Ex::IsText {
                    value: self.boxed(l),
                    text: s,
                    eq: *op == BinOp::Eq,
                }
            }
            ExprKind::Binary(op, l, r) => Ex::Binary(*op, self.boxed(l), self.boxed(r)),
            ExprKind::OneOf {
                value,
                items,
                negated,
            } => {
                let value = self.boxed(value);
                match items.as_slice() {
                    [only] if !matches!(only.kind, ExprKind::Str(_)) => Ex::OneOfValue {
                        value,
                        only: self.boxed(only),
                        negated: *negated,
                    },
                    _ => Ex::OneOf {
                        value,
                        items: items.iter().map(|i| self.expr(i)).collect(),
                        negated: *negated,
                    },
                }
            }
            ExprKind::List(items) => {
                let items: Vec<Ex> = items.iter().map(|i| self.expr(i)).collect();
                // A list of values written in the program is made once.
                let fixed: Option<Vec<Value>> = items
                    .iter()
                    .map(|i| match i {
                        Ex::Const(v) | Ex::Text(v) => Some(v.clone()),
                        _ => None,
                    })
                    .collect();
                match fixed {
                    Some(values) => Ex::Const(Value::list(values)),
                    None => Ex::List(items),
                }
            }
            ExprKind::Record { ty, fields } => {
                let values = fields.iter().map(|(_, v)| self.expr(v)).collect();
                // `node.ask { ... }`: a value of a choice with fields says
                // which option it is.
                let kind = ty
                    .as_ref()
                    .filter(|q| q.parts.len() > 1)
                    .and_then(|q| self.rt.variant_kind(self.m, q))
                    .map(|k| Value::Choice(k.into()));
                let mut layout: BTreeMap<&str, Option<usize>> = BTreeMap::new();
                for (i, (k, _)) in fields.iter().enumerate() {
                    layout.insert(&k.name, Some(i));
                }
                if kind.is_some() {
                    layout.insert("kind", None);
                }
                let layout = layout.into_iter().map(|(k, i)| (name(k), i)).collect();
                Ex::Record {
                    values,
                    layout,
                    kind,
                }
            }
            ExprKind::Update(base, fields) => Ex::Update(
                self.boxed(base),
                fields
                    .iter()
                    .map(|(k, v)| (name(&k.name), self.expr(v)))
                    .collect(),
            ),
        }
    }

    fn call(&mut self, callee: &'p Expr, args: &'p [Expr]) -> Ex<'p> {
        let name = match &callee.kind {
            ExprKind::Var(n) => n.as_str(),
            _ => return Ex::Fail("unknown function".into()),
        };
        let field = |f: &'p Expr| match &f.kind {
            ExprKind::Var(f) | ExprKind::Str(f) => Some(f.as_str()),
            _ => None,
        };
        let call = match (name, args) {
            ("count", [x]) => Call::Count(self.boxed(x)),
            ("keys", [x]) => Call::Keys(self.boxed(x)),
            ("sum", [list, f]) => match field(f) {
                Some(f) => Call::Sum(self.boxed(list), f),
                None => return Ex::Fail("`sum` needs a field name".into()),
            },
            ("read_file", [path]) => Call::ReadFile(self.boxed(path)),
            ("first", [list]) => Call::First(self.boxed(list)),
            ("last", [list]) => Call::Last(self.boxed(list)),
            ("part", [list, from, to]) => {
                Call::Part(Box::new([self.expr(list), self.expr(from), self.expr(to)]))
            }
            ("item", [list, i]) => Call::Item(self.boxed(list), self.boxed(i)),
            ("value_or", [x, default]) => Call::ValueOr(self.boxed(x), self.boxed(default)),
            ("sort", [list, rest @ ..]) => {
                let f = match rest {
                    [] => None,
                    [f] => match field(f) {
                        Some(f) => Some(f),
                        None => return Ex::Fail("`sort` needs a field name".into()),
                    },
                    _ => return Ex::Fail("`sort` takes 1 or 2 values".into()),
                };
                Call::Sort(self.boxed(list), f)
            }
            ("div", [a, b]) => Call::Div(self.boxed(a), self.boxed(b)),
            ("rem", [a, b]) => Call::Rem(self.boxed(a), self.boxed(b)),
            _ => Call::Plain(
                name,
                TextFn::of(name),
                args.iter().map(|a| self.expr(a)).collect(),
            ),
        };
        Ex::Call(call)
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
