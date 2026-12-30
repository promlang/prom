//! Lowering a flow's typed tree to TIR (spec/typed.md §2.7).
//!
//! The tree is the parser's; the types are the checker's
//! ([`crate::types::Types`]): the type of each expression, the join of
//! each variable, the reads that may find a variable without a value, and
//! each flow's signature. Lowering keeps the order values are worked out
//! in, as the dynamic IR did (removed after prom 0.17); each register's type is
//! the checker's, and where the type an operation gives and the type a
//! place holds differ, the conversion is explicit ([`L::coerce`]).

use super::super::{Runtime, says};
use super::*;
use crate::ast::*;
use crate::types::FlowTypes;
use std::collections::{BTreeMap, HashMap, HashSet};

// Why an operation is on `dyn` values, or a value crosses into or out of
// `dyn` (`Tir::reasons`).
const R_UNKNOWN: &str = "an operand of no known type (`dyn`)";
const R_UNSET: &str = "a variable read where it may have no value yet";
const R_ANSWER: &str = "an answer of no known choice";
const R_ASK_ABOUT: &str = "`ask`: the values asked about";
const R_ASK_ANSWER: &str = "`ask`: the answer";
const R_DYN_PLACE: &str = "a typed value kept where the type is `dyn`";
const R_DYN_VALUE: &str = "a `dyn` value kept where a type is known";
const R_MISMATCH: &str = "types the checker does not reconcile (a checked widening)";
/// A conversion that fails whatever the value: the flow runs with every
/// value `dyn` (`tvm::NEVER_FITS`).
pub(crate) const R_NEVER: &str = "a value that is never of the type the checker gives its place";
const R_FIELD: &str = "a field its record type does not declare";
const R_VARIANT: &str = "a field of a choice with fields that several options have";
const R_WITH: &str = "`with` making a record of another type";
const R_RECORD: &str = "a record of no known type";
const R_LIST: &str = "a list of no known type";
const R_OPS: &str = "an operator on values of types it does not take";
const R_BUILTIN: &str = "a built-in on values of types it does not take";
const R_STOP: &str = "`stop with` a value that is not text";
const R_INPUT: &str = "an input of a flow whose types may not hold, checked as it starts";
const R_STATEMENT: &str = "`add`, `set t[k]` or `remove` on a value of no known type";

/// Lowers `flow` (declaration `decl` of module `m`) to TIR. `dynamic`:
/// with every value `dyn`, whatever the checker's types (a flow whose
/// types may not hold, spec/typed.md §6.74): only where a variable may
/// have no value yet is read from the checker.
pub(super) fn lower<'p>(
    rt: &Runtime<'p, '_>,
    m: usize,
    decl: usize,
    flow: &'p FlowDecl,
    layouts: &Layouts,
    dynamic: bool,
) -> Tir {
    let types = rt.checked_types();
    let find = |t: Type| types.find(&t).expect("the scalar types are in every table");
    let basic = Basic {
        dyn_: find(Type::Dyn),
        int: find(Type::Integer),
        num: find(Type::Number),
        bool_: find(Type::YesNo),
        text: find(Type::Text),
        missing: find(Type::Missing),
        nothing: find(Type::Nothing),
    };
    let ft = types.flow(flow);
    let mut l = L {
        rt,
        m,
        flow,
        types,
        layouts,
        ft,
        dynamic,
        b: basic,
        regs: vec![],
        defs: vec![],
        vars: HashMap::new(),
        present: HashMap::new(),
        loops: vec![],
        known: vec![],
        blocks: vec![(vec![], None)],
        cur: 0,
        consts: vec![],
        texts: vec![],
        text_at: HashMap::new(),
        lists: vec![],
        records: vec![],
        calls: vec![],
        asks: vec![],
        switches: vec![],
        togethers: vec![],
        reasons: BTreeMap::new(),
        locks: vec![],
        group: None,
        changes: vec![],
    };
    // Text 0 is empty: `Narrow` without a message of its own.
    l.text("");
    let gives = l.gives();
    let mut inputs = vec![];
    for (k, i) in flow.inputs.iter().enumerate() {
        let ty = ft
            .and_then(|ft| ft.inputs.get(k))
            .filter(|_| !dynamic)
            .map_or(l.b.dyn_, |(_, t)| *t);
        let r = l.reg(ty, Role::Input, Some(&i.name.name));
        match dynamic {
            // Two inputs of one name: the last one is kept, as the inputs
            // are given in order.
            true => {
                l.vars.insert(&i.name.name, r);
            }
            false => {
                l.vars.entry(&i.name.name).or_insert(r);
            }
        }
        inputs.push(r);
    }
    if let Some(ft) = ft {
        for (name, &ty) in &ft.vars {
            if l.vars.contains_key(name.as_str()) {
                continue;
            }
            let ty = if dynamic { l.b.dyn_ } else { ty };
            let r = l.reg(ty, Role::Var, Some(name));
            l.vars.insert(name.as_str(), r);
        }
    }
    // Every value `dyn`: the values given are checked first, each as its
    // declaration says, in order (`vm_start`).
    if dynamic {
        let none = l.list(vec![]);
        for (k, &r) in inputs.iter().enumerate() {
            l.note(R_INPUT);
            l.emit(Inst::Dyn {
                op: DynOp::Input(k as u32),
                dst: r,
                args: none,
            });
        }
    }
    let mut flagged = HashSet::new();
    l.flags_needed(&flow.body, &mut flagged);
    let mut flagged: Vec<&'p str> = flagged.into_iter().collect();
    flagged.sort_unstable();
    for name in flagged {
        if l.vars.contains_key(name) {
            let r = l.reg(l.b.bool_, Role::Present, Some(name));
            l.present.insert(name, r);
        }
    }
    // The tasks started on lines of their own: one group, made first.
    if starts_tasks(&flow.body) {
        use crate::runtime::system::Op;
        let g = l.kernel_or_dyn(Op::Tasks.name(), KFn::System(Op::Tasks.code(false)), vec![]);
        l.group = Some(g);
    }
    l.block(&flow.body);
    if !l.ended() {
        match &flow.gives {
            None => {
                let r = l.konst(Konst::Nothing, l.b.nothing);
                let r = l.coerce(r, gives, Why::Value);
                l.wait_tasks();
                l.end(Term::Ret { src: r });
            }
            Some(_) => {
                let msg = l.text(&format!("flow `{}` ended without `finish`", flow.name.name));
                l.end(Term::Fail { msg });
            }
        }
    }
    l.finish(decl, inputs, gives)
}

#[derive(Clone, Copy)]
struct Basic {
    dyn_: TypeId,
    int: TypeId,
    num: TypeId,
    bool_: TypeId,
    text: TypeId,
    missing: TypeId,
    nothing: TypeId,
}

struct L<'r, 'p, 'a, 'l> {
    rt: &'r Runtime<'p, 'a>,
    m: usize,
    flow: &'p FlowDecl,
    types: &'p Types,
    layouts: &'l Layouts,
    ft: Option<&'p FlowTypes>,
    /// Every value `dyn` ([`lower`]).
    dynamic: bool,
    b: Basic,
    regs: Vec<RegInfo>,
    /// How many instructions write each register.
    defs: Vec<u32>,
    vars: HashMap<&'p str, Reg>,
    /// The presence flag of each variable that has one.
    present: HashMap<&'p str, Reg>,
    /// The loop items around, innermost last.
    loops: Vec<(&'p str, Reg)>,
    /// Variables holding a choice with fields whose option is known where
    /// the code being lowered runs (inside `when s is question:`, after
    /// `if s is question`), as the checker knows it (core.md §5.13).
    known: Vec<(Reg, u32)>,
    /// Each block: its instructions, and its end once it has one.
    blocks: Vec<(Vec<Inst>, Option<Term>)>,
    cur: BlockId,
    consts: Vec<Konst>,
    texts: Vec<Text>,
    text_at: HashMap<String, u32>,
    lists: Vec<Box<[Reg]>>,
    records: Vec<RecordInfo>,
    calls: Vec<CallInfo>,
    asks: Vec<AskInfo>,
    switches: Vec<SwitchInfo>,
    togethers: Vec<Box<[(Reg, BlockId)]>>,
    reasons: BTreeMap<&'static str, usize>,
    /// The paths of the `hold lock` blocks around, innermost last: their
    /// locks are let go before the flow finishes inside them (spec/
    /// system.md §8.4).
    locks: Vec<Reg>,
    /// The tasks the flow starts on lines of their own (spec/system.md
    /// §12.3), when it starts any: waited for before it finishes.
    group: Option<Reg>,
    /// The `change` blocks around, innermost last: the cell held, and the
    /// name that holds its value, put back before the flow finishes inside
    /// them (spec/system.md §12.5).
    changes: Vec<(Reg, Reg)>,
}

/// The lock a `hold lock on file p:` block takes (spec/system.md §8.4),
/// read as an `if` whose condition is the call `hold lock on file` (or
/// `hold lock on file, if free`) of the path: the operation and the path.
/// Whether `body` starts a task on a line of its own (spec/system.md
/// §12.3), at any depth.
fn starts_tasks(body: &[Stmt]) -> bool {
    let mut found = false;
    walk_stmts(
        body,
        &mut |s| {
            if let Stmt::Expr(e) = s
                && started(e).is_some()
            {
                found = true;
            }
        },
        &mut |_| {},
    );
    found
}

/// The `run` of `start run f with ...` (spec/system.md §12.3).
fn started(e: &Expr) -> Option<&Run> {
    match &e.kind {
        ExprKind::Call(f, args) => match (&f.kind, args.as_slice()) {
            (ExprKind::Var(n), [a]) if n == "start run" => match &a.kind {
                ExprKind::Run(r) => Some(r),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

fn lock_of(cond: &Expr) -> Option<(crate::runtime::system::Op, &Expr)> {
    use crate::runtime::system::Op;
    let ExprKind::Call(f, args) = &cond.kind else {
        return None;
    };
    let ExprKind::Var(name) = &f.kind else {
        return None;
    };
    match (Op::of_name(name)?, args.as_slice()) {
        (op @ (Op::Lock | Op::LockIfFree), [path]) => Some((op, path)),
        _ => None,
    }
}

/// `x.a.b` as its first name and the names of the fields.
fn path_of(e: &Expr) -> Option<(&str, Vec<&str>)> {
    match &e.kind {
        ExprKind::Var(n) => Some((n, vec![])),
        ExprKind::Field(base, f) => {
            let (root, mut names) = path_of(base)?;
            names.push(&f.name);
            Some((root, names))
        }
        _ => None,
    }
}

/// Calls `f` on `e` and every expression inside it.
fn walk_expr<'e>(e: &'e Expr, f: &mut impl FnMut(&'e Expr)) {
    f(e);
    match &e.kind {
        ExprKind::Field(b, _) | ExprKind::Unary(_, b) => walk_expr(b, f),
        ExprKind::Index(a, b) | ExprKind::Has(a, b) | ExprKind::Binary(_, a, b) => {
            walk_expr(a, f);
            walk_expr(b, f);
        }
        ExprKind::Call(c, args) => {
            walk_expr(c, f);
            args.iter().for_each(|a| walk_expr(a, f));
        }
        ExprKind::Run(r) => r.args.iter().for_each(|(_, a)| walk_expr(a, f)),
        ExprKind::OneOf { value, items, .. } => {
            walk_expr(value, f);
            items.iter().for_each(|i| walk_expr(i, f));
        }
        ExprKind::List(items) => items.iter().for_each(|i| walk_expr(i, f)),
        ExprKind::Record { fields, .. } => fields.iter().for_each(|(_, v)| walk_expr(v, f)),
        ExprKind::Update(b, fields) => {
            walk_expr(b, f);
            fields.iter().for_each(|(_, v)| walk_expr(v, f));
        }
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::Missing
        | ExprKind::Var(_)
        | ExprKind::NewTable(..) => {}
    }
}

/// Calls `stmt` on every statement of `stmts`, nested ones included, and
/// `expr` on every expression.
pub(crate) fn walk_stmts<'e>(
    stmts: &'e [Stmt],
    stmt: &mut impl FnMut(&'e Stmt),
    expr: &mut impl FnMut(&'e Expr),
) {
    for s in stmts {
        stmt(s);
        match s {
            Stmt::Ask(a) => a.about.iter().flatten().for_each(|e| walk_expr(e, expr)),
            Stmt::Set { value, .. } | Stmt::Add { value, .. } => walk_expr(value, expr),
            Stmt::SetEntry { key, value, .. } => {
                walk_expr(key, expr);
                walk_expr(value, expr);
            }
            Stmt::Remove { key, .. } => walk_expr(key, expr),
            Stmt::If {
                cond,
                then,
                otherwise,
                ..
            } => {
                walk_expr(cond, expr);
                walk_stmts(then, stmt, expr);
                walk_stmts(otherwise.as_deref().unwrap_or_default(), stmt, expr);
            }
            Stmt::When(g) => {
                walk_expr(&g.subject, expr);
                for arm in &g.arms {
                    arm.values.iter().for_each(|v| walk_expr(v, expr));
                    walk_stmts(&arm.body, stmt, expr);
                }
                walk_stmts(g.otherwise.as_deref().unwrap_or_default(), stmt, expr);
            }
            Stmt::ForEach { iter, body, .. } => {
                walk_expr(iter, expr);
                walk_stmts(body, stmt, expr);
            }
            Stmt::ForRange { from, to, body, .. } => {
                walk_expr(from, expr);
                walk_expr(to, expr);
                walk_stmts(body, stmt, expr);
            }
            Stmt::RepeatWhile { cond, body, .. } => {
                walk_expr(cond, expr);
                walk_stmts(body, stmt, expr);
            }
            Stmt::Finish { value, .. } => value.iter().for_each(|v| walk_expr(v, expr)),
            Stmt::Stop { message, .. } => walk_expr(message, expr),
            Stmt::HandOver { run, .. } => run.args.iter().for_each(|(_, a)| walk_expr(a, expr)),
            Stmt::Together { branches, .. } => walk_stmts(branches, stmt, expr),
            Stmt::Expr(e) => walk_expr(e, expr),
        }
    }
}

impl<'r, 'p, 'a, 'l> L<'r, 'p, 'a, 'l> {
    // ----- registers, blocks, tables -----

    fn reg(&mut self, ty: TypeId, role: Role, name: Option<&str>) -> Reg {
        self.regs.push(RegInfo {
            ty,
            at: 0,
            role,
            name: name.map(Into::into),
            own: Own::Bytes,
        });
        self.defs.push(0);
        (self.regs.len() - 1) as Reg
    }

    fn temp(&mut self, ty: TypeId) -> Reg {
        self.reg(ty, Role::Temp, None)
    }

    fn ty(&self, r: Reg) -> TypeId {
        self.regs[r as usize].ty
    }

    fn get(&self, t: TypeId) -> &'p Type {
        self.types.get(t)
    }

    fn tyof(&self, r: Reg) -> &'p Type {
        self.types.get(self.ty(r))
    }

    fn find(&self, t: Type) -> Option<TypeId> {
        self.types.find(&t)
    }

    fn text(&mut self, s: &str) -> u32 {
        if let Some(&k) = self.text_at.get(s) {
            return k;
        }
        self.texts.push(Text::from(s));
        let k = (self.texts.len() - 1) as u32;
        self.text_at.insert(s.to_string(), k);
        k
    }

    fn list(&mut self, regs: Vec<Reg>) -> u32 {
        self.lists.push(regs.into());
        (self.lists.len() - 1) as u32
    }

    fn note(&mut self, why: &'static str) {
        *self.reasons.entry(why).or_default() += 1;
    }

    fn new_block(&mut self) -> BlockId {
        self.blocks.push((vec![], None));
        (self.blocks.len() - 1) as BlockId
    }

    fn ended(&self) -> bool {
        self.blocks[self.cur as usize].1.is_some()
    }

    /// Code goes on in block `b`; the block before falls into it.
    fn place(&mut self, b: BlockId) {
        if !self.ended() {
            self.end(Term::Jmp(b));
        }
        self.cur = b;
    }

    /// Ends the block; code after it, if any, is in a block no jump
    /// reaches (left out at the end).
    fn end(&mut self, t: Term) {
        if self.ended() {
            self.cur = self.new_block();
        }
        self.blocks[self.cur as usize].1 = Some(t);
    }

    fn emit(&mut self, i: Inst) {
        if self.ended() {
            self.cur = self.new_block();
        }
        if let Some(d) = dst_of(&i) {
            self.defs[d as usize] += 1;
        }
        self.blocks[self.cur as usize].0.push(i);
    }

    fn konst(&mut self, k: Konst, ty: TypeId) -> Reg {
        let dst = self.temp(ty);
        self.konst_to(k, dst);
        dst
    }

    fn konst_to(&mut self, k: Konst, dst: Reg) {
        self.consts.push(k);
        let k = (self.consts.len() - 1) as u32;
        self.emit(Inst::Const { dst, k });
    }

    /// Fails with `msg` where the code runs; gives a register never set
    /// (the code after it is never reached).
    fn fail(&mut self, msg: &str, ty: TypeId) -> Reg {
        let msg = self.text(msg);
        self.end(Term::Fail { msg });
        self.temp(ty)
    }

    /// The register `name` reads: the innermost loop item of that name,
    /// else the variable or input.
    fn lookup(&self, name: &str) -> Option<Reg> {
        self.loops
            .iter()
            .rev()
            .find_map(|(n, r)| (*n == name).then_some(*r))
            .or_else(|| self.vars.get(name).copied())
    }

    fn is_item(&self, name: &str) -> bool {
        self.loops.iter().any(|(n, _)| *n == name)
    }

    // ----- conversions -----

    fn as_dyn(&mut self, r: Reg, why: &'static str) -> Reg {
        if self.ty(r) == self.b.dyn_ {
            return r;
        }
        // With every value `dyn` (§6.74): a literal just written to a
        // temporary is written as a `dyn` constant instead (the typed one
        // left unread, then taken out: `own::drop_unread_consts`).
        if self.dynamic
            && let Some(v) = self.just_written_const(r)
        {
            self.note(why);
            return self.konst(Konst::Dyn(v), self.b.dyn_);
        }
        let dst = self.temp(self.b.dyn_);
        self.note(why);
        self.emit(Inst::ToDyn { dst, src: r });
        dst
    }

    /// The `dyn` value of the whole number, yes/no or text the last
    /// instruction of the block wrote to temporary `r`, written once.
    fn just_written_const(&self, r: Reg) -> Option<Value> {
        let Some(&Inst::Const { dst, k }) = self.blocks[self.cur as usize].0.last() else {
            return None;
        };
        if dst != r || self.defs[r as usize] != 1 || self.regs[r as usize].role != Role::Temp {
            return None;
        }
        match (&self.consts[k as usize], self.get(self.ty(r))) {
            (Konst::Int(n), Type::Integer) => Some(Value::Int(*n)),
            (Konst::Bool(b), Type::YesNo) => Some(Value::Bool(*b)),
            (Konst::Text(t), Type::Text) => Some(Value::Text(t.clone())),
            _ => None,
        }
    }

    fn adopt_dyn(&mut self, r: Reg, ty: TypeId, w: Why, why: &'static str) -> Reg {
        if ty == self.b.dyn_ {
            return r;
        }
        let dst = self.temp(ty);
        self.note(why);
        self.emit(Inst::FromDyn {
            dst,
            src: r,
            why: w,
        });
        dst
    }

    fn convert(&mut self, r: Reg, ty: TypeId, how: Conv) -> Reg {
        let dst = self.temp(ty);
        self.emit(Inst::Convert {
            dst,
            src: r,
            how,
            mv: false,
        });
        dst
    }

    fn narrow(&mut self, r: Reg, why: u32) -> Reg {
        let Type::Optional(x) = self.tyof(r) else {
            return r;
        };
        let dst = self.temp(*x);
        self.emit(Inst::Narrow {
            dst,
            src: r,
            why,
            mv: false,
        });
        dst
    }

    /// `r` as a value of type `want`: the same register when it has the
    /// type, else a conversion (spec/typed.md §2.7).
    fn coerce(&mut self, r: Reg, want: TypeId, w: Why) -> Reg {
        let have = self.ty(r);
        if have == want {
            return r;
        }
        let (h, t) = (self.get(have), self.get(want));
        match (h, t) {
            (_, Type::Dyn) => return self.as_dyn(r, R_DYN_PLACE),
            (Type::Dyn, _) => return self.adopt_dyn(r, want, w, R_DYN_VALUE),
            (Type::Integer, Type::Number) => return self.convert(r, want, Conv::IntToNum),
            (Type::Missing, Type::Optional(_)) => return self.konst(Konst::Missing, want),
            (Type::Optional(_), _) if !matches!(t, Type::Optional(_) | Type::Missing) => {
                let n = self.narrow(r, 0);
                return self.coerce(n, want, w);
            }
            (_, Type::Optional(y)) if !matches!(h, Type::Optional(_) | Type::Missing) => {
                let inner = self.coerce(r, *y, w);
                if self.ty(inner) != *y {
                    // It went through `dyn`: still to be wrapped.
                    return self.coerce(inner, want, w);
                }
                return self.convert(inner, want, Conv::Some);
            }
            _ => {}
        }
        if widens(self.types, have, want) {
            return self.convert(r, want, Conv::Widen);
        }
        if self.types.never_widens(have, want) {
            // A value that cannot be of the type the checker gives the
            // place: the flow runs with every value `dyn`, which fails
            // where the value is next checked (spec/typed.md §6.9, §6.74).
            self.note(R_NEVER);
        }
        let d = self.as_dyn(r, R_MISMATCH);
        self.adopt_dyn(d, want, w, R_MISMATCH)
    }

    /// The checker's type of `e`, when it knows one.
    fn checked(&self, e: &Expr) -> Option<TypeId> {
        if self.dynamic {
            return None;
        }
        self.types.expr(e).filter(|&t| t != self.b.dyn_)
    }

    // ----- statements -----

    /// The names that need a presence flag: read where they may have no
    /// value, the list or table of an `add`, `set t[k]` or `remove` that
    /// may have none, given by name to a flow where they may have none.
    fn flags_needed(&self, stmts: &'p [Stmt], out: &mut HashSet<&'p str>) {
        let Some(ft) = self.ft else { return };
        let (mut targets, mut reads) = (vec![], vec![]);
        let (mut runs, mut handed): (Vec<&'p Run>, Vec<&'p Run>) = (vec![], vec![]);
        walk_stmts(
            stmts,
            &mut |s| match s {
                Stmt::Add { list: n, .. }
                | Stmt::SetEntry { table: n, .. }
                | Stmt::Remove { table: n, .. }
                    if ft.target_maybe_unset(s) =>
                {
                    targets.push(n.name.as_str());
                }
                Stmt::HandOver { run, .. } => handed.push(run),
                _ => {}
            },
            &mut |e| match &e.kind {
                ExprKind::Var(n) if ft.maybe_unset(e) => reads.push(n.as_str()),
                ExprKind::Run(r) => runs.push(r),
                _ => {}
            },
        );
        out.extend(targets);
        out.extend(reads);
        for run in runs.into_iter().chain(handed) {
            let Some((_, _, callee)) = self.target(run) else {
                continue;
            };
            for i in &callee.inputs {
                let name = &i.name.name;
                if !run.args.iter().any(|(n, _)| n.name == *name)
                    && !ft.surely_set_at(run, name)
                    && let Some((n, _)) = self.vars.get_key_value(name.as_str())
                {
                    out.insert(*n);
                }
            }
        }
    }

    fn block(&mut self, stmts: &'p [Stmt]) {
        for (i, s) in stmts.iter().enumerate() {
            self.stmt(s, &stmts[i + 1..]);
        }
    }

    /// The variable `name` has a value from here on.
    fn mark_set(&mut self, name: &str) {
        if let Some(&flag) = self.present.get(name) {
            self.konst_to(Konst::Bool(true), flag);
        }
    }

    /// `slot = r`: the instruction that made `r`, when it is the last one
    /// and `r` has no other, writes `slot` itself.
    fn store(&mut self, slot: Reg, r: Reg) {
        self.known.retain(|(k, _)| *k != slot);
        if r == slot {
            return;
        }
        let ty = self.ty(slot);
        let r = self.coerce(r, ty, Why::Value);
        let temp = self.regs[r as usize].role == Role::Temp && self.defs[r as usize] == 1;
        if temp && !self.ended() {
            let code = &mut self.blocks[self.cur as usize].0;
            if let Some(last) = code.last_mut()
                && let Some(d) = dst_mut(last)
                && *d == r
            {
                *d = slot;
                self.defs[r as usize] -= 1;
                self.defs[slot as usize] += 1;
                return;
            }
        }
        self.emit(Inst::Copy { dst: slot, src: r });
    }

    /// Fails with `msg` unless the variable `name` has a value (when it has
    /// a presence flag).
    fn need_set(&mut self, name: &str, msg: &str) {
        let Some(&flag) = self.present.get(name) else {
            return;
        };
        let (ok, no) = (self.new_block(), self.new_block());
        self.end(Term::Br {
            cond: flag,
            t: ok,
            f: no,
        });
        self.cur = no;
        let msg = self.text(msg);
        self.end(Term::Fail { msg });
        self.cur = ok;
    }

    fn stmt(&mut self, s: &'p Stmt, rest: &'p [Stmt]) {
        match s {
            Stmt::Ask(a) => {
                let answer = self.ask(a, rest);
                let slot = self.vars[a.name.name.as_str()];
                let ty = self.ty(slot);
                let r = self.adopt_dyn(answer, ty, Why::Answer, R_ASK_ANSWER);
                self.store(slot, r);
                self.mark_set(&a.name.name);
            }
            Stmt::Set { name, value } => {
                let slot = self.vars[name.name.as_str()];
                let ty = self.ty(slot);
                let r = self.expr_as(value, ty, Why::Value);
                self.store(slot, r);
                self.mark_set(&name.name);
            }
            Stmt::Add { value, list, .. } => {
                let msg = format!("`{}` is not a list", list.name);
                let Some(&slot) = self.vars.get(list.name.as_str()) else {
                    self.expr(value);
                    self.fail(&msg, self.b.dyn_);
                    return;
                };
                match self.tyof(slot) {
                    Type::List(item) => {
                        let v = self.expr_as(value, *item, Why::Value);
                        self.need_set(&list.name, &msg);
                        self.emit(Inst::Push {
                            list: slot,
                            val: v,
                            once: false,
                        });
                    }
                    // `add b to buf` on bytes (spec/system.md §5.1): `set
                    // buf to buf + b`, appended in place when `buf` is
                    // held once (`KFn::BytesConcat` handed `buf`).
                    Type::Bytes => {
                        let ty = self.ty(slot);
                        let v = self.expr_as(value, ty, Why::Value);
                        self.need_set(&list.name, &msg);
                        let r = self.kernel(KFn::BytesConcat, vec![slot, v], ty);
                        self.store(slot, r);
                    }
                    _ => {
                        let v = self.expr(value);
                        let v = self.as_dyn(v, R_STATEMENT);
                        self.need_set(&list.name, &msg);
                        let name = self.text(&list.name);
                        self.dyn_in_place(slot, DynOp::Push(name), vec![v]);
                    }
                }
            }
            Stmt::SetEntry {
                table, key, value, ..
            } => {
                let msg = format!("`{}` is not a table", table.name);
                let k = self.expr(key);
                let what = self.text("set ...[...] to");
                let slot = self.vars.get(table.name.as_str()).copied();
                match slot.map(|s| (s, self.tyof(s))) {
                    Some((slot, &Type::Table(item, keys))) => {
                        let k = self.coerce(k, self.key_type(keys), Why::Need(what));
                        // An optional value is kept as it is: `missing` is
                        // refused by `TableSet`, with today's message.
                        let v = if self.literal(value) {
                            self.expr_as(value, item, Why::Value)
                        } else {
                            self.expr_raw(value)
                        };
                        let v = match self.tyof(v) {
                            Type::Optional(x) if *x == item => v,
                            _ => self.coerce(v, item, Why::Value),
                        };
                        self.need_set(&table.name, &msg);
                        let name = self.text(&table.name);
                        self.emit(Inst::TableSet {
                            table: slot,
                            key: k,
                            val: v,
                            name,
                            once: false,
                        });
                    }
                    other => {
                        let k = self.as_dyn(k, R_STATEMENT);
                        let v = self.expr(value);
                        let v = self.as_dyn(v, R_STATEMENT);
                        let Some((slot, _)) = other else {
                            self.fail(&msg, self.b.dyn_);
                            return;
                        };
                        self.need_set(&table.name, &msg);
                        let name = self.text(&table.name);
                        self.dyn_in_place(slot, DynOp::SetEntry(name), vec![k, v]);
                    }
                }
            }
            Stmt::Remove { key, table, .. } => {
                let msg = format!("`{}` is not a table", table.name);
                let k = self.expr(key);
                let slot = self.vars.get(table.name.as_str()).copied();
                match slot.map(|s| (s, self.tyof(s))) {
                    Some((slot, &Type::Table(_, keys))) => {
                        let what = self.text("remove ... from");
                        let k = self.coerce(k, self.key_type(keys), Why::Need(what));
                        self.need_set(&table.name, &msg);
                        self.emit(Inst::TableRemove {
                            table: slot,
                            key: k,
                            once: false,
                        });
                    }
                    other => {
                        let k = self.as_dyn(k, R_STATEMENT);
                        let Some((slot, _)) = other else {
                            self.fail(&msg, self.b.dyn_);
                            return;
                        };
                        self.need_set(&table.name, &msg);
                        let name = self.text(&table.name);
                        self.dyn_in_place(slot, DynOp::Remove(name), vec![k]);
                    }
                }
            }
            Stmt::If {
                cond,
                then,
                otherwise: None,
                ..
            } if lock_of(cond).is_some() => self.hold_lock(cond, then),
            Stmt::If {
                cond,
                then,
                otherwise,
                ..
            } => {
                let (t, f, end) = (self.new_block(), self.new_block(), self.new_block());
                self.cond(cond, t, f);
                self.cur = t;
                let mark = self.known.len();
                let tests = self.option_tests(cond);
                self.known.extend(tests);
                self.block(then);
                self.known.truncate(mark);
                self.place(end);
                self.cur = f;
                if let Some(b) = otherwise {
                    self.block(b);
                }
                self.place(end);
            }
            Stmt::When(g) => self.when(g),
            Stmt::ForEach {
                var, iter, body, ..
            } => {
                self.forget_set_in(body);
                if let ExprKind::Call(callee, args) = &iter.kind
                    && let ExprKind::Var(f) = &callee.kind
                    && f == "change"
                    && let [cell] = args.as_slice()
                {
                    self.change(var, cell, body);
                } else if self.types.handle(iter) == Some(crate::types::Handle::Channel) {
                    let c = self.expr(iter);
                    self.for_each_received(var, c, iter.span, body);
                } else if self.types.handle(iter) == Some(crate::types::Handle::Listener) {
                    let l = self.expr(iter);
                    self.for_each_accepted(var, l, body);
                } else if let ExprKind::Call(callee, args) = &iter.kind
                    && let ExprKind::Var(f) = &callee.kind
                    && matches!(f.as_str(), "characters" | "character codes of")
                    && let [t] = args.as_slice()
                {
                    // `for each c in characters(t)` (or `character codes of
                    // t`): the characters of the text one at a time,
                    // without their list.
                    let codes = f.as_str() != "characters";
                    let r = self.expr(t);
                    if let Type::Text = self.tyof(r) {
                        self.for_each_character(var, r, body, codes);
                    } else {
                        let k = if codes {
                            KFn::CharacterCodes
                        } else {
                            KFn::Characters
                        };
                        let r = self.kernel_or_dyn(f.as_str(), k, vec![r]);
                        self.for_each_item(var, r, body);
                    }
                } else {
                    let r = self.expr(iter);
                    if let Type::Bytes = self.tyof(r) {
                        self.for_each_byte(var, r, body);
                    } else {
                        self.for_each_item(var, r, body);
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
                self.forget_set_in(body);
                let a = self.expr(from);
                let what = self.text("for each ... from");
                let a = self.need(a, self.b.int, what);
                let cur = self.temp(self.b.int);
                self.emit(Inst::Copy { dst: cur, src: a });
                let z = self.expr(to);
                let what = self.text("for each ... to");
                let end = self.need(z, self.b.int, what);
                let end = self.snapshot(end);
                let item = self.reg(self.b.int, Role::Item, Some(&var.name));
                let one = self.konst(Konst::Int(1), self.b.int);
                self.reserve_for(&var.name, body, cur, end);
                let (head, round, latch, next, exit) = (
                    self.new_block(),
                    self.new_block(),
                    self.new_block(),
                    self.new_block(),
                    self.new_block(),
                );
                self.place(head);
                let more = self.temp(self.b.bool_);
                self.emit(Inst::ICmp {
                    op: CmpOp::Le,
                    exact: true,
                    dst: more,
                    a: cur,
                    b: end,
                });
                self.end(Term::Br {
                    cond: more,
                    t: round,
                    f: exit,
                });
                self.cur = round;
                self.emit(Inst::Copy {
                    dst: item,
                    src: cur,
                });
                self.loops.push((&var.name, item));
                self.block(body);
                self.loops.pop();
                // The last number may be the largest integer: no `+ 1` past it.
                self.place(latch);
                let last = self.temp(self.b.bool_);
                self.emit(Inst::ICmp {
                    op: CmpOp::Eq,
                    exact: true,
                    dst: last,
                    a: cur,
                    b: end,
                });
                self.end(Term::Br {
                    cond: last,
                    t: exit,
                    f: next,
                });
                self.cur = next;
                self.emit(Inst::Int {
                    op: IntOp::Step,
                    dst: cur,
                    a: cur,
                    b: one,
                });
                self.place(head);
                self.cur = exit;
            }
            Stmt::RepeatWhile {
                cond, body, span, ..
            } => {
                self.forget_set_in(body);
                let p = self.rt.p;
                let limit = p.config.max_repeat;
                let file = p.sources.get(span.file);
                let (line, _) = file.line_col(span.start as usize);
                let msg = self.text(&format!(
                    "the `repeat while` loop on line {line} of {} ran {limit} times and was stopped; \
                     check that its condition becomes `no`, or raise `max_repeat` under `[run]` in prom.toml",
                    file.path.display()
                ));
                let counter = self.konst(Konst::Int(0), self.b.int);
                let (head, round, exit) = (self.new_block(), self.new_block(), self.new_block());
                self.place(head);
                self.cond(cond, round, exit);
                self.cur = round;
                self.emit(Inst::Tick { counter, msg });
                self.block(body);
                self.place(head);
                self.cur = exit;
            }
            Stmt::Finish { value, .. } => {
                let gives = self.gives();
                let r = match value {
                    Some(e) => self.expr_as(e, gives, Why::Value),
                    None => {
                        let r = match self.get(gives) {
                            Type::Nothing => self.konst(Konst::Nothing, gives),
                            _ => self.konst(Konst::Missing, self.b.missing),
                        };
                        self.coerce(r, gives, Why::Value)
                    }
                };
                self.changes_done();
                self.let_locks_go();
                self.wait_tasks();
                self.end(Term::Ret { src: r });
            }
            Stmt::Stop { message, .. } => {
                let r = self.expr(message);
                let r = match self.tyof(r) {
                    Type::Text | Type::Dyn => r,
                    _ => self.as_dyn(r, R_STOP),
                };
                self.end(Term::Stop { src: r });
            }
            Stmt::HandOver { run, .. } => {
                let r = self.run(run);
                let gives = self.gives();
                let r = self.coerce(r, gives, Why::Value);
                self.changes_done();
                self.let_locks_go();
                self.wait_tasks();
                self.end(Term::Ret { src: r });
            }
            Stmt::Together { branches, .. } => self.together(branches, rest),
            Stmt::Expr(e) => match (started(e), self.group) {
                (Some(run), Some(g)) => {
                    self.start_run(run, Some(g));
                }
                _ => {
                    self.expr(e);
                }
            },
        }
    }

    /// The options known after `e` is yes: `s is question`, and each such
    /// test before an `and`.
    fn option_tests(&self, e: &Expr) -> Vec<(Reg, u32)> {
        match &e.kind {
            ExprKind::Binary(BinOp::And, l, r) => {
                let mut out = self.option_tests(l);
                out.extend(self.option_tests(r));
                out
            }
            ExprKind::Binary(BinOp::Eq, l, r) => self.option_test(l, r).into_iter().collect(),
            _ => vec![],
        }
    }

    /// `s is question`: the variable `s` (a choice with fields) and the
    /// option.
    fn option_test(&self, subject: &Expr, value: &Expr) -> Option<(Reg, u32)> {
        let ExprKind::Var(n) = &subject.kind else {
            return None;
        };
        if self.ft.is_some_and(|ft| ft.maybe_unset(subject)) {
            return None;
        }
        let r = self.lookup(n)?;
        let text = self.written_text(value)?;
        let Kind::Variant(v) = &self.layouts.get(self.ty(r)).kind else {
            return None;
        };
        let k = v.options.iter().position(|o| o.name.as_str() == text)?;
        Some((r, k as u32))
    }

    /// `for each var in r`: over the items of list `r` (or of `r`, a
    /// `dyn`, made a list).
    fn for_each_item(&mut self, var: &'p crate::ast::Ident, r: Reg, body: &'p [Stmt]) {
        let list = match self.tyof(r) {
            Type::List(_) => r,
            _ => {
                let d = self.as_dyn(r, R_UNKNOWN);
                let what = self.text("for each");
                let ty = self.find(Type::List(self.b.dyn_)).expect("list of dyn");
                self.adopt_dyn(d, ty, Why::Need(what), R_UNKNOWN)
            }
        };
        // The list as it is now: the body may set the variable.
        let list = self.snapshot(list);
        let Type::List(item) = self.tyof(list) else {
            unreachable!("a list")
        };
        let item = self.reg(*item, Role::Item, Some(&var.name));
        let n = self.temp(self.b.int);
        self.emit(Inst::Len { dst: n, src: list });
        let at = self.konst(Konst::Int(0), self.b.int);
        let one = self.konst(Konst::Int(1), self.b.int);
        self.reserve_for(&var.name, body, one, n);
        let (head, round, exit) = (self.new_block(), self.new_block(), self.new_block());
        self.place(head);
        let more = self.temp(self.b.bool_);
        self.emit(Inst::ICmp {
            op: CmpOp::Lt,
            exact: true,
            dst: more,
            a: at,
            b: n,
        });
        self.end(Term::Br {
            cond: more,
            t: round,
            f: exit,
        });
        self.cur = round;
        self.emit(Inst::ItemAt {
            dst: item,
            list,
            at,
        });
        self.emit(Inst::Int {
            op: IntOp::Step,
            dst: at,
            a: at,
            b: one,
        });
        self.loops.push((&var.name, item));
        self.block(body);
        self.loops.pop();
        self.place(head);
        self.cur = exit;
    }

    /// `for each var in characters(t)`, `t` a text: each character as
    /// `part(t, k, k)` gives it, `k` from 1 to its length, so that the list
    /// of them is never made (spec/typed.md §6.21). The same characters, in
    /// the same order, as the items of that list.
    /// With `codes`, the item is the number of each character (`for each
    /// code in character codes of t`, spec/system.md §3), from that
    /// character.
    fn for_each_character(
        &mut self,
        var: &'p crate::ast::Ident,
        t: Reg,
        body: &'p [Stmt],
        codes: bool,
    ) {
        // The text as it is now: the body may set the variable.
        let t = self.snapshot(t);
        let item = match codes {
            false => self.reg(self.b.text, Role::Item, Some(&var.name)),
            true => self.reg(self.b.int, Role::Item, Some(&var.name)),
        };
        let c = match codes {
            false => item,
            true => self.temp(self.b.text),
        };
        let n = self.temp(self.b.int);
        self.emit(Inst::Len { dst: n, src: t });
        let at = self.konst(Konst::Int(0), self.b.int);
        let one = self.konst(Konst::Int(1), self.b.int);
        self.reserve_for(&var.name, body, one, n);
        let (head, round, exit) = (self.new_block(), self.new_block(), self.new_block());
        self.place(head);
        let more = self.temp(self.b.bool_);
        self.emit(Inst::ICmp {
            op: CmpOp::Lt,
            exact: true,
            dst: more,
            a: at,
            b: n,
        });
        self.end(Term::Br {
            cond: more,
            t: round,
            f: exit,
        });
        self.cur = round;
        self.emit(Inst::Int {
            op: IntOp::Step,
            dst: at,
            a: at,
            b: one,
        });
        let args = self.list(vec![t, at, at]);
        self.emit(Inst::Kernel {
            f: KFn::PartText,
            dst: c,
            args,
        });
        if codes {
            let args = self.list(vec![c]);
            self.emit(Inst::Kernel {
                f: KFn::CharacterCode,
                dst: item,
                args,
            });
        }
        self.loops.push((&var.name, item));
        self.block(body);
        self.loops.pop();
        self.place(head);
        self.cur = exit;
    }

    /// `for each n in b`, `b` bytes (spec/system.md §5.3): each byte as an
    /// integer, as `byte k of b` gives it, `k` from 1 to their count.
    fn for_each_byte(&mut self, var: &'p crate::ast::Ident, b: Reg, body: &'p [Stmt]) {
        // The bytes as they are now: the body may set the variable.
        let b = self.snapshot(b);
        let item = self.reg(self.b.int, Role::Item, Some(&var.name));
        let n = self.temp(self.b.int);
        self.emit(Inst::Len { dst: n, src: b });
        let at = self.konst(Konst::Int(0), self.b.int);
        let one = self.konst(Konst::Int(1), self.b.int);
        self.reserve_for(&var.name, body, one, n);
        let (head, round, exit) = (self.new_block(), self.new_block(), self.new_block());
        self.place(head);
        let more = self.temp(self.b.bool_);
        self.emit(Inst::ICmp {
            op: CmpOp::Lt,
            exact: true,
            dst: more,
            a: at,
            b: n,
        });
        self.end(Term::Br {
            cond: more,
            t: round,
            f: exit,
        });
        self.cur = round;
        self.emit(Inst::Int {
            op: IntOp::Step,
            dst: at,
            a: at,
            b: one,
        });
        let args = self.list(vec![b, at]);
        self.emit(Inst::Kernel {
            f: KFn::ByteAt,
            dst: item,
            args,
        });
        self.loops.push((&var.name, item));
        self.block(body);
        self.loops.pop();
        self.place(head);
        self.cur = exit;
    }

    /// Before a loop from `lo` to `hi` (integers) whose item is `item`:
    /// room ([`Inst::Reserve`]) in each list the loop's `body` adds to on
    /// every round (an `add` at the body's own level, not under an `if`,
    /// `when` or another loop; as many items a round as it has such
    /// `add`s), so that a list made by a loop is not grown
    /// item by item (spec/typed.md §6.26). Only a list variable that has a
    /// value before the loop: never set in the body, with no presence flag
    /// (the checker found it set at each `add`, so before the loop too).
    fn reserve_for(&mut self, item: &str, body: &'p [Stmt], lo: Reg, hi: Reg) {
        // Each list, and how many items a round adds to it.
        let mut lists: Vec<(&'p str, u32)> = vec![];
        for s in body {
            if let Stmt::Add { list, .. } = s {
                match lists.iter_mut().find(|(n, _)| *n == list.name.as_str()) {
                    Some((_, k)) => *k += 1,
                    None => lists.push((list.name.as_str(), 1)),
                }
            }
        }
        if lists.is_empty() {
            return;
        }
        let mut set: Vec<&'p str> = vec![];
        walk_stmts(
            body,
            &mut |s| match s {
                Stmt::Set { name, .. } => set.push(name.name.as_str()),
                Stmt::Ask(a) => set.push(a.name.name.as_str()),
                _ => {}
            },
            &mut |_| {},
        );
        for (name, times) in lists {
            if name == item
                || set.contains(&name)
                || self.is_item(name)
                || self.present.contains_key(name)
            {
                continue;
            }
            let Some(&slot) = self.vars.get(name) else {
                continue;
            };
            if let Type::List(_) = self.tyof(slot) {
                self.emit(Inst::Reserve {
                    list: slot,
                    lo,
                    hi,
                    times,
                });
            }
        }
    }

    /// Forgets the options known of variables `stmts` set (a loop: its
    /// body may run again after them).
    fn forget_set_in(&mut self, stmts: &'p [Stmt]) {
        let mut set = vec![];
        walk_stmts(
            stmts,
            &mut |s| {
                if let Stmt::Set { name, .. } = s {
                    set.push(name.name.as_str());
                }
            },
            &mut |_| {},
        );
        for n in set {
            if let Some(&r) = self.vars.get(n) {
                self.known.retain(|(k, _)| *k != r);
            }
        }
    }

    /// Whether `e` is written out in a way whose type comes from where
    /// it goes (`[]`, `missing`, a record, a number, `table of ...`).
    fn literal(&self, e: &Expr) -> bool {
        matches!(
            e.kind,
            ExprKind::List(_)
                | ExprKind::Missing
                | ExprKind::Record { .. }
                | ExprKind::Int(_)
                | ExprKind::NewTable(..)
        )
    }

    /// `r`, or a copy of it when it is a variable or loop item (which code
    /// after may set while the value is still needed).
    fn snapshot(&mut self, r: Reg) -> Reg {
        if matches!(self.regs[r as usize].role, Role::Temp | Role::Input) {
            return r;
        }
        let dst = self.temp(self.ty(r));
        self.emit(Inst::Copy { dst, src: r });
        dst
    }

    fn gives(&self) -> TypeId {
        self.ft
            .and_then(|ft| ft.gives)
            .filter(|_| !self.dynamic)
            .unwrap_or(self.b.dyn_)
    }

    /// The type of the keys of a table keyed by `keys`.
    fn key_type(&self, keys: Keys) -> TypeId {
        match keys {
            Keys::Text => self.b.text,
            Keys::Integer => self.b.int,
        }
    }

    /// `r` as a value of type `ty` that a statement or built-in checks
    /// first, with today's message (`NeedInt`, `NeedText`).
    fn need(&mut self, r: Reg, ty: TypeId, what: u32) -> Reg {
        self.coerce(r, ty, Why::Need(what))
    }

    /// An operation on `dyn` values that changes the variable `slot` in
    /// place (`add`, `set t[k]`, `remove`).
    fn dyn_in_place(&mut self, slot: Reg, op: DynOp, args: Vec<Reg>) {
        if self.ty(slot) == self.b.dyn_ {
            let args = self.list(args);
            self.note(R_STATEMENT);
            self.emit(Inst::Dyn {
                op,
                dst: slot,
                args,
            });
            return;
        }
        // A variable of another type: through `dyn` and back.
        let d = self.as_dyn(slot, R_STATEMENT);
        let out = self.temp(self.b.dyn_);
        self.emit(Inst::Copy { dst: out, src: d });
        let args = self.list(args);
        self.note(R_STATEMENT);
        self.emit(Inst::Dyn { op, dst: out, args });
        let ty = self.ty(slot);
        let back = self.adopt_dyn(out, ty, Why::Value, R_STATEMENT);
        self.emit(Inst::Copy {
            dst: slot,
            src: back,
        });
    }

    fn ask(&mut self, a: &'p AskStmt, rest: &'p [Stmt]) -> Reg {
        let (about, given) = match &a.about {
            Some(list) => {
                let mut about = vec![];
                for e in list {
                    let name = e
                        .as_path()
                        .and_then(|p| p.last().map(|s| s.to_string()))
                        .unwrap_or_else(|| "value".into());
                    let r = self.expr(e);
                    let r = self.as_dyn(r, R_ASK_ABOUT);
                    about.push((name, r));
                }
                (about, true)
            }
            None => {
                let mut about = vec![];
                for i in &self.flow.inputs {
                    // A loop item hides the input of its name, as it did on
                    // the dynamic engines.
                    let name = i.name.name.as_str();
                    let r = self.lookup(name).unwrap_or(self.vars[name]);
                    let r = self.as_dyn(r, R_ASK_ABOUT);
                    about.push((i.name.name.clone(), r));
                }
                (about, false)
            }
        };
        let with = a
            .with
            .iter()
            .map(|q| AskDoc {
                name: q.text(),
                path: self.rt.document_path(self.m, &name_parts(q)),
            })
            .collect();
        let answer_ty = type_name(&a.answer);
        self.asks.push(AskInfo {
            name: a.name.name.clone(),
            prompt: a.prompt.clone(),
            answer: self.rt.schema(self.m, &answer_ty),
            answer_ty,
            using: a.using.as_ref().map(|u| u.name.clone()),
            with,
            fallback: has_fallback(&a.name.name, rest),
            about: about.into(),
            given,
        });
        let dst = self.temp(self.b.dyn_);
        self.emit(Inst::Ask {
            dst,
            ask: (self.asks.len() - 1) as u32,
        });
        dst
    }

    fn together(&mut self, branches: &'p [Stmt], rest: &'p [Stmt]) {
        let mut list = vec![];
        let mut names = vec![];
        let t = self.togethers.len() as u32;
        self.togethers.push(Box::new([]));
        self.emit(Inst::Together { t });
        let after = self.cur;
        for b in branches {
            let block = self.new_block();
            self.cur = block;
            match b {
                Stmt::Ask(a) => {
                    let slot = self.vars[a.name.name.as_str()];
                    let answer = self.ask(a, rest);
                    let ty = self.ty(slot);
                    let r = self.adopt_dyn(answer, ty, Why::Answer, R_ASK_ANSWER);
                    self.end(Term::Yield { src: r });
                    list.push((slot, block));
                    names.push(a.name.name.as_str());
                }
                Stmt::Set { name, value } => {
                    let slot = self.vars[name.name.as_str()];
                    let ty = self.ty(slot);
                    let r = self.expr_as(value, ty, Why::Value);
                    self.end(Term::Yield { src: r });
                    list.push((slot, block));
                    names.push(name.name.as_str());
                }
                _ => {
                    let msg = self.text("each line inside `together` is an `ask` or a `set`");
                    self.end(Term::Fail { msg });
                    // No value: a register no one reads stands in.
                    let r = self.temp(self.b.dyn_);
                    list.push((r, block));
                }
            }
        }
        self.togethers[t as usize] = list.into();
        self.cur = after;
        for n in names {
            self.mark_set(n);
        }
    }

    fn when(&mut self, g: &'p WhenGroup) {
        let s = self.expr(&g.subject);
        let arms: Vec<BlockId> = g.arms.iter().map(|_| self.new_block()).collect();
        let (other, end) = (self.new_block(), self.new_block());
        let texts: Option<Vec<Vec<String>>> = g
            .arms
            .iter()
            .map(|arm| arm.values.iter().map(|v| self.written_text(v)).collect())
            .collect();
        match texts {
            Some(texts) => {
                let mut cases = vec![];
                for (texts, &arm) in texts.into_iter().zip(&arms) {
                    for t in texts {
                        cases.push((t, arm));
                    }
                }
                self.switch(s, cases, other);
            }
            None => {
                for (arm, &block) in g.arms.iter().zip(&arms) {
                    for v in &arm.values {
                        let next = self.new_block();
                        self.equals(v, s, block, next);
                        self.cur = next;
                    }
                }
                self.end(Term::Jmp(other));
            }
        }
        for (arm, &block) in g.arms.iter().zip(&arms) {
            self.cur = block;
            let mark = self.known.len();
            if let [only] = arm.values.as_slice()
                && let Some(test) = self.option_test(&g.subject, only)
            {
                self.known.push(test);
            }
            self.block(&arm.body);
            self.known.truncate(mark);
            self.place(end);
        }
        self.cur = other;
        match &g.otherwise {
            Some(b) => self.block(b),
            // What the failure shows is given it as a copy, so that the
            // subject is only read where it matches (an item of a list
            // walked is then borrowed, not counted once more and dropped
            // on every turn): the copy is made on this way out alone.
            None => {
                let shown = self.temp(self.ty(s));
                self.emit(Inst::Copy { dst: shown, src: s });
                self.end(Term::NoMatch { src: shown })
            }
        }
        self.place(end);
    }

    /// The text `e` stands for when it is text written in the program or an
    /// answer (a name that is not a value).
    fn written_text(&self, e: &Expr) -> Option<String> {
        match &e.kind {
            ExprKind::Str(s) => Some(s.clone()),
            ExprKind::Var(n) if self.lookup(n).is_none() => Some(n.clone()),
            _ => None,
        }
    }

    /// Jumps to the block of the text `s` is (the first written wins), else
    /// to `default`.
    fn switch(&mut self, s: Reg, cases: Vec<(String, BlockId)>, default: BlockId) {
        let s = match self.tyof(s) {
            Type::Optional(_) => {
                // `missing` matches no text.
                let (there, _) = (self.new_block(), ());
                let m = self.temp(self.b.bool_);
                self.emit(Inst::IsMissing { dst: m, src: s });
                self.end(Term::Br {
                    cond: m,
                    t: default,
                    f: there,
                });
                self.cur = there;
                self.narrow(s, 0)
            }
            Type::Text | Type::Choice { .. } | Type::Outcome(_) | Type::Dyn => s,
            _ => self.as_dyn(s, R_UNKNOWN),
        };
        let options = self.types.options(self.ty(s));
        let mut seen = HashSet::new();
        let mut out = vec![];
        for (t, b) in cases {
            if !seen.insert(t.clone()) {
                continue;
            }
            let case = match options.and_then(|o| o.iter().position(|x| *x == t)) {
                Some(k) => Case::Option(k as u32),
                None => Case::Text(Text::from(t.as_str())),
            };
            out.push((case, b));
        }
        if self.ty(s) == self.b.dyn_ {
            self.note(R_UNKNOWN);
        }
        self.switches.push(SwitchInfo {
            cases: out.into(),
            default,
        });
        let table = (self.switches.len() - 1) as u32;
        self.end(Term::Switch { src: s, table });
    }

    /// Jumps to `t` when the value of `e` equals `s`, to `f` otherwise.
    /// Text written in the program matches text, an answer or a choice
    /// with fields with that spelling.
    fn equals(&mut self, e: &'p Expr, s: Reg, t: BlockId, f: BlockId) {
        if let Some(text) = self.written_text(e) {
            let c = self.is_text(s, &text);
            self.end(Term::Br { cond: c, t, f });
            return;
        }
        let v = self.expr(e);
        let c = self.eq_value(v, s, false);
        self.end(Term::Br { cond: c, t, f });
    }

    // ----- conditions -----

    /// Jumps to `t` when `e` is yes, to `f` when it is no.
    fn cond(&mut self, e: &'p Expr, t: BlockId, f: BlockId) {
        match &e.kind {
            ExprKind::Unary(UnOp::Not, inner) => self.cond(inner, f, t),
            ExprKind::Binary(BinOp::And, l, r) => {
                let mid = self.new_block();
                self.cond(l, mid, f);
                self.cur = mid;
                let mark = self.known.len();
                let tests = self.option_tests(l);
                self.known.extend(tests);
                self.cond(r, t, f);
                self.known.truncate(mark);
            }
            ExprKind::Binary(BinOp::Or, l, r) => {
                let mid = self.new_block();
                self.cond(l, t, mid);
                self.cur = mid;
                self.cond(r, t, f);
            }
            ExprKind::OneOf {
                value,
                items,
                negated,
            } => {
                let (t, f) = if *negated { (f, t) } else { (t, f) };
                match items.as_slice() {
                    [only] if self.written_text(only).is_none() => {
                        let (a, b) = (self.expr(value), self.expr(only));
                        let c = self.is_in(a, b);
                        self.end(Term::Br { cond: c, t, f });
                    }
                    _ => {
                        let v = self.expr(value);
                        let texts: Option<Vec<String>> =
                            items.iter().map(|i| self.written_text(i)).collect();
                        if let Some(texts) = texts {
                            let cases = texts.into_iter().map(|s| (s, t)).collect();
                            self.switch(v, cases, f);
                            return;
                        }
                        for it in items {
                            let next = self.new_block();
                            self.equals(it, v, t, next);
                            self.cur = next;
                        }
                        self.end(Term::Jmp(f));
                    }
                }
            }
            _ => {
                let r = self.expr(e);
                let c = self.truth(r);
                self.end(Term::Br { cond: c, t, f });
            }
        }
    }

    /// `hold lock on file p:` and its block (spec/system.md §8.4), read as
    /// an `if` whose condition is the lock taken: yes once it is held, or,
    /// with `, if free`, no when another process holds it, and the block is
    /// skipped. The lock is let go where the block ends, and before a
    /// `finish` or `hand over` inside it; a stop or a failure ends the run,
    /// which lets every lock go.
    fn hold_lock(&mut self, cond: &'p Expr, then: &'p [Stmt]) {
        use crate::runtime::system::Op;
        let Some((op, path)) = lock_of(cond) else {
            return;
        };
        let r = self.expr(path);
        let held = self.kernel_or_dyn(op.name(), KFn::System(op.code(false)), vec![r]);
        let held = self.truth(held);
        let (t, end) = (self.new_block(), self.new_block());
        self.end(Term::Br {
            cond: held,
            t,
            f: end,
        });
        self.cur = t;
        self.locks.push(r);
        self.block(then);
        self.locks.pop();
        if !self.ended() {
            let name = Op::Unlock.name();
            self.kernel_or_dyn(name, KFn::System(Op::Unlock.code(false)), vec![r]);
        }
        self.place(end);
    }

    /// Lets go the locks of the `hold lock` blocks around, innermost first.
    fn let_locks_go(&mut self) {
        use crate::runtime::system::Op;
        for r in self.locks.clone().into_iter().rev() {
            let name = Op::Unlock.name();
            self.kernel_or_dyn(name, KFn::System(Op::Unlock.code(false)), vec![r]);
        }
    }

    /// `r` as yes/no for a condition.
    fn truth(&mut self, r: Reg) -> Reg {
        self.coerce(r, self.b.bool_, Why::Condition)
    }

    /// Yes or no, worked out as a condition.
    fn via_cond(&mut self, e: &'p Expr) -> Reg {
        let (t, f, end) = (self.new_block(), self.new_block(), self.new_block());
        self.cond(e, t, f);
        let dst = self.temp(self.b.bool_);
        self.cur = t;
        self.konst_to(Konst::Bool(true), dst);
        self.place(end);
        self.cur = f;
        self.konst_to(Konst::Bool(false), dst);
        self.place(end);
        dst
    }

    /// Whether `a` is the text or answer `s` (yes/no).
    fn is_text(&mut self, a: Reg, s: &str) -> Reg {
        let dst = self.temp(self.b.bool_);
        match self.tyof(a) {
            Type::Text => {
                let c = self.konst(Konst::Text(Text::constant(s)), self.b.text);
                self.emit(Inst::Eq {
                    dst,
                    a,
                    b: c,
                    ne: false,
                });
            }
            Type::Choice { .. } | Type::Outcome(_)
                if self
                    .types
                    .options(self.ty(a))
                    .is_some_and(|o| o.iter().any(|o| o == s)) =>
            {
                let options = self.types.options(self.ty(a)).unwrap_or_default();
                let option = options.iter().position(|o| o == s).unwrap_or(0) as u32;
                self.emit(Inst::IsOption {
                    dst,
                    src: a,
                    option,
                });
            }
            Type::Optional(_) => {
                // `missing` is no text.
                let (there, gone, end) = (self.new_block(), self.new_block(), self.new_block());
                let m = self.temp(self.b.bool_);
                self.emit(Inst::IsMissing { dst: m, src: a });
                self.end(Term::Br {
                    cond: m,
                    t: gone,
                    f: there,
                });
                self.cur = gone;
                self.konst_to(Konst::Bool(false), dst);
                self.place(end);
                self.cur = there;
                let n = self.narrow(a, 0);
                let c = self.is_text(n, s);
                self.emit(Inst::Copy { dst, src: c });
                self.place(end);
            }
            _ => {
                // An answer outside the list, or a value of no known type.
                let d = self.as_dyn(a, R_UNKNOWN);
                let text = self.text(s);
                let args = self.list(vec![d]);
                self.note(R_UNKNOWN);
                self.emit(Inst::Dyn {
                    op: DynOp::IsText(text),
                    dst,
                    args,
                });
            }
        }
        dst
    }

    /// `a is one of b`, `b` one value: an item of a list, or equal.
    fn is_in(&mut self, a: Reg, b: Reg) -> Reg {
        if let Type::List(item) = self.tyof(b) {
            let item = *item;
            let a2 = match self.ty(a) {
                t if t == item => Some(a),
                t if widens(self.types, t, item) && item != self.b.dyn_ => {
                    Some(self.coerce(a, item, Why::Value))
                }
                _ => None,
            };
            if let Some(a) = a2 {
                let dst = self.temp(self.b.bool_);
                let args = self.list(vec![b, a]);
                self.emit(Inst::Kernel {
                    f: KFn::ListHas,
                    dst,
                    args,
                });
                return dst;
            }
        }
        let (a, b) = (self.as_dyn(a, R_UNKNOWN), self.as_dyn(b, R_UNKNOWN));
        self.dyn_op(DynOp::In, vec![a, b], self.b.bool_, R_UNKNOWN)
    }

    /// `a is b` (or `is not`), yes/no.
    fn eq_value(&mut self, a: Reg, b: Reg, ne: bool) -> Reg {
        let (ta, tb) = (self.ty(a), self.ty(b));
        let numeric = |t: &Type| matches!(t, Type::Integer | Type::Number);
        let op = if ne { CmpOp::Ne } else { CmpOp::Eq };
        let (x, y) = (self.get(ta), self.get(tb));
        if ta == tb && ta != self.b.dyn_ {
            let dst = self.temp(self.b.bool_);
            self.emit(match x {
                Type::Integer => Inst::ICmp {
                    op,
                    exact: false,
                    dst,
                    a,
                    b,
                },
                Type::Number => Inst::NCmp { op, dst, a, b },
                _ => Inst::Eq { dst, a, b, ne },
            });
            return dst;
        }
        if numeric(x) && numeric(y) {
            let (a, b) = (
                self.coerce(a, self.b.num, Why::Value),
                self.coerce(b, self.b.num, Why::Value),
            );
            let dst = self.temp(self.b.bool_);
            self.emit(Inst::NCmp { op, dst, a, b });
            return dst;
        }
        match (x, y) {
            (Type::Optional(_), Type::Missing) | (Type::Missing, Type::Optional(_)) => {
                let o = if matches!(x, Type::Missing) { b } else { a };
                return self.is_missing(o, ne);
            }
            (Type::Dyn, _) | (_, Type::Dyn) => {}
            (Type::Missing, _) | (_, Type::Missing) => {
                // A value of a type without `missing` is never `missing`.
                return self.konst(Konst::Bool(ne), self.b.bool_);
            }
            _ if widens(self.types, ta, tb) => {
                let a = self.coerce(a, tb, Why::Value);
                return self.eq_value(a, b, ne);
            }
            _ if widens(self.types, tb, ta) => {
                let b = self.coerce(b, ta, Why::Value);
                return self.eq_value(a, b, ne);
            }
            _ => {}
        }
        let (a, b) = (self.as_dyn(a, R_UNKNOWN), self.as_dyn(b, R_UNKNOWN));
        let op = if ne { BinOp::Ne } else { BinOp::Eq };
        self.dyn_op(DynOp::Cmp(op), vec![a, b], self.b.bool_, R_UNKNOWN)
    }

    /// Whether `r` is `missing` (or, with `ne`, is not).
    fn is_missing(&mut self, r: Reg, ne: bool) -> Reg {
        let dst = match self.tyof(r) {
            Type::Optional(_) => {
                let dst = self.temp(self.b.bool_);
                self.emit(Inst::IsMissing { dst, src: r });
                dst
            }
            Type::Missing => return self.konst(Konst::Bool(!ne), self.b.bool_),
            Type::Dyn => self.dyn_op(DynOp::IsMissing, vec![r], self.b.bool_, R_UNKNOWN),
            _ => return self.konst(Konst::Bool(ne), self.b.bool_),
        };
        if !ne {
            return dst;
        }
        let out = self.temp(self.b.bool_);
        self.emit(Inst::Not { dst: out, a: dst });
        out
    }

    /// An operation on `dyn` values giving a value of `ty` (`dyn`, or
    /// yes/no for comparisons).
    fn dyn_op(&mut self, op: DynOp, args: Vec<Reg>, ty: TypeId, why: &'static str) -> Reg {
        let dst = self.temp(ty);
        let args = self.list(args);
        self.note(why);
        self.emit(Inst::Dyn { op, dst, args });
        dst
    }

    // ----- values -----

    /// `e` lowered as a value of type `want`.
    fn expr_as(&mut self, e: &'p Expr, want: TypeId, w: Why) -> Reg {
        let t = self.get(want);
        match (&e.kind, t) {
            (ExprKind::Missing, Type::Optional(_) | Type::Missing) => {
                return self.konst(Konst::Missing, want);
            }
            (ExprKind::Missing, Type::Dyn) => {
                return self.konst(Konst::Dyn(Value::Missing), want);
            }
            (ExprKind::List(items), Type::List(_)) if items.is_empty() => {
                return self.konst(Konst::EmptyList, want);
            }
            (ExprKind::List(items), Type::List(item))
                if self.checked(e).is_none_or(|c| c != want) =>
            {
                let item = *item;
                let regs = items
                    .iter()
                    .map(|i| self.expr_as(i, item, w))
                    .collect::<Vec<_>>();
                let items = self.list(regs);
                let dst = self.temp(want);
                self.emit(Inst::List { dst, items });
                return dst;
            }
            (ExprKind::Int(n), Type::Number) => return self.konst(Konst::Int(*n), want),
            (ExprKind::Str(s), Type::Choice { .. }) => {
                if let Some(r) = self.option_of(want, s) {
                    return r;
                }
            }
            (ExprKind::NewTable(..), Type::Table(..)) => {
                return self.konst(Konst::EmptyTable, want);
            }
            (ExprKind::Record { .. }, _) => {
                let r = self.record(e, Some(want));
                return self.coerce(r, want, w);
            }
            _ => {}
        }
        let r = self.expr(e);
        self.coerce(r, want, w)
    }

    /// `e` lowered at the type it has, narrowed where the checker says
    /// an optional value is there.
    fn expr(&mut self, e: &'p Expr) -> Reg {
        let r = self.expr_raw(e);
        if let Some(c) = self.checked(e)
            && let Type::Optional(x) = self.tyof(r)
            && *x == c
        {
            return self.narrow(r, 0);
        }
        r
    }

    fn expr_raw(&mut self, e: &'p Expr) -> Reg {
        match &e.kind {
            ExprKind::Int(n) => self.konst(Konst::Int(*n), self.b.int),
            ExprKind::Float(f) => self.konst(Konst::Num(*f), self.b.num),
            // Quoted text spelled like an answer, where the checker found
            // a choice: that answer (core.md §4.2).
            // Every value `dyn`: that answer as a `dyn` value, as the
            // checker's type of the text says (a constant: it holds
            // whatever the checker says of the rest).
            ExprKind::Str(s) if self.dynamic && self.quoted_answer(e) => {
                self.note(R_ANSWER);
                self.konst(Konst::Dyn(Value::Choice(s.as_str().into())), self.b.dyn_)
            }
            ExprKind::Str(s) => match self.checked(e).and_then(|t| self.option_of(t, s)) {
                Some(r) => r,
                None => self.konst(Konst::Text(Text::constant(s.as_str())), self.b.text),
            },
            ExprKind::Bool(b) => self.konst(Konst::Bool(*b), self.b.bool_),
            ExprKind::Missing => self.konst(Konst::Missing, self.b.missing),
            ExprKind::NewTable(_, keys) => match self.checked(e) {
                Some(t) if matches!(self.get(t), Type::Table(..)) => {
                    self.konst(Konst::EmptyTable, t)
                }
                _ => {
                    self.note(R_UNKNOWN);
                    let empty = crate::value::Entries::new().keyed(*keys == Keys::Integer);
                    self.konst(Konst::Dyn(Value::table_of(empty)), self.b.dyn_)
                }
            },
            ExprKind::Var(n) => self.var(e, n),
            ExprKind::Field(base, f) => {
                if let Some((root, _)) = path_of(e)
                    && self.lookup(root).is_none()
                {
                    return self.not_a_value(e, &f.name);
                }
                let b = self.expr(base);
                self.field(b, &f.name)
            }
            ExprKind::Index(base, idx) => {
                let (a, i) = (self.expr(base), self.expr(idx));
                self.index(a, i)
            }
            ExprKind::Has(table, key) => {
                let (t, k) = (self.expr(table), self.expr(key));
                if let &Type::Table(_, keys) = self.tyof(t) {
                    let what = self.text("has");
                    let k = self.need(k, self.key_type(keys), what);
                    let dst = self.temp(self.b.bool_);
                    self.emit(Inst::TableHas {
                        dst,
                        table: t,
                        key: k,
                    });
                    return dst;
                }
                let (t, k) = (self.as_dyn(t, R_UNKNOWN), self.as_dyn(k, R_UNKNOWN));
                self.dyn_op(DynOp::Has, vec![t, k], self.b.bool_, R_UNKNOWN)
            }
            ExprKind::Call(callee, args) => self.call(callee, args),
            ExprKind::Run(run) => self.run(run),
            ExprKind::Unary(UnOp::Neg, inner) => {
                let a = self.expr(inner);
                match self.tyof(a) {
                    Type::Integer | Type::Number => {
                        let dst = self.temp(self.ty(a));
                        self.emit(Inst::Neg { dst, a });
                        dst
                    }
                    _ => {
                        let a = self.as_dyn(a, R_UNKNOWN);
                        self.dyn_op(DynOp::Neg, vec![a], self.b.dyn_, R_UNKNOWN)
                    }
                }
            }
            ExprKind::Unary(UnOp::Not, _)
            | ExprKind::Binary(BinOp::And | BinOp::Or, ..)
            | ExprKind::OneOf { .. } => self.via_cond(e),
            ExprKind::Binary(op @ (BinOp::Eq | BinOp::Ne), l, r) => {
                let ne = *op == BinOp::Ne;
                if let Some(text) = self.written_text(r) {
                    let a = self.expr(l);
                    let c = self.is_text(a, &text);
                    return self.negate(c, ne);
                }
                if matches!(r.kind, ExprKind::Missing) {
                    let a = self.expr_raw(l);
                    return self.is_missing(a, ne);
                }
                let (a, b) = (self.expr(l), self.expr(r));
                self.eq_value(a, b, ne)
            }
            ExprKind::Binary(op @ (BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge), l, r) => {
                let (a, b) = (self.expr(l), self.expr(r));
                let cmp = CmpOp::of(*op).expect("a comparison");
                let dst = self.temp(self.b.bool_);
                match (self.tyof(a), self.tyof(b)) {
                    (Type::Integer, Type::Integer) => {
                        self.emit(Inst::ICmp {
                            op: cmp,
                            exact: false,
                            dst,
                            a,
                            b,
                        });
                        dst
                    }
                    (Type::Integer | Type::Number, Type::Integer | Type::Number) => {
                        let a = self.coerce(a, self.b.num, Why::Value);
                        let b = self.coerce(b, self.b.num, Why::Value);
                        self.emit(Inst::NCmp { op: cmp, dst, a, b });
                        dst
                    }
                    _ => {
                        let (a, b) = (self.as_dyn(a, R_UNKNOWN), self.as_dyn(b, R_UNKNOWN));
                        self.dyn_op(DynOp::Cmp(*op), vec![a, b], self.b.bool_, R_UNKNOWN)
                    }
                }
            }
            ExprKind::Binary(op, l, r) => {
                let (a, b) = (self.expr(l), self.expr(r));
                self.arith(*op, a, b)
            }
            ExprKind::List(items) => match self.checked(e).map(|t| (t, self.get(t))) {
                Some((t, Type::List(item))) => {
                    if items.is_empty() {
                        return self.konst(Konst::EmptyList, t);
                    }
                    let item = *item;
                    let regs = items
                        .iter()
                        .map(|i| self.expr_as(i, item, Why::Value))
                        .collect::<Vec<_>>();
                    let items = self.list(regs);
                    let dst = self.temp(t);
                    self.emit(Inst::List { dst, items });
                    dst
                }
                _ => {
                    let regs = items
                        .iter()
                        .map(|i| {
                            let r = self.expr(i);
                            self.as_dyn(r, R_LIST)
                        })
                        .collect::<Vec<_>>();
                    self.dyn_op(DynOp::List, regs, self.b.dyn_, R_LIST)
                }
            },
            ExprKind::Record { .. } => self.record(e, None),
            ExprKind::Update(base, fields) => self.update(e, base, fields),
        }
    }

    fn negate(&mut self, c: Reg, ne: bool) -> Reg {
        if !ne {
            return c;
        }
        let dst = self.temp(self.b.bool_);
        self.emit(Inst::Not { dst, a: c });
        dst
    }

    /// A name read: a loop item, an input, a variable (with the answer
    /// spelled like it where it may have no value), or an answer.
    fn var(&mut self, e: &Expr, n: &str) -> Reg {
        if let Some(r) = self.lookup(n) {
            if !self.is_item(n)
                && self.ft.is_some_and(|ft| ft.maybe_unset(e))
                && let Some(&flag) = self.present.get(n)
            {
                let out = self.temp(self.b.dyn_);
                let (set, unset, end) = (self.new_block(), self.new_block(), self.new_block());
                self.end(Term::Br {
                    cond: flag,
                    t: set,
                    f: unset,
                });
                self.cur = set;
                if self.ty(r) == self.b.dyn_ {
                    self.emit(Inst::Copy { dst: out, src: r });
                } else {
                    self.note(R_UNSET);
                    self.emit(Inst::ToDyn { dst: out, src: r });
                }
                self.place(end);
                self.cur = unset;
                self.konst_to(Konst::Dyn(Value::Choice(n.into())), out);
                self.place(end);
                return out;
            }
            return r;
        }
        self.answer(e, n)
    }

    /// The answer `n`: an option of the checker's choice, or a `dyn` one.
    fn answer(&mut self, e: &Expr, n: &str) -> Reg {
        if let Some(r) = self.checked(e).and_then(|t| self.option_of(t, n)) {
            return r;
        }
        self.note(R_ANSWER);
        self.konst(Konst::Dyn(Value::Choice(n.into())), self.b.dyn_)
    }

    /// The answer `n` as a value of `t`, a choice without fields that has
    /// it among its options; `None` for any other type or text.
    fn option_of(&mut self, t: TypeId, n: &str) -> Option<Reg> {
        let Type::Choice { options, .. } = self.get(t) else {
            return None;
        };
        if self.types.variant(t).is_some() {
            return None;
        }
        let k = options.iter().position(|o| o == n)?;
        Some(self.konst(Konst::Option(k as u32), t))
    }

    /// Whether `e`, quoted text, is an answer: the checker found a value of
    /// a choice without fields wanted there, and the text is spelled like
    /// one of its answers (core.md §4.2). A flow lowered with every value
    /// `dyn` makes it the answer too, as the dynamic engines did.
    fn quoted_answer(&self, e: &Expr) -> bool {
        let ExprKind::Str(s) = &e.kind else {
            return false;
        };
        let types = self.rt.checked_types();
        types.expr(e).is_some_and(|t| {
            types.variant(t).is_none()
                && matches!(types.get(t), crate::types::Type::Choice { options, .. } if options.iter().any(|o| o == s))
        })
    }

    /// `a.b` whose first name is not a value: an option of a choice with
    /// fields written without fields (`node.done`), or a failure.
    fn not_a_value(&mut self, e: &Expr, field: &str) -> Reg {
        let kind = e
            .as_qual()
            .and_then(|q| self.rt.variant_kind(self.m, &name_parts(&q)));
        let Some(kind) = kind else {
            let msg = says::field_of_answer(field);
            return self.fail(&msg, self.b.dyn_);
        };
        if let Some(t) = self.checked(e)
            && let Kind::Variant(v) = &self.layouts.get(t).kind
            && let Some(k) = v.options.iter().position(|o| o.name.as_str() == kind)
            && v.options[k].body.fields.iter().all(|f| f.bit.is_some())
        {
            let values = vec![None; v.options[k].body.fields.len()];
            self.records.push(RecordInfo {
                option: Some(k as u32),
                values: values.into(),
            });
            let dst = self.temp(t);
            self.emit(Inst::Record {
                dst,
                rec: (self.records.len() - 1) as u32,
            });
            return dst;
        }
        self.note(R_RECORD);
        let v = Value::record(BTreeMap::from([(
            "kind".to_string(),
            Value::Choice(kind.into()),
        )]));
        self.konst(Konst::Dyn(v), self.b.dyn_)
    }

    /// Field `name` of `b`.
    fn field(&mut self, b: Reg, name: &str) -> Reg {
        let t = self.ty(b);
        match (self.get(t), &self.layouts.get(t).kind) {
            (
                Type::Record { .. } | Type::Structural(_) | Type::Builtin(_),
                Kind::Record { body, .. },
            ) => {
                if let Some(&i) = body.index().get(name) {
                    let dst = self.temp(body.fields[i as usize].ty);
                    self.emit(Inst::Field {
                        dst,
                        src: b,
                        field: i,
                    });
                    return dst;
                }
                let d = self.as_dyn(b, R_FIELD);
                let k = self.text(name);
                self.dyn_op(DynOp::Field(k), vec![d], self.b.dyn_, R_FIELD)
            }
            (Type::Choice { .. } | Type::Outcome(_), Kind::Variant(v)) => {
                let having: Vec<(usize, u32, bool, TypeId)> = v
                    .options
                    .iter()
                    .enumerate()
                    .filter_map(|(k, o)| {
                        o.body.index().get(name).map(|&i| {
                            let f = &o.body.fields[i as usize];
                            (k, i, f.bit.is_some(), f.ty)
                        })
                    })
                    .collect();
                // Kept in the same place by every option: a field every
                // option has, of the same type, optional in all or in none
                // (the layout places those first, spec/typed.md §3.7).
                let shared = having.len() == v.options.len()
                    && having
                        .iter()
                        .all(|h| h.2 == having[0].2 && h.3 == having[0].3);
                let known = self
                    .known
                    .iter()
                    .rev()
                    .find(|(r, _)| *r == b)
                    .and_then(|(_, o)| having.iter().find(|h| h.0 == *o as usize));
                if !shared && let Some(&(k, i, _, ty)) = known {
                    let dst = self.temp(ty);
                    self.emit(Inst::OptionField {
                        dst,
                        src: b,
                        option: k as u32,
                        field: i,
                        check: true,
                    });
                    return dst;
                }
                if shared || having.len() == 1 {
                    let (k, i, _, ty) = having[0];
                    let dst = self.temp(ty);
                    self.emit(Inst::OptionField {
                        dst,
                        src: b,
                        option: k as u32,
                        field: i,
                        check: !shared,
                    });
                    return dst;
                }
                let why = if having.is_empty() {
                    R_FIELD
                } else {
                    R_VARIANT
                };
                let d = self.as_dyn(b, why);
                let k = self.text(name);
                self.dyn_op(DynOp::Field(k), vec![d], self.b.dyn_, why)
            }
            (Type::Optional(_), _) => {
                let msg = self.text(&says::field_of_missing(name));
                let n = self.narrow(b, msg);
                self.field(n, name)
            }
            _ => {
                let d = self.as_dyn(b, R_UNKNOWN);
                let k = self.text(name);
                self.dyn_op(DynOp::Field(k), vec![d], self.b.dyn_, R_UNKNOWN)
            }
        }
    }

    /// `a[i]`: an item of a list (from 1), or a key of a table.
    fn index(&mut self, a: Reg, i: Reg) -> Reg {
        match self.tyof(a) {
            Type::List(item) => {
                let item = *item;
                let what = self.text("item");
                let i = self.need(i, self.b.int, what);
                let dst = self.temp(item);
                self.emit(Inst::Index {
                    dst,
                    list: a,
                    at: i,
                });
                dst
            }
            &Type::Table(item, keys) => {
                if let Some(ty) = optional_of(self.types, item) {
                    let what = self.text("table[...]");
                    let k = self.need(i, self.key_type(keys), what);
                    let dst = self.temp(ty);
                    self.emit(Inst::TableGet {
                        dst,
                        table: a,
                        key: k,
                    });
                    return dst;
                }
                self.dyn_index(a, i)
            }
            _ => self.dyn_index(a, i),
        }
    }

    fn dyn_index(&mut self, a: Reg, i: Reg) -> Reg {
        let (a, i) = (self.as_dyn(a, R_UNKNOWN), self.as_dyn(i, R_UNKNOWN));
        self.dyn_op(DynOp::Index, vec![a, i], self.b.dyn_, R_UNKNOWN)
    }

    /// `+`, `-`, `*`, `/` of `a` and `b`.
    fn arith(&mut self, op: BinOp, a: Reg, b: Reg) -> Reg {
        let (ta, tb) = (self.ty(a), self.ty(b));
        let (x, y) = (self.get(ta), self.get(tb));
        let numeric = |t: &Type| matches!(t, Type::Integer | Type::Number);
        let int_op = match op {
            BinOp::Add => Some(IntOp::Add),
            BinOp::Sub => Some(IntOp::Sub),
            BinOp::Mul => Some(IntOp::Mul),
            _ => None,
        };
        let num_op = match op {
            BinOp::Add => NumOp::Add,
            BinOp::Sub => NumOp::Sub,
            BinOp::Mul => NumOp::Mul,
            _ => NumOp::Div,
        };
        if let (Type::Integer, Type::Integer, Some(op)) = (x, y, int_op) {
            let dst = self.temp(self.b.int);
            self.emit(Inst::Int { op, dst, a, b });
            return dst;
        }
        if numeric(x) && numeric(y) {
            let a = self.coerce(a, self.b.num, Why::Value);
            let b = self.coerce(b, self.b.num, Why::Value);
            let dst = self.temp(self.b.num);
            self.emit(Inst::Num {
                op: num_op,
                dst,
                a,
                b,
            });
            return dst;
        }
        if op == BinOp::Add {
            match (x, y) {
                (Type::Text, Type::Text) => {
                    return self.kernel(KFn::Concat, vec![a, b], self.b.text);
                }
                (Type::Bytes, Type::Bytes) => {
                    return self.kernel(KFn::BytesConcat, vec![a, b], ta);
                }
                (Type::List(_), Type::List(_)) => {
                    let (a, b) = if ta == tb {
                        (a, b)
                    } else if widens(self.types, tb, ta) {
                        (a, self.coerce(b, ta, Why::Value))
                    } else if widens(self.types, ta, tb) {
                        (self.coerce(a, tb, Why::Value), b)
                    } else {
                        return self.dyn_arith(op, a, b, R_OPS);
                    };
                    let ty = self.ty(a);
                    if let Some(items) = self.list_just_made(b, ty) {
                        return self.appended(a, &items, ty);
                    }
                    return self.kernel(KFn::ListConcat, vec![a, b], ty);
                }
                _ => {}
            }
        }
        let why = if x == &Type::Dyn || y == &Type::Dyn {
            R_UNKNOWN
        } else {
            R_OPS
        };
        self.dyn_arith(op, a, b, why)
    }

    /// When `b` is a list written out (`[x, y]`) of type `ty` that the
    /// last instruction made, and nothing else reads it: that instruction
    /// taken back, and the registers of its items (spec/typed.md §4.8).
    fn list_just_made(&mut self, b: Reg, ty: TypeId) -> Option<Vec<Reg>> {
        if self.ended() || self.ty(b) != ty || self.regs[b as usize].role != Role::Temp {
            return None;
        }
        let code = &mut self.blocks[self.cur as usize].0;
        let Some(&Inst::List { dst, items }) = code.last() else {
            return None;
        };
        if dst != b || self.defs[b as usize] != 1 {
            return None;
        }
        code.pop();
        self.defs[b as usize] -= 1;
        Some(self.lists[items as usize].to_vec())
    }

    /// `a + [items]`: a copy of `a` with each item added to it in turn, which
    /// changes `a`'s list in place when nothing else holds it (instead of a
    /// new list of every item of both).
    fn appended(&mut self, a: Reg, items: &[Reg], ty: TypeId) -> Reg {
        let dst = self.temp(ty);
        self.emit(Inst::Copy { dst, src: a });
        for &v in items {
            self.emit(Inst::Push {
                list: dst,
                val: v,
                once: false,
            });
        }
        dst
    }

    fn dyn_arith(&mut self, op: BinOp, a: Reg, b: Reg, why: &'static str) -> Reg {
        let (a, b) = (self.as_dyn(a, why), self.as_dyn(b, why));
        let op = match op {
            BinOp::Add => DynOp::Add,
            op => DynOp::Arith(op),
        };
        self.dyn_op(op, vec![a, b], self.b.dyn_, why)
    }

    fn kernel(&mut self, f: KFn, args: Vec<Reg>, ty: TypeId) -> Reg {
        let dst = self.temp(ty);
        let args = self.list(args);
        self.emit(Inst::Kernel { f, dst, args });
        dst
    }

    /// A record written out: of the checker's type for it (or `want`).
    fn record(&mut self, e: &'p Expr, want: Option<TypeId>) -> Reg {
        let ExprKind::Record { ty, fields } = &e.kind else {
            unreachable!("a record")
        };
        let typed = |t: TypeId| {
            matches!(
                self.layouts.get(t).kind,
                Kind::Record { .. } | Kind::Variant(_) | Kind::Table { .. }
            )
        };
        let checked = self.checked(e);
        // Given where a declared record type is wanted, which the record's
        // own type widens to: made of that type at once (no widening after)
        // when it has no field the type does not declare.
        if let (Some(c), Some(w)) = (checked, want)
            && c != w
            && matches!(self.types.get(w), Type::Record { .. })
            && matches!(self.layouts.get(w).kind, Kind::Record { .. })
            && widens(self.types, c, w)
            && let Some(r) = self.typed_record(w, fields, None)
        {
            return r;
        }
        let target = checked.filter(|&t| typed(t)).or(want.filter(|&t| typed(t)));
        // `node.ask { ... }`: the option of a choice with fields.
        let named_kind = ty.as_ref().filter(|q| q.parts.len() > 1).and_then(|q| {
            self.rt.variant_kind(self.m, &name_parts(q)).or_else(|| {
                // `outcome.done { ... }`, `outcome.failed { ... }`
                // (spec/system.md §6.3), where the project declares
                // no `outcome` of its own.
                match name_parts(q).as_slice() {
                    [o, k] if o == "outcome" => crate::types::OUTCOME_OPTIONS
                        .iter()
                        .find(|x| **x == k.as_str())
                        .copied(),
                    _ => None,
                }
            })
        });
        if let Some(t) = target
            && let Some(r) = self.typed_record(t, fields, named_kind)
        {
            return r;
        }
        self.dyn_record_of(fields, named_kind)
    }

    /// Whether a value of no known type (`dyn`) is written in record or
    /// list literal `e`, at any depth.
    fn holds_dyn(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Record { fields, .. } => fields.iter().any(|(_, v)| self.holds_dyn(v)),
            ExprKind::List(items) => items.iter().any(|v| self.holds_dyn(v)),
            ExprKind::Missing => false,
            _ if self.dynamic => true,
            _ => self.types.expr(e).is_some_and(|t| self.holds_dyn_type(t)),
        }
    }

    fn holds_dyn_type(&self, t: TypeId) -> bool {
        match self.get(t) {
            Type::Dyn => true,
            Type::List(x) | Type::Table(x, _) | Type::Optional(x) => self.holds_dyn_type(*x),
            Type::Structural(f) => f.iter().any(|(_, t)| self.holds_dyn_type(*t)),
            _ => false,
        }
    }

    /// Record literal `e` (written without a type) as a `dyn` record.
    fn dyn_record(&mut self, e: &'p Expr) -> Reg {
        let ExprKind::Record { fields, .. } = &e.kind else {
            unreachable!("a record")
        };
        self.dyn_record_of(fields, None)
    }

    fn dyn_record_of(&mut self, fields: &'p [(Ident, Expr)], named_kind: Option<&str>) -> Reg {
        // Of no known type: a `dyn` record, the values in written order.
        let mut names = vec![];
        let mut values = vec![];
        for (k, v) in fields {
            let r = self.expr(v);
            values.push(self.as_dyn(r, R_RECORD));
            names.push(self.text(&k.name));
        }
        if let Some(kind) = named_kind {
            names.push(self.text("kind"));
            let r = self.konst(Konst::Dyn(Value::Choice(kind.into())), self.b.dyn_);
            values.push(r);
        }
        let names = self.list(names);
        self.dyn_op(DynOp::Record(names), values, self.b.dyn_, R_RECORD)
    }

    /// A record of type `t` (a record, an option of a choice with fields,
    /// or a table written as a record), or `None` when its fields do not
    /// fit the type (then it is made as a `dyn` record, which a later
    /// conversion checks). Nothing is lowered when it gives `None`.
    fn typed_record(
        &mut self,
        t: TypeId,
        fields: &'p [(Ident, Expr)],
        named_kind: Option<&str>,
    ) -> Option<Reg> {
        let layouts = self.layouts;
        match &layouts.get(t).kind {
            // A record written out stands for a table keyed by text only:
            // its keys are names.
            Kind::Table {
                item,
                keys: Keys::Text,
            } => {
                let item = *item;
                let dst = self.konst(Konst::EmptyTable, t);
                let name = self.text("");
                for (k, v) in fields {
                    let key = self.konst(Konst::Text(Text::constant(k.name.as_str())), self.b.text);
                    let val = self.expr_as(v, item, Why::Value);
                    self.emit(Inst::TableSet {
                        table: dst,
                        key,
                        val,
                        name,
                        once: false,
                    });
                }
                Some(dst)
            }
            Kind::Record { body, .. } => {
                if !fields
                    .iter()
                    .all(|(k, _)| body.index().contains_key(k.name.as_str()))
                {
                    return None;
                }
                let values = self.fill(body, fields, None)?;
                Some(self.make_record(t, None, values))
            }
            Kind::Variant(v) => {
                // The option: named with the type, or by a field `kind`.
                let kind: Option<String> = named_kind.map(str::to_string).or_else(|| {
                    fields
                        .iter()
                        .find(|(k, _)| k.name == "kind")
                        .and_then(|(_, v)| self.written_text(v))
                });
                let k = v
                    .options
                    .iter()
                    .position(|o| Some(o.name.as_str()) == kind.as_deref())?;
                let body = &v.options[k].body;
                if !fields
                    .iter()
                    .all(|(f, _)| f.name == "kind" || body.index().contains_key(f.name.as_str()))
                {
                    return None;
                }
                let values = self.fill(body, fields, Some("kind"))?;
                Some(self.make_record(t, Some(k as u32), values))
            }
            _ => None,
        }
    }

    /// The value of each field of `body`, worked out from `fields` in
    /// written order (a later field of the same name wins); `None` when a
    /// field that is not optional is left out.
    fn fill(
        &mut self,
        body: &crate::typed::layout::Body,
        fields: &'p [(Ident, Expr)],
        skip: Option<&str>,
    ) -> Option<Vec<Option<Reg>>> {
        let left_out = body
            .fields
            .iter()
            .any(|f| f.bit.is_none() && !fields.iter().any(|(k, _)| k.name == f.name.as_str()));
        if left_out {
            return None;
        }
        let mut values: Vec<Option<Reg>> = vec![None; body.fields.len()];
        for (k, v) in fields {
            if Some(k.name.as_str()) == skip {
                // `kind`: worked out (it is a value written out), not kept.
                continue;
            }
            let i = body.index()[k.name.as_str()] as usize;
            let r = self.expr_as(v, body.fields[i].ty, Why::Value);
            values[i] = Some(r);
        }
        Some(values)
    }

    fn make_record(&mut self, t: TypeId, option: Option<u32>, values: Vec<Option<Reg>>) -> Reg {
        self.records.push(RecordInfo {
            option,
            values: values.into(),
        });
        let dst = self.temp(t);
        self.emit(Inst::Record {
            dst,
            rec: (self.records.len() - 1) as u32,
        });
        dst
    }

    /// `base with f: v, ...`.
    fn update(&mut self, e: &'p Expr, base: &'p Expr, fields: &'p [(Ident, Expr)]) -> Reg {
        let b = self.expr(base);
        let t = self.ty(b);
        let same = self.checked(e).is_none_or(|c| c == t);
        if same
            && let Kind::Record { body, .. } = &self.layouts.get(t).kind
            && fields
                .iter()
                .all(|(k, _)| body.index().contains_key(k.name.as_str()))
        {
            let mut vals = vec![];
            for (k, v) in fields {
                let i = body.index()[k.name.as_str()];
                let ty = body.fields[i as usize].ty;
                vals.push((i, self.expr_as(v, ty, Why::Value)));
            }
            let mut cur = b;
            for (field, val) in vals {
                let dst = self.temp(t);
                self.emit(Inst::With {
                    dst,
                    src: cur,
                    field,
                    val,
                    once: false,
                });
                cur = dst;
            }
            return cur;
        }
        let why = if t == self.b.dyn_ { R_UNKNOWN } else { R_WITH };
        let mut vals = vec![];
        for (k, v) in fields {
            let r = self.expr(v);
            vals.push((self.text(&k.name), self.as_dyn(r, why)));
        }
        let mut cur = self.as_dyn(b, why);
        for (name, val) in vals {
            cur = self.dyn_op(DynOp::With(name), vec![cur, val], self.b.dyn_, why);
        }
        cur
    }

    // ----- built-ins -----

    fn call(&mut self, callee: &'p Expr, args: &'p [Expr]) -> Reg {
        let fname = match &callee.kind {
            ExprKind::Var(n) => n.as_str(),
            _ => return self.fail("unknown function", self.b.dyn_),
        };
        let field = |f: &'p Expr| match &f.kind {
            ExprKind::Var(f) | ExprKind::Str(f) => Some(f.as_str()),
            _ => None,
        };
        if let Some(r) = self.task_call(fname, args, callee.span) {
            return r;
        }
        if let Some(r) = self.system_call(fname, args) {
            return r;
        }
        if let Some(r) = self.bytes_call(fname, args) {
            return r;
        }
        match (fname, args) {
            ("value_or", [x, d]) => return self.value_or(x, d),
            ("div" | "rem", [x, y]) => {
                let what = self.text(fname);
                let a = self.expr(x);
                let a = self.need_int(a, what);
                let b = self.expr(y);
                let b = self.need_int(b, what);
                if self.ty(a) == self.b.int && self.ty(b) == self.b.int {
                    let op = if fname == "div" {
                        IntOp::Div
                    } else {
                        IntOp::Rem
                    };
                    let dst = self.temp(self.b.int);
                    self.emit(Inst::Int { op, dst, a, b });
                    return dst;
                }
                return self.dyn_builtin(fname, vec![a, b], R_BUILTIN);
            }
            // The integers as bits (spec/system.md §4): on two integers,
            // one instruction each.
            (name, [x, y]) if IntOp::of_bits(name).is_some() => {
                let op = IntOp::of_bits(name).expect("a bit operation");
                let what = self.text(fname);
                let a = self.expr(x);
                let a = self.need_int(a, what);
                let b = self.expr(y);
                let b = self.need_int(b, what);
                if self.ty(a) == self.b.int && self.ty(b) == self.b.int {
                    let dst = self.temp(self.b.int);
                    self.emit(Inst::Int { op, dst, a, b });
                    return dst;
                }
                return self.dyn_builtin(fname, vec![a, b], R_BUILTIN);
            }
            // `bit not a`: `a bit xor -1`.
            ("bit not", [x]) => {
                let what = self.text(fname);
                let a = self.expr(x);
                let a = self.need_int(a, what);
                if self.ty(a) == self.b.int {
                    let ones = self.konst(Konst::Int(-1), self.b.int);
                    let dst = self.temp(self.b.int);
                    self.emit(Inst::Int {
                        op: IntOp::Xor,
                        dst,
                        a,
                        b: ones,
                    });
                    return dst;
                }
                return self.dyn_builtin(fname, vec![a], R_BUILTIN);
            }
            // `position of p in t`: looking from character 1.
            ("position of", [p, t]) => {
                let (p, t) = (self.expr(p), self.expr(t));
                let one = self.konst(Konst::Int(1), self.b.int);
                let f = match self.tyof(t) {
                    Type::Bytes => KFn::BytesPosition,
                    _ => KFn::Position,
                };
                return self.kernel_or_dyn(fname, f, vec![p, t, one]);
            }
            ("count", [x]) | ("length", [x]) => {
                let a = self.expr(x);
                let ok = match self.tyof(a) {
                    Type::Text => true,
                    Type::List(_) | Type::Table(..) | Type::Bytes => fname == "count",
                    _ => false,
                };
                if ok {
                    let dst = self.temp(self.b.int);
                    self.emit(Inst::Len { dst, src: a });
                    return dst;
                }
                return self.dyn_builtin(fname, vec![a], R_BUILTIN);
            }
            ("sum" | "sort", [list, f]) => {
                let a = self.expr(list);
                let Some(name) = field(f) else {
                    return self.fail(says::needs_field_name(fname), self.b.dyn_);
                };
                if let Type::List(item) = self.tyof(a)
                    && let Kind::Record { body, .. } = &self.layouts.get(*item).kind
                    && let Some(&i) = body.index().get(name)
                {
                    let f = if fname == "sum" {
                        KFn::Sum(i)
                    } else {
                        KFn::SortBy(i)
                    };
                    if let Some(ty) = kernel_result(self.types, self.layouts, f, &[self.ty(a)]) {
                        return self.kernel(f, vec![a], ty);
                    }
                }
                let n = self.konst(Konst::Dyn(Value::text(name)), self.b.dyn_);
                return self.dyn_builtin(fname, vec![a, n], R_BUILTIN);
            }
            ("part", [x, from, to]) => {
                let what = self.text("part");
                let a = self.expr(x);
                let b = self.expr(from);
                let b = self.need_int(b, what);
                let c = self.expr(to);
                let c = self.need_int(c, what);
                let f = match self.tyof(a) {
                    Type::List(_) => KFn::PartList,
                    _ => KFn::PartText,
                };
                return self.kernel_or_dyn(fname, f, vec![a, b, c]);
            }
            // `set item i of xs to v` (the parser's `set xs to` it):
            // `xs` handed over, so that it is changed in place when held
            // once.
            ("set item", [i, list, v]) => {
                let what = self.text("set item ... of");
                let i = self.expr(i);
                let a = self.expr(list);
                if let &Type::List(item) = self.tyof(a) {
                    let i = self.need_int(i, what);
                    let v = self.expr_as(v, item, Why::Value);
                    return self.kernel_or_dyn(fname, KFn::SetItem, vec![a, i, v]);
                }
                let v = self.expr(v);
                return self.dyn_builtin(fname, vec![i, a, v], R_BUILTIN);
            }
            ("item", [list, i]) => {
                let (a, i) = (self.expr(list), self.expr(i));
                if let Type::List(_) = self.tyof(a) {
                    return self.index(a, i);
                }
                return self.dyn_builtin(fname, vec![a, i], R_BUILTIN);
            }
            _ => {}
        }
        let f = match (fname, args.len()) {
            ("keys", 1) => KFn::Keys,
            ("read_file", 1) => KFn::ReadFile,
            ("first", 1) => KFn::First,
            ("last", 1) => KFn::Last,
            ("sort", 1) => KFn::Sort,
            ("characters", 1) => KFn::Characters,
            ("trim", 1) => KFn::Trim,
            ("lower", 1) => KFn::Lower,
            ("upper", 1) => KFn::Upper,
            ("lines", 1) => KFn::Lines,
            ("starts_with", 2) => KFn::StartsWith,
            ("ends_with", 2) => KFn::EndsWith,
            ("contains", 2) => KFn::Contains,
            ("split", 2) => KFn::Split,
            ("join", 2) => KFn::Join,
            ("text_of", 1) => KFn::TextOf,
            ("number_of", 1) => KFn::NumberOf,
            ("integer_of", 1) => KFn::IntegerOf,
            ("is_letter", 1) => KFn::IsLetter,
            ("is_numeric", 1) => KFn::IsNumeric,
            ("is_mark", 1) => KFn::IsMark,
            ("normalize", 1) => KFn::Normalize,
            ("decompose", 1) => KFn::Decompose,
            ("character_of", 1) => KFn::CharacterOf,
            ("character code of", 1) => KFn::CharacterCode,
            ("character codes of", 1) => KFn::CharacterCodes,
            ("position of", 3) => KFn::Position,
            ("as unsigned text", 1) => KFn::UnsignedText,
            ("as hex", 1) => KFn::Hex,
            _ => {
                let regs: Vec<Reg> = args.iter().map(|a| self.expr(a)).collect();
                return self.dyn_builtin(fname, regs, R_BUILTIN);
            }
        };
        let regs: Vec<Reg> = args.iter().map(|a| self.expr(a)).collect();
        // The built-ins of text that work on bytes too (spec/system.md
        // §5.2, §5.3): by the type of their first value (the second for
        // `position of`).
        let on = if f == KFn::Position { 1 } else { 0 };
        let f = match (f, regs.get(on).map(|&r| self.tyof(r))) {
            (KFn::TextOf, Some(Type::Bytes)) => KFn::BytesText,
            (KFn::Hex, Some(Type::Bytes)) => KFn::BytesHex,
            (KFn::StartsWith, Some(Type::Bytes)) => KFn::BytesStartsWith,
            (KFn::EndsWith, Some(Type::Bytes)) => KFn::BytesEndsWith,
            (KFn::Contains, Some(Type::Bytes)) => KFn::BytesContains,
            (KFn::Position, Some(Type::Bytes)) => KFn::BytesPosition,
            (f, _) => f,
        };
        self.kernel_or_dyn(fname, f, regs)
    }

    /// The built-ins of `bytes` (spec/system.md §5) that are not built-ins
    /// of text too: `empty bytes`, `x as bytes`, `digest of b`, `byte i of
    /// b`, `bytes a to b of data`, `<kind> at i of b`, the bytes `add
    /// <kind> n` and `add byte n` add, and `set <kind> at i of buf to n`;
    /// `None` for any other name.
    fn bytes_call(&mut self, fname: &str, args: &'p [Expr]) -> Option<Reg> {
        use crate::runtime::bytes::IntKind;
        let kind = |words: &str| IntKind::of_words(words).map(IntKind::code);
        Some(match (fname, args) {
            ("empty bytes", []) => {
                let Some(bytes) = self.find(Type::Bytes) else {
                    return Some(self.dyn_builtin(fname, vec![], R_BUILTIN));
                };
                self.konst(Konst::Text(Text::from("")), bytes)
            }
            ("as bytes", [x]) => {
                let a = self.expr(x);
                let f = match self.tyof(a) {
                    Type::List(_) => KFn::BytesOfList,
                    _ => KFn::BytesOfText,
                };
                self.kernel_or_dyn(fname, f, vec![a])
            }
            ("digest of", [x]) => {
                let a = self.expr(x);
                self.kernel_or_dyn(fname, KFn::Digest, vec![a])
            }
            ("byte of", [i, b]) => {
                let what = self.text(fname);
                let i = self.expr(i);
                let i = self.need_int(i, what);
                let b = self.expr(b);
                self.kernel_or_dyn(fname, KFn::ByteAt, vec![b, i])
            }
            ("bytes of", [from, to, b]) => {
                let what = self.text(fname);
                let from = self.expr(from);
                let from = self.need_int(from, what);
                let to = self.expr(to);
                let to = self.need_int(to, what);
                let b = self.expr(b);
                self.kernel_or_dyn(fname, KFn::BytesPart, vec![b, from, to])
            }
            ("byte", [n]) => {
                let n = self.expr(n);
                self.kernel_or_dyn(fname, KFn::Byte, vec![n])
            }
            (name, [i, b]) if name.ends_with(" at") && !name.starts_with("set ") => {
                let k = kind(name.strip_suffix(" at")?)?;
                let what = self.text(fname);
                let i = self.expr(i);
                let i = self.need_int(i, what);
                let b = self.expr(b);
                self.kernel_or_dyn(fname, KFn::IntAt(k), vec![b, i])
            }
            (name, [i, buf, n]) if name.starts_with("set ") && name.ends_with(" at") => {
                let k = kind(name.strip_prefix("set ")?.strip_suffix(" at")?)?;
                let what = self.text(fname);
                let i = self.expr(i);
                let i = self.need_int(i, what);
                let b = self.expr(buf);
                let n = self.fixed_width_value(k, n);
                self.kernel_or_dyn(fname, KFn::SetIntAt(k), vec![b, i, n])
            }
            (name, [n]) => {
                let k = kind(name)?;
                let n = self.fixed_width_value(k, n);
                self.kernel_or_dyn(fname, KFn::IntBytes(k), vec![n])
            }
            _ => return None,
        })
    }

    /// The system layer (spec/system.md §6, §8, §9): each operation by
    /// its name (`read text of file`, `write to file`, `time now`, ...),
    /// `try` before one of them (or before `read file p`), and `x or stop`;
    /// `None` for any other name. A flow run with every value `dyn` runs
    /// them by name (`try read text of file`), with the same kernel
    /// function.
    fn system_call(&mut self, fname: &str, args: &'p [Expr]) -> Option<Reg> {
        use crate::runtime::system::Op;
        let (op, tried, given, name) = match (fname, args) {
            ("or stop", [x]) => {
                let a = self.expr(x);
                return Some(self.kernel_or_dyn(fname, KFn::OrStop, vec![a]));
            }
            ("try", [inner]) => {
                let ExprKind::Call(f, a) = &inner.kind else {
                    return None;
                };
                let ExprKind::Var(n) = &f.kind else {
                    return None;
                };
                let op = Op::of_name(n).filter(|op| op.tryable() && op.arity() == a.len())?;
                (op, true, a.as_slice(), n.as_str())
            }
            (name, a) if name != "read_file" => {
                let op = Op::of_name(name).filter(|op| op.arity() == a.len())?;
                (op, false, a, name)
            }
            _ => return None,
        };
        let regs: Vec<Reg> = given.iter().map(|e| self.expr(e)).collect();
        let named = if tried {
            format!("try {name}")
        } else {
            name.to_string()
        };
        Some(self.kernel_or_dyn(&named, KFn::System(op.code(tried)), regs))
    }

    /// `r otherwise d` where `r` is an outcome (spec/system.md §6.3): the
    /// value of `r` when it is `done`, else `d`, worked out only then.
    /// `None` when `r` is not an outcome.
    fn outcome_or(&mut self, x: &'p Expr, a: Reg, d: &'p Expr) -> Option<Reg> {
        let checked = self
            .types
            .expr(x)
            .is_some_and(|t| matches!(self.types.get(t), Type::Outcome(_)));
        // An optional outcome the checker knows is there (`if kept is
        // missing: finish`, then `kept otherwise d`): the outcome itself.
        let a = match self.tyof(a) {
            Type::Optional(o) if checked && matches!(self.get(*o), Type::Outcome(_)) => {
                self.narrow(a, 0)
            }
            _ => a,
        };
        let typed = match self.tyof(a) {
            Type::Outcome(v) => Some(*v),
            Type::Dyn => None,
            _ => return None,
        };
        if typed.is_none() && !checked {
            return None;
        }
        let (inner, done, field) = match typed {
            Some(v) => {
                let Kind::Variant(var) = &self.layouts.get(self.ty(a)).kind else {
                    return None;
                };
                let field = *var.options.first()?.body.index().get("value")?;
                let m = self.temp(self.b.bool_);
                self.emit(Inst::IsOption {
                    dst: m,
                    src: a,
                    option: 0,
                });
                (v, m, field)
            }
            None => {
                let m = self.dyn_builtin("outcome is done", vec![a], R_UNKNOWN);
                let m = self.adopt_dyn(m, self.b.bool_, Why::Value, R_UNKNOWN);
                (self.b.dyn_, m, 0)
            }
        };
        let dst = self.temp(inner);
        let (yes, no, end) = (self.new_block(), self.new_block(), self.new_block());
        self.end(Term::Br {
            cond: done,
            t: yes,
            f: no,
        });
        self.cur = yes;
        let v = match typed {
            Some(_) => {
                let v = self.temp(inner);
                self.emit(Inst::OptionField {
                    dst: v,
                    src: a,
                    option: 0,
                    field,
                    check: true,
                });
                v
            }
            None => self.dyn_builtin("or stop", vec![a], R_UNKNOWN),
        };
        self.emit(Inst::Copy { dst, src: v });
        self.place(end);
        self.cur = no;
        let r = self.expr_as(d, inner, Why::Value);
        self.emit(Inst::Copy { dst, src: r });
        self.place(end);
        Some(dst)
    }

    /// The value written as a fixed-width integer of kind `k`: a number
    /// for `float` (an integer made one), an integer otherwise.
    fn fixed_width_value(&mut self, k: u32, n: &'p Expr) -> Reg {
        let float = crate::runtime::bytes::IntKind::of_code(k).is_some_and(|k| k.float);
        let r = self.expr(n);
        match (float, self.tyof(r)) {
            (true, Type::Integer) => self.coerce(r, self.b.num, Why::Value),
            _ => r,
        }
    }

    /// `r` as an integer a built-in checks first, when it is `dyn`.
    fn need_int(&mut self, r: Reg, what: u32) -> Reg {
        match self.tyof(r) {
            Type::Dyn => self.adopt_dyn(r, self.b.int, Why::Need(what), R_UNKNOWN),
            _ => r,
        }
    }

    fn kernel_or_dyn(&mut self, fname: &str, f: KFn, regs: Vec<Reg>) -> Reg {
        let types: Vec<TypeId> = regs.iter().map(|&r| self.ty(r)).collect();
        match kernel_result(self.types, self.layouts, f, &types) {
            Some(ty) => self.kernel(f, regs, ty),
            None => {
                let why = if types.contains(&self.b.dyn_) {
                    R_UNKNOWN
                } else {
                    R_BUILTIN
                };
                self.dyn_builtin(fname, regs, why)
            }
        }
    }

    fn dyn_builtin(&mut self, fname: &str, regs: Vec<Reg>, why: &'static str) -> Reg {
        let regs: Vec<Reg> = regs.into_iter().map(|r| self.as_dyn(r, why)).collect();
        let name = self.text(fname);
        self.dyn_op(DynOp::Builtin(name), regs, self.b.dyn_, why)
    }

    /// `value_or(x, d)`: `d` is worked out only when `x` is `missing`.
    fn value_or(&mut self, x: &'p Expr, d: &'p Expr) -> Reg {
        let a = self.expr_raw(x);
        if let Some(r) = self.outcome_or(x, a, d) {
            return r;
        }
        let (inner, is_dyn) = match self.tyof(a) {
            Type::Optional(t) => (*t, false),
            Type::Dyn => (self.b.dyn_, true),
            // Never `missing`: the default is never worked out.
            _ => return a,
        };
        let dst = self.temp(inner);
        let m = if is_dyn {
            self.dyn_op(DynOp::IsMissing, vec![a], self.b.bool_, R_UNKNOWN)
        } else {
            let m = self.temp(self.b.bool_);
            self.emit(Inst::IsMissing { dst: m, src: a });
            m
        };
        let (yes, no, end) = (self.new_block(), self.new_block(), self.new_block());
        self.end(Term::Br {
            cond: m,
            t: no,
            f: yes,
        });
        self.cur = yes;
        if is_dyn {
            self.emit(Inst::Copy { dst, src: a });
        } else {
            self.emit(Inst::Narrow {
                dst,
                src: a,
                why: 0,
                mv: false,
            });
        }
        self.place(end);
        self.cur = no;
        let r = self.expr_as(d, inner, Why::Value);
        self.emit(Inst::Copy { dst, src: r });
        self.place(end);
        dst
    }

    // ----- flows -----

    /// The flow `run` runs: its module, declaration and tree.
    fn target(&self, run: &Run) -> Option<(usize, usize, &'p FlowDecl)> {
        let rt = self.rt;
        let (module, decl) = match run.target.parts.as_slice() {
            [f] => rt.flow_at(self.m, &f.name).map(|d| (self.m, d)),
            [module, f] => rt
                .module(self.m, &module.name)
                .and_then(|t| rt.flow_at(t, &f.name).map(|d| (t, d))),
            _ => None,
        }?;
        match &rt.p.modules[module].ast.decls[decl] {
            crate::ast::Decl::Flow(f) => Some((module, decl, f)),
            _ => None,
        }
    }

    fn run(&mut self, run: &'p Run) -> Reg {
        let (module, decl, callee, args, inputs, gives) = match self.run_inputs(run) {
            Ok(x) => x,
            Err(r) => return r,
        };
        self.calls.push(CallInfo {
            module,
            decl,
            flow: callee.name.name.clone(),
            args: args.into(),
            owned: Box::new([]),
            inputs: inputs.into(),
            gives,
            more: 0,
        });
        let dst = self.temp(gives);
        self.emit(Inst::Call {
            dst,
            call: (self.calls.len() - 1) as u32,
        });
        dst
    }

    /// The flow `run` runs and the values given to it, one for each input
    /// it declares, in order, each of the type it declares; the types of
    /// its inputs and of what it gives. When the flow is not there, or an
    /// input is not given, the run's failure instead.
    #[allow(clippy::type_complexity)]
    fn run_inputs(
        &mut self,
        run: &'p Run,
    ) -> Result<(usize, usize, &'p FlowDecl, Vec<Reg>, Vec<TypeId>, TypeId), Reg> {
        let Some((module, decl, callee)) = self.target(run) else {
            // The flow is looked for before anything is worked out.
            let msg = format!("no flow `{}`", run.target.text());
            return Err(self.fail(&msg, self.b.dyn_));
        };
        let cft = self.types.flow(callee).filter(|_| !self.dynamic);
        let n = callee.inputs.len();
        let inputs: Vec<TypeId> = (0..n)
            .map(|k| {
                cft.and_then(|ft| ft.inputs.get(k))
                    .map_or(self.b.dyn_, |(_, t)| *t)
            })
            .collect();
        let gives = cft.and_then(|ft| ft.gives).unwrap_or(self.b.dyn_);
        // The values after `with`, in written order; when an input is
        // given twice, the last one counts (the others are still worked
        // out).
        let mut given: Vec<Option<Reg>> = vec![None; n];
        for (k, (_, e)) in run.args.iter().enumerate() {
            let input = callee
                .inputs
                .iter()
                .position(|i| run.args.iter().rposition(|(a, _)| a.name == i.name.name) == Some(k));
            let r = match input {
                // A record written with values of no known type: made as a
                // `dyn` record and checked as the input it is, with
                // today's message naming the input (`vm_start`).
                Some(i)
                    if matches!(&e.kind, ExprKind::Record { ty: None, .. })
                        && self.get(inputs[i]) != &Type::Dyn
                        && self.holds_dyn(e) =>
                {
                    self.dyn_record(e)
                }
                Some(i) if self.literal(e) => self.expr_as(e, inputs[i], Why::Value),
                _ => self.expr(e),
            };
            if let Some(i) = input {
                given[i] = Some(r);
            }
        }
        // The others, from variables of the same name; then, as the
        // runtime checks the values given to a flow: every input there,
        // then each of its type, in order.
        for (i, input) in callee.inputs.iter().enumerate() {
            if given[i].is_some() {
                continue;
            }
            let name = input.name.name.as_str();
            let msg = format!("flow `{}` needs input `{name}`", callee.name.name);
            match self.lookup(name) {
                Some(r) => {
                    let surely =
                        self.is_item(name) || self.ft.is_none_or(|ft| ft.surely_set_at(run, name));
                    if !surely {
                        self.need_set(name, &msg);
                    }
                    given[i] = Some(r);
                }
                None => {
                    return Err(self.fail(&msg, gives));
                }
            }
        }
        let mut args = Vec::with_capacity(n);
        for (i, input) in callee.inputs.iter().enumerate() {
            let r = given[i].expect("every input given");
            let name = self.text(&input.name.name);
            args.push(self.coerce(r, inputs[i], Why::Input(name)));
        }
        Ok((module, decl, callee, args, inputs, gives))
    }

    // ----- tasks, channels and shared cells (spec/system.md §12) -----

    /// Where a value is worked out, for the message of a deadlock: the
    /// flow, and the line `span` starts on (`` `f` (line 3) ``).
    fn written_at(&mut self, span: crate::span::Span) -> Reg {
        let file = self.rt.p.sources.get(span.file);
        let (line, _) = file.line_col(span.start as usize);
        let at = format!("`{}` (line {line})", self.flow.name.name);
        self.konst(Konst::Text(Text::constant(&at)), self.b.text)
    }

    /// An operation of the system layer on tasks, channels or cells.
    fn task_op(&mut self, op: crate::runtime::system::Op, tried: bool, regs: Vec<Reg>) -> Reg {
        let named = if tried {
            format!("try {}", op.name())
        } else {
            op.name().to_string()
        };
        self.kernel_or_dyn(&named, KFn::System(op.code(tried)), regs)
    }

    /// The calls of tasks, channels and shared cells, and `wait for` on a
    /// task; `None` for any other call.
    fn task_call(&mut self, fname: &str, args: &'p [Expr], span: crate::span::Span) -> Option<Reg> {
        use crate::runtime::system::Op;
        let (fname, args, tried) = match (fname, args) {
            ("try", [inner]) => match &inner.kind {
                ExprKind::Call(f, a) => match &f.kind {
                    ExprKind::Var(n) => (n.as_str(), a.as_slice(), true),
                    _ => return None,
                },
                _ => return None,
            },
            _ => (fname, args, false),
        };
        let task = |e: &Expr| self.types.handle(e) == Some(crate::types::Handle::Task);
        Some(match (fname, args, tried) {
            // The first value only carries the type of what is sent.
            ("channel of", [_], false) => self.task_op(Op::ChannelOf, false, vec![]),
            ("channel of, holding", [_, n], false) => {
                let n = self.expr(n);
                self.task_op(Op::ChannelHolding, false, vec![n])
            }
            ("send", [v, c], _) => {
                let v = self.expr(v);
                let v = self.as_dyn(v, R_BUILTIN);
                let c = self.expr(c);
                let at = self.written_at(span);
                self.task_op(Op::Send, tried, vec![v, c, at])
            }
            ("receive from", [c], false) => {
                let c = self.expr(c);
                let at = self.written_at(span);
                self.task_op(Op::Receive, false, vec![c, at])
            }
            ("receive from, waiting at most", [c, d], _) => {
                let c = self.expr(c);
                let d = self.expr(d);
                let at = self.written_at(span);
                self.task_op(Op::ReceiveWaiting, tried, vec![c, d, at])
            }
            ("wait for", [t], _) if task(t) => {
                let t = self.expr(t);
                let at = self.written_at(span);
                self.task_op(Op::WaitTask, tried, vec![t, at])
            }
            ("shared", [v], false) => {
                let v = self.expr(v);
                let v = self.as_dyn(v, R_BUILTIN);
                self.task_op(Op::Shared, false, vec![v])
            }
            ("snapshot of", [c], false) => {
                let c = self.expr(c);
                self.task_op(Op::Snapshot, false, vec![c])
            }
            ("start run", [a], false) => match &a.kind {
                ExprKind::Run(run) => self.start_run(run, None),
                _ => return None,
            },
            _ => return None,
        })
    }

    /// `start run f with ...`: the task, or with `group` (a line of its
    /// own) the task joins the flow's tasks.
    fn start_run(&mut self, run: &'p Run, group: Option<Reg>) -> Reg {
        let (module, decl, _, args, _, _) = match self.run_inputs(run) {
            Ok(x) => x,
            Err(r) => return r,
        };
        let target = self.konst(
            Konst::Int(((module as i64) << 32) | decl as i64),
            self.b.int,
        );
        let mut regs: Vec<Reg> = group.into_iter().collect();
        regs.push(self.as_dyn(target, R_BUILTIN));
        for r in args {
            regs.push(self.as_dyn(r, R_BUILTIN));
        }
        let name = if group.is_some() {
            "start run in"
        } else {
            "start run"
        };
        let name = self.text(name);
        self.dyn_op(DynOp::Builtin(name), regs, self.b.dyn_, R_BUILTIN)
    }

    /// Waits for the tasks the flow started on lines of their own, before
    /// it finishes.
    fn wait_tasks(&mut self) {
        use crate::runtime::system::Op;
        if let Some(g) = self.group {
            let at = self.written_at(self.flow.name.span);
            self.task_op(Op::WaitTasks, false, vec![g, at]);
        }
    }

    /// Puts back the values of the `change` blocks around, innermost
    /// first, before the flow finishes inside them.
    fn changes_done(&mut self) {
        use crate::runtime::system::Op;
        for (g, slot) in self.changes.clone().into_iter().rev() {
            let v = self.as_dyn(slot, R_BUILTIN);
            self.task_op(Op::ChangeDone, false, vec![g, v]);
        }
    }

    /// `change c as x:` and its block (spec/system.md §12.5): the cell
    /// held, `x` its value, and the cell given what `x` holds at the end.
    fn change(&mut self, var: &'p crate::ast::Ident, cell: &'p Expr, body: &'p [Stmt]) {
        use crate::runtime::system::Op;
        let c = self.expr(cell);
        let g = self.task_op(Op::Change, false, vec![c]);
        let v = self.task_op(Op::Snapshot, false, vec![g]);
        let name = var.name.as_str();
        let before = self.vars.get(name).copied();
        let slot = match before {
            Some(slot) => slot,
            None => {
                let slot = self.reg(self.b.dyn_, Role::Var, Some(name));
                self.vars.insert(name, slot);
                slot
            }
        };
        let ty = self.ty(slot);
        let v = self.adopt_dyn(v, ty, Why::Value, R_BUILTIN);
        self.store(slot, v);
        self.mark_set(name);
        self.changes.push((g, slot));
        self.block(body);
        self.changes.pop();
        if !self.ended() {
            let v = self.as_dyn(slot, R_BUILTIN);
            self.task_op(Op::ChangeDone, false, vec![g, v]);
        }
        if before.is_none() {
            self.vars.remove(name);
        }
    }

    /// `for each v in c`, `c` a channel (spec/system.md §12.2): each value
    /// received, until the channel is closed and empty.
    fn for_each_received(
        &mut self,
        var: &'p crate::ast::Ident,
        c: Reg,
        span: crate::span::Span,
        body: &'p [Stmt],
    ) {
        use crate::runtime::system::Op;
        let item = self.reg(self.b.dyn_, Role::Item, Some(&var.name));
        let (head, round, exit) = (self.new_block(), self.new_block(), self.new_block());
        self.place(head);
        let at = self.written_at(span);
        let v = self.task_op(Op::Receive, false, vec![c, at]);
        let gone = self.is_missing(v, false);
        self.end(Term::Br {
            cond: gone,
            t: exit,
            f: round,
        });
        self.cur = round;
        self.emit(Inst::Copy { dst: item, src: v });
        self.loops.push((&var.name, item));
        self.block(body);
        self.loops.pop();
        self.place(head);
        self.cur = exit;
    }

    /// `for each c in l`, `l` a listener (spec/system.md §13): each
    /// connection accepted, until the listener is closed.
    fn for_each_accepted(&mut self, var: &'p crate::ast::Ident, l: Reg, body: &'p [Stmt]) {
        use crate::runtime::system::Op;
        let item = self.reg(self.b.dyn_, Role::Item, Some(&var.name));
        let (head, round, exit) = (self.new_block(), self.new_block(), self.new_block());
        self.place(head);
        let c = self.task_op(Op::AcceptNext, false, vec![l]);
        let gone = self.is_missing(c, false);
        self.end(Term::Br {
            cond: gone,
            t: exit,
            f: round,
        });
        self.cur = round;
        self.emit(Inst::Copy { dst: item, src: c });
        self.loops.push((&var.name, item));
        self.block(body);
        self.loops.pop();
        self.place(head);
        self.cur = exit;
    }

    // ----- the end -----

    /// Where a jump to `b` ends up: past blocks that only jump on.
    fn forward(&self, mut b: BlockId) -> BlockId {
        for _ in 0..self.blocks.len() {
            match &self.blocks[b as usize] {
                (code, Some(Term::Jmp(to))) if code.is_empty() && *to != b => b = *to,
                _ => break,
            }
        }
        b
    }

    fn finish(mut self, decl: usize, inputs: Vec<Reg>, gives: TypeId) -> Tir {
        // Jumps to blocks that only jump go where those jump.
        for k in 0..self.blocks.len() {
            let mut end = self.blocks[k].1;
            match &mut end {
                Some(Term::Jmp(to)) => *to = self.forward(*to),
                Some(Term::Br { t, f, .. }) => {
                    *t = self.forward(*t);
                    *f = self.forward(*f);
                }
                _ => {}
            }
            self.blocks[k].1 = end;
        }
        for k in 0..self.switches.len() {
            let mut s = self.switches[k].clone();
            for (_, b) in s.cases.iter_mut() {
                *b = self.forward(*b);
            }
            s.default = self.forward(s.default);
            self.switches[k] = s;
        }
        // The blocks reached from the start, and from `together`.
        let n = self.blocks.len();
        let mut reached = vec![false; n];
        let mut todo = vec![0 as BlockId];
        while let Some(b) = todo.pop() {
            if std::mem::replace(&mut reached[b as usize], true) {
                continue;
            }
            let (code, end) = &self.blocks[b as usize];
            let Some(end) = end else {
                panic!(
                    "lowering flow `{}`: block {b} does not end",
                    self.flow.name.name
                );
            };
            for i in code {
                if let Inst::Together { t } = i {
                    todo.extend(self.togethers[*t as usize].iter().map(|(_, b)| *b));
                }
            }
            match *end {
                Term::Jmp(to) => todo.push(to),
                Term::Br { t, f, .. } => todo.extend([t, f]),
                Term::Switch { table, .. } => {
                    let s = &self.switches[table as usize];
                    todo.push(s.default);
                    todo.extend(s.cases.iter().map(|(_, b)| *b));
                }
                _ => {}
            }
        }
        let mut new_id = vec![u32::MAX; n];
        let mut next = 0;
        for (b, r) in reached.iter().enumerate() {
            if *r {
                new_id[b] = next;
                next += 1;
            }
        }
        let remap = |b: &mut BlockId| *b = new_id[*b as usize];
        let mut blocks = vec![];
        for (b, (code, end)) in std::mem::take(&mut self.blocks).into_iter().enumerate() {
            if !reached[b] {
                continue;
            }
            let mut end = end.expect("a block reached ends");
            match &mut end {
                Term::Jmp(to) => remap(to),
                Term::Br { t, f, .. } => {
                    remap(t);
                    remap(f);
                }
                _ => {}
            }
            blocks.push(Block {
                code,
                end,
                unwind: vec![],
            });
        }
        for s in &mut self.switches {
            for (_, b) in s.cases.iter_mut() {
                remap(b);
            }
            remap(&mut s.default);
        }
        for t in &mut self.togethers {
            for (_, b) in t.iter_mut() {
                remap(b);
            }
        }
        // The registers named by code that runs, renumbered; inputs first.
        let mut used = vec![false; self.regs.len()];
        for &r in &inputs {
            used[r as usize] = true;
        }
        let pools = Pools {
            lists: &self.lists,
            records: &self.records,
            calls: &self.calls,
            asks: &self.asks,
            togethers: &self.togethers,
        };
        for b in &blocks {
            for i in &b.code {
                pools.each_reg(i, &mut |r| used[r as usize] = true);
            }
            term_regs(&b.end, &mut |r| used[r as usize] = true);
        }
        let mut new_reg = vec![u32::MAX; self.regs.len()];
        let mut regs = vec![];
        let mut frame = 0u32;
        for (k, info) in self.regs.iter().enumerate() {
            if !used[k] {
                continue;
            }
            new_reg[k] = regs.len() as u32;
            let size = self.layouts.get(info.ty).size as u32;
            let mut info = info.clone();
            info.at = frame;
            frame += size.div_ceil(8) * 8;
            regs.push(info);
        }
        let map = |r: &mut Reg| *r = new_reg[*r as usize];
        for b in &mut blocks {
            for i in &mut b.code {
                inst_regs(i, &mut |r| map(r));
            }
            term_regs_mut(&mut b.end, &mut |r| map(r));
        }
        let mut lists = std::mem::take(&mut self.lists);
        // The lists of texts (`DynOp::Record`) hold text numbers, not
        // registers.
        let mut texts_lists = HashSet::new();
        for b in &blocks {
            for i in &b.code {
                if let Inst::Dyn {
                    op: DynOp::Record(k),
                    ..
                } = i
                {
                    texts_lists.insert(*k);
                }
            }
        }
        for (k, l) in lists.iter_mut().enumerate() {
            if !texts_lists.contains(&(k as u32)) {
                l.iter_mut().for_each(|r| map_or_dead(r, &new_reg));
            }
        }
        for r in &mut self.records {
            r.values
                .iter_mut()
                .flatten()
                .for_each(|r| map_or_dead(r, &new_reg));
        }
        for c in &mut self.calls {
            c.args.iter_mut().for_each(|r| map_or_dead(r, &new_reg));
        }
        for a in &mut self.asks {
            a.about
                .iter_mut()
                .for_each(|(_, r)| map_or_dead(r, &new_reg));
        }
        for t in &mut self.togethers {
            t.iter_mut().for_each(|(r, _)| map_or_dead(r, &new_reg));
        }
        let inputs = inputs.iter().map(|&r| new_reg[r as usize]).collect();
        let dyn_ty = self.b.dyn_;
        Tir {
            module: self.m,
            decl,
            name: self.flow.name.name.clone(),
            regs,
            frame,
            inputs,
            gives,
            blocks,
            consts: self.consts,
            texts: self.texts,
            lists,
            records: self.records,
            calls: self.calls,
            asks: self.asks,
            switches: self.switches,
            togethers: self.togethers,
            together_reads: vec![],
            max_repeat: self.rt.p.config.max_repeat,
            bridge: Bridge::new(self.rt, self.flow, self.dynamic),
            reasons: self.reasons,
            dyn_ty,
            owned: false,
            unwinds: vec![Box::new([])],
            naive: (0, 0),
            edge_blocks: 0,
            renamed_from: u32::MAX,
        }
    }
}

fn map_or_dead(r: &mut Reg, new_reg: &[u32]) {
    *r = new_reg.get(*r as usize).copied().unwrap_or(u32::MAX);
}

/// The tables of a flow that instructions name registers through.
struct Pools<'t> {
    lists: &'t [Box<[Reg]>],
    records: &'t [RecordInfo],
    calls: &'t [CallInfo],
    asks: &'t [AskInfo],
    togethers: &'t [Box<[(Reg, BlockId)]>],
}

impl Pools<'_> {
    /// Calls `f` on every register `i` names, through the tables too.
    fn each_reg(&self, i: &Inst, f: &mut impl FnMut(Reg)) {
        let mut i = *i;
        inst_regs(&mut i, &mut |r| f(*r));
        match i {
            Inst::Kernel { args: k, .. }
            | Inst::List { items: k, .. }
            | Inst::Dyn { args: k, .. } => self.lists[k as usize].iter().for_each(|&r| f(r)),
            Inst::Record { rec, .. } => self.records[rec as usize]
                .values
                .iter()
                .flatten()
                .for_each(|&r| f(r)),
            Inst::Call { call, .. } => self.calls[call as usize].args.iter().for_each(|&r| f(r)),
            Inst::Ask { ask, .. } => self.asks[ask as usize]
                .about
                .iter()
                .for_each(|(_, r)| f(*r)),
            Inst::Together { t } => self.togethers[t as usize].iter().for_each(|(r, _)| f(*r)),
            _ => {}
        }
    }
}

/// The register an instruction writes, for those that write one.
pub(super) fn dst_of(i: &Inst) -> Option<Reg> {
    let mut i = *i;
    dst_mut(&mut i).map(|d| *d)
}

fn dst_mut(i: &mut Inst) -> Option<&mut Reg> {
    match i {
        Inst::Const { dst, .. }
        | Inst::Copy { dst, .. }
        | Inst::Move { dst, .. }
        | Inst::Take { dst, .. }
        | Inst::Lift { dst, .. }
        | Inst::Convert { dst, .. }
        | Inst::Narrow { dst, .. }
        | Inst::ToDyn { dst, .. }
        | Inst::FromDyn { dst, .. }
        | Inst::Int { dst, .. }
        | Inst::Num { dst, .. }
        | Inst::Neg { dst, .. }
        | Inst::ICmp { dst, .. }
        | Inst::NCmp { dst, .. }
        | Inst::Eq { dst, .. }
        | Inst::Not { dst, .. }
        | Inst::IsMissing { dst, .. }
        | Inst::IsOption { dst, .. }
        | Inst::Len { dst, .. }
        | Inst::Kernel { dst, .. }
        | Inst::Record { dst, .. }
        | Inst::Field { dst, .. }
        | Inst::OptionField { dst, .. }
        | Inst::With { dst, .. }
        | Inst::List { dst, .. }
        | Inst::Index { dst, .. }
        | Inst::ItemAt { dst, .. }
        | Inst::TableGet { dst, .. }
        | Inst::TableHas { dst, .. }
        | Inst::Call { dst, .. }
        | Inst::Ask { dst, .. }
        | Inst::Dyn { dst, .. } => Some(dst),
        Inst::Push { .. }
        | Inst::Reserve { .. }
        | Inst::TableSet { .. }
        | Inst::TableRemove { .. }
        | Inst::Together { .. }
        | Inst::Tick { .. }
        | Inst::Deep { .. }
        | Inst::Dup { .. }
        | Inst::Drop { .. }
        | Inst::DropField { .. } => None,
    }
}

/// Calls `f` on every register field of `i` (not those of its tables).
pub(super) fn inst_regs(i: &mut Inst, f: &mut impl FnMut(&mut Reg)) {
    match i {
        Inst::Const { dst, .. }
        | Inst::Kernel { dst, .. }
        | Inst::Record { dst, .. }
        | Inst::List { dst, .. }
        | Inst::Call { dst, .. }
        | Inst::Ask { dst, .. }
        | Inst::Dyn { dst, .. } => f(dst),
        Inst::Copy { dst, src }
        | Inst::Move { dst, src }
        | Inst::Take { dst, src, .. }
        | Inst::Lift { dst, src, .. }
        | Inst::Convert { dst, src, .. }
        | Inst::Narrow { dst, src, .. }
        | Inst::ToDyn { dst, src }
        | Inst::FromDyn { dst, src, .. }
        | Inst::IsMissing { dst, src }
        | Inst::IsOption { dst, src, .. }
        | Inst::Len { dst, src }
        | Inst::Field { dst, src, .. }
        | Inst::OptionField { dst, src, .. } => {
            f(dst);
            f(src);
        }
        Inst::Neg { dst, a } | Inst::Not { dst, a } => {
            f(dst);
            f(a);
        }
        Inst::Int { dst, a, b, .. }
        | Inst::Num { dst, a, b, .. }
        | Inst::ICmp { dst, a, b, .. }
        | Inst::NCmp { dst, a, b, .. }
        | Inst::Eq { dst, a, b, .. } => {
            f(dst);
            f(a);
            f(b);
        }
        Inst::With { dst, src, val, .. } => {
            f(dst);
            f(src);
            f(val);
        }
        Inst::Index { dst, list, at } | Inst::ItemAt { dst, list, at } => {
            f(dst);
            f(list);
            f(at);
        }
        Inst::Push { list, val, .. } => {
            f(list);
            f(val);
        }
        Inst::Reserve { list, lo, hi, .. } => {
            f(list);
            f(lo);
            f(hi);
        }
        Inst::Dup { src } | Inst::Drop { src } | Inst::DropField { src, .. } => f(src),
        Inst::TableGet { dst, table, key } | Inst::TableHas { dst, table, key } => {
            f(dst);
            f(table);
            f(key);
        }
        Inst::TableSet {
            table, key, val, ..
        } => {
            f(table);
            f(key);
            f(val);
        }
        Inst::TableRemove { table, key, .. } => {
            f(table);
            f(key);
        }
        Inst::Tick { counter, .. } => f(counter),
        Inst::Together { .. } | Inst::Deep { .. } => {}
    }
}

pub(super) fn term_regs(t: &Term, f: &mut impl FnMut(Reg)) {
    let mut t = *t;
    term_regs_mut(&mut t, &mut |r| f(*r));
}

pub(super) fn term_regs_mut(t: &mut Term, f: &mut impl FnMut(&mut Reg)) {
    match t {
        Term::Br { cond, .. } => f(cond),
        Term::Switch { src, .. }
        | Term::Ret { src }
        | Term::Yield { src }
        | Term::Stop { src }
        | Term::NoMatch { src } => f(src),
        Term::Jmp(_) | Term::Fail { .. } => {}
    }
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
