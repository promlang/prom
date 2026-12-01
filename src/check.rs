//! Semantic checks behind `prom check`.
//!
//! Everything here is deterministic and never looks inside prompt text.
//! What it guarantees (spec §5.3) is about structure: every name resolves,
//! every `match` covers all cases, every path ends in `return` or `fail`,
//! and examples refer to steps that exist.

use crate::ast::*;
use crate::diag::Diagnostic;
use crate::loader::{LoadedModule, Program};
use crate::span::Span;
use std::collections::{HashMap, HashSet};
use std::fmt;

const STD_MODULES: [&str; 1] = ["prom.aiProvider"];
const PROVIDER_KINDS: [&str; 1] = ["anthropic"];

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Ty<'a> {
    Str,
    Int,
    Num,
    Bool,
    Null,
    List(Box<Ty<'a>>),
    Opt(Box<Ty<'a>>),
    Record(usize, &'a str),
    Enum(usize, &'a str),
    Provider,
    Knowledge,
    Unknown,
}

impl Ty<'_> {
    fn is_numeric(&self) -> bool {
        matches!(self, Ty::Int | Ty::Num | Ty::Unknown)
    }
}

impl fmt::Display for Ty<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Ty::Str => write!(f, "string"),
            Ty::Int => write!(f, "int"),
            Ty::Num => write!(f, "number"),
            Ty::Bool => write!(f, "bool"),
            Ty::Null => write!(f, "null"),
            Ty::List(t) => write!(f, "[{t}]"),
            Ty::Opt(t) => write!(f, "{t}?"),
            Ty::Record(_, n) | Ty::Enum(_, n) => write!(f, "{n}"),
            Ty::Provider => write!(f, "provider"),
            Ty::Knowledge => write!(f, "knowledge"),
            Ty::Unknown => write!(f, "unknown"),
        }
    }
}

/// Can a value of type `actual` be used where `expected` is required?
fn assignable(expected: &Ty, actual: &Ty) -> bool {
    match (expected, actual) {
        (Ty::Unknown, _) | (_, Ty::Unknown) => true,
        (Ty::Num, Ty::Int) => true,
        (Ty::Opt(_), Ty::Null) => true,
        (Ty::Opt(e), Ty::Opt(a)) => assignable(e, a),
        (Ty::Opt(e), a) => assignable(e, a),
        (Ty::List(e), Ty::List(a)) => assignable(e, a),
        (e, a) => e == a,
    }
}

// ---------------------------------------------------------------------------
// Symbols
// ---------------------------------------------------------------------------

// Provider and knowledge declarations are read by the runtime (M2+).
#[allow(dead_code)]
#[derive(Clone, Copy)]
enum Sym<'a> {
    Type(&'a TypeDecl),
    Enum(&'a EnumDecl),
    Provider(&'a ProviderDecl),
    Knowledge(&'a KnowledgeDecl),
    Fn(&'a FnDecl),
}

impl Sym<'_> {
    fn kind(&self) -> &'static str {
        match self {
            Sym::Type(_) => "type",
            Sym::Enum(_) => "enum",
            Sym::Provider(_) => "provider",
            Sym::Knowledge(_) => "knowledge",
            Sym::Fn(_) => "function",
        }
    }
}

#[derive(Clone)]
struct StepInfo<'a> {
    name: &'a str,
    ty: Ty<'a>,
    in_loop: bool,
}

/// What `prom check` reports about each function.
#[derive(Clone, Debug)]
pub struct FnSummary {
    pub module: String,
    pub name: String,
    pub steps: Vec<String>,
    /// Uses AI, directly through a `step` or by calling a function that does.
    pub uses_ai: bool,
    pub examples: usize,
    /// Examples whose every step is pinned with `given` (runnable offline).
    pub offline_examples: usize,
}

pub struct CheckResult {
    pub diagnostics: Vec<Diagnostic>,
    pub functions: Vec<FnSummary>,
}

pub fn check(program: &Program) -> CheckResult {
    let mut c = Checker {
        mods: &program.modules,
        syms: vec![],
        diags: vec![],
        steps: HashMap::new(),
        calls: HashMap::new(),
    };
    c.collect_symbols();
    for m in 0..c.mods.len() {
        c.check_module(m);
    }
    for m in 0..c.mods.len() {
        c.check_examples(m);
    }
    let functions = c.summaries();
    CheckResult {
        diagnostics: c.diags,
        functions,
    }
}

struct Checker<'a> {
    mods: &'a [LoadedModule],
    syms: Vec<HashMap<&'a str, Sym<'a>>>,
    diags: Vec<Diagnostic>,
    /// Steps of each function, in source order: (module, fn) -> steps.
    steps: HashMap<(usize, &'a str), Vec<StepInfo<'a>>>,
    /// Functions each function calls.
    calls: HashMap<(usize, &'a str), Vec<(usize, &'a str)>>,
}

// ---------------------------------------------------------------------------
// Per-function context
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum VarKind {
    Param,
    Let,
    Step,
    Loop,
}

#[derive(Clone)]
struct Var<'a> {
    ty: Ty<'a>,
    kind: VarKind,
}

struct FnCtx<'a> {
    m: usize,
    ret: Ty<'a>,
    scopes: Vec<HashMap<&'a str, Var<'a>>>,
    /// Paths known to be non-null here (`x.y != null` was checked).
    nonnull: Vec<String>,
    loop_depth: usize,
    steps: Vec<StepInfo<'a>>,
    calls: Vec<(usize, &'a str)>,
}

impl<'a> FnCtx<'a> {
    fn lookup(&self, name: &str) -> Option<&Var<'a>> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }
}

impl<'a> Checker<'a> {
    fn err(&mut self, code: &'static str, span: Span, msg: impl Into<String>) -> &mut Diagnostic {
        self.diags.push(Diagnostic::error(code, span, msg));
        self.diags.last_mut().unwrap()
    }

    fn warn(&mut self, code: &'static str, span: Span, msg: impl Into<String>) -> &mut Diagnostic {
        self.diags.push(Diagnostic::warning(code, span, msg));
        self.diags.last_mut().unwrap()
    }

    // ----- symbol collection -----

    fn collect_symbols(&mut self) {
        for (mi, m) in self.mods.iter().enumerate() {
            let mut table: HashMap<&'a str, Sym<'a>> = HashMap::new();
            for d in &m.ast.decls {
                let (name, sym) = match d {
                    Decl::Use(_) => continue,
                    Decl::Provider(p) => (&p.name, Sym::Provider(p)),
                    Decl::Type(t) => (&t.name, Sym::Type(t)),
                    Decl::Enum(e) => (&e.name, Sym::Enum(e)),
                    Decl::Knowledge(k) => (&k.name, Sym::Knowledge(k)),
                    Decl::Fn(f) => (&f.name, Sym::Fn(f)),
                };
                if let Some(prev) = table.get(name.name.as_str()) {
                    let kind = prev.kind();
                    self.err(
                        "E0210",
                        name.span,
                        format!(
                            "`{}` is already declared in this module (as a {kind})",
                            name.name
                        ),
                    );
                    continue;
                }
                if m.imports.contains_key(&name.name) {
                    self.err(
                        "E0210",
                        name.span,
                        format!("`{}` is already used as an import name", name.name),
                    );
                    continue;
                }
                if matches!(sym, Sym::Type(_) | Sym::Enum(_)) && builtin_type(&name.name).is_some()
                {
                    self.err(
                        "E0210",
                        name.span,
                        format!("`{}` is a built-in type", name.name),
                    );
                    continue;
                }
                table.insert(name.name.as_str(), sym);
            }
            let _ = mi;
            self.syms.push(table);
        }
    }

    /// Resolve `Name` or `Alias.Name` to (module, symbol).
    fn resolve(&self, m: usize, q: &QualName) -> Option<(usize, Sym<'a>)> {
        match q.parts.as_slice() {
            [n] => self.syms[m].get(n.name.as_str()).map(|s| (m, *s)),
            [alias, n] => {
                let target = *self.mods[m].imports.get(&alias.name)?;
                self.syms[target].get(n.name.as_str()).map(|s| (target, *s))
            }
            _ => None,
        }
    }

    fn has_std(&self, m: usize, path: &str) -> bool {
        self.mods[m]
            .ast
            .decls
            .iter()
            .any(|d| matches!(d, Decl::Use(UseDecl::Std { path: p }) if p.text() == path))
    }

    // ----- types -----

    fn resolve_type(&mut self, m: usize, t: &'a TypeRef) -> Ty<'a> {
        match t {
            TypeRef::List(inner, _) => Ty::List(Box::new(self.resolve_type(m, inner))),
            TypeRef::Optional(inner, _) => Ty::Opt(Box::new(self.resolve_type(m, inner))),
            TypeRef::Named(q) => {
                if q.parts.len() == 1
                    && let Some(b) = builtin_type(&q.parts[0].name)
                {
                    return b;
                }
                match self.resolve(m, q) {
                    Some((tm, Sym::Type(td))) => Ty::Record(tm, td.name.name.as_str()),
                    Some((tm, Sym::Enum(ed))) => Ty::Enum(tm, ed.name.name.as_str()),
                    Some((_, other)) => {
                        let kind = other.kind();
                        self.err(
                            "E0211",
                            q.span,
                            format!("`{}` is a {kind}, not a type", q.text()),
                        );
                        Ty::Unknown
                    }
                    None => {
                        let d = self.err("E0211", q.span, format!("unknown type `{}`", q.text()));
                        if q.parts.len() == 1 {
                            d.notes
                                .push("built-in types are string, int, number and bool".into());
                        }
                        Ty::Unknown
                    }
                }
            }
        }
    }

    fn record_decl(&self, m: usize, name: &str) -> Option<&'a TypeDecl> {
        match self.syms[m].get(name) {
            Some(Sym::Type(t)) => Some(t),
            _ => None,
        }
    }

    fn enum_decl(&self, m: usize, name: &str) -> Option<&'a EnumDecl> {
        match self.syms[m].get(name) {
            Some(Sym::Enum(e)) => Some(e),
            _ => None,
        }
    }

    /// Field types of a record, resolved without reporting (the declaration is
    /// checked once on its own).
    fn record_fields(&self, m: usize, name: &str) -> Vec<(&'a str, Ty<'a>, Span)> {
        let Some(td) = self.record_decl(m, name) else {
            return vec![];
        };
        td.fields
            .iter()
            .map(|f| (f.name.name.as_str(), self.quiet_type(m, &f.ty), f.name.span))
            .collect()
    }

    fn quiet_type(&self, m: usize, t: &'a TypeRef) -> Ty<'a> {
        match t {
            TypeRef::List(i, _) => Ty::List(Box::new(self.quiet_type(m, i))),
            TypeRef::Optional(i, _) => Ty::Opt(Box::new(self.quiet_type(m, i))),
            TypeRef::Named(q) => {
                if q.parts.len() == 1
                    && let Some(b) = builtin_type(&q.parts[0].name)
                {
                    return b;
                }
                match self.resolve(m, q) {
                    Some((tm, Sym::Type(td))) => Ty::Record(tm, td.name.name.as_str()),
                    Some((tm, Sym::Enum(ed))) => Ty::Enum(tm, ed.name.name.as_str()),
                    _ => Ty::Unknown,
                }
            }
        }
    }

    // ----- module level -----

    fn check_module(&mut self, m: usize) {
        let module: &'a LoadedModule = &self.mods[m];
        for d in &module.ast.decls {
            match d {
                Decl::Use(UseDecl::Std { path }) => {
                    let p = path.text();
                    if !STD_MODULES.contains(&p.as_str()) {
                        self.err("E0203", path.span, format!("unknown standard module `{p}`"))
                            .notes
                            .push(format!("available: {}", STD_MODULES.join(", ")));
                    }
                }
                Decl::Use(UseDecl::Local { .. }) => {}
                Decl::Type(t) => {
                    let mut seen = HashSet::new();
                    for f in &t.fields {
                        if !seen.insert(f.name.name.as_str()) {
                            self.err(
                                "E0212",
                                f.name.span,
                                format!("field `{}` is declared twice", f.name.name),
                            );
                        }
                        self.resolve_type(m, &f.ty);
                    }
                }
                Decl::Enum(e) => {
                    let mut seen = HashSet::new();
                    for v in &e.variants {
                        if !seen.insert(v.name.name.as_str()) {
                            self.err(
                                "E0212",
                                v.name.span,
                                format!("value `{}` is declared twice", v.name.name),
                            );
                        }
                    }
                    if e.variants.is_empty() {
                        self.err(
                            "E0213",
                            e.name.span,
                            format!("enum `{}` has no values", e.name.name),
                        );
                    }
                }
                Decl::Provider(p) => self.check_provider(m, p, 0),
                Decl::Knowledge(k) => self.check_knowledge(m, k),
                Decl::Fn(f) => self.check_fn(m, f),
            }
        }
    }

    fn check_provider(&mut self, m: usize, p: &'a ProviderDecl, _depth: usize) {
        let v = &p.value;
        // Alias: `provider default = Common.main`
        if let Some(path) = v.as_path() {
            let q = QualName {
                parts: path
                    .iter()
                    .map(|n| Ident {
                        name: n.to_string(),
                        span: v.span,
                    })
                    .collect(),
                span: v.span,
            };
            match self.resolve(m, &q) {
                Some((_, Sym::Provider(_))) => {
                    if q.parts.len() == 1 && q.parts[0].name == p.name.name {
                        self.err("E0226", v.span, "a provider cannot be an alias of itself");
                    }
                }
                _ => {
                    self.err("E0224", v.span, format!("unknown provider `{}`", q.text()));
                }
            }
            return;
        }
        let ExprKind::Call(callee, args) = &v.kind else {
            self.err(
                "E0220",
                v.span,
                "a provider must be `prom.aiProvider.<kind>({ ... })` or another provider's name",
            );
            return;
        };
        let Some(path) = callee.as_path() else {
            self.err(
                "E0220",
                v.span,
                "a provider must be `prom.aiProvider.<kind>({ ... })` or another provider's name",
            );
            return;
        };
        if path.len() != 3 || path[0] != "prom" || path[1] != "aiProvider" {
            self.err(
                "E0220",
                callee.span,
                "a provider must be created with `prom.aiProvider.<kind>(...)`",
            );
            return;
        }
        if !self.has_std(m, "prom.aiProvider") {
            self.err("E0221", callee.span, "`prom.aiProvider` is not imported")
                .notes
                .push("add `use prom.aiProvider` near the top of the file".into());
        }
        if !PROVIDER_KINDS.contains(&path[2]) {
            self.err(
                "E0222",
                callee.span,
                format!("unknown provider kind `{}`", path[2]),
            )
            .notes
            .push(format!("available: {}", PROVIDER_KINDS.join(", ")));
            return;
        }
        let [arg] = args.as_slice() else {
            self.err(
                "E0223",
                v.span,
                "a provider takes exactly one configuration record",
            );
            return;
        };
        let ExprKind::Record(fields) = &arg.kind else {
            self.err(
                "E0223",
                arg.span,
                "provider configuration must be a record like `{ model: \"...\" }`",
            );
            return;
        };
        let mut ctx = self.empty_ctx(m);
        let mut has_model = false;
        for (k, val) in fields {
            let key = k.text();
            let expected = match key.as_str() {
                "model" => {
                    has_model = true;
                    Ty::Str
                }
                "apiKey" | "baseUrl" => Ty::Str,
                "maxTokens" => Ty::Int,
                "temperature" => Ty::Num,
                other => {
                    self.err(
                        "E0223",
                        k.span,
                        format!("unknown provider option `{other}`"),
                    )
                    .notes
                    .push("options: model, apiKey, baseUrl, maxTokens, temperature".into());
                    continue;
                }
            };
            self.check_expr(&mut ctx, val, &expected);
        }
        if !has_model {
            self.err("E0223", arg.span, "provider configuration needs a `model`");
        }
    }

    fn check_knowledge(&mut self, m: usize, k: &'a KnowledgeDecl) {
        let ok = match &k.value.kind {
            ExprKind::Call(callee, args) if callee.as_path().as_deref() == Some(&["file"][..]) => {
                match args.as_slice() {
                    [
                        Expr {
                            kind: ExprKind::Str(rel),
                            span,
                        },
                    ] => {
                        let dir = self.mods[m]
                            .path
                            .parent()
                            .map(|p| p.to_path_buf())
                            .unwrap_or_default();
                        if !dir.join(rel).is_file() {
                            self.err("E0231", *span, format!("knowledge file not found: {rel}"));
                        }
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        };
        if !ok {
            self.err("E0230", k.value.span, "knowledge must be `file(\"path\")`");
        }
    }

    // ----- functions -----

    fn empty_ctx(&self, m: usize) -> FnCtx<'a> {
        FnCtx {
            m,
            ret: Ty::Unknown,
            scopes: vec![HashMap::new()],
            nonnull: vec![],
            loop_depth: 0,
            steps: vec![],
            calls: vec![],
        }
    }

    fn check_fn(&mut self, m: usize, f: &'a FnDecl) {
        let ret = self.resolve_type(m, &f.ret);
        let mut ctx = FnCtx {
            m,
            ret,
            scopes: vec![HashMap::new()],
            nonnull: vec![],
            loop_depth: 0,
            steps: vec![],
            calls: vec![],
        };
        for p in &f.params {
            let ty = self.resolve_type(m, &p.ty);
            if ctx.scopes[0]
                .insert(
                    p.name.name.as_str(),
                    Var {
                        ty,
                        kind: VarKind::Param,
                    },
                )
                .is_some()
            {
                self.err(
                    "E0241",
                    p.name.span,
                    format!("parameter `{}` is declared twice", p.name.name),
                );
            }
        }
        let terminates = self.check_block(&mut ctx, &f.body, false);
        if !terminates {
            self.err(
                "E0270",
                f.name.span,
                format!(
                    "not every path through `{}` ends in `return` or `fail`",
                    f.name.name
                ),
            )
            .notes
            .push(
                "every input must have a defined outcome; add a `return` or `fail` at the end"
                    .into(),
            );
        }
        let key = (m, f.name.name.as_str());
        self.steps.insert(key, ctx.steps);
        self.calls.insert(key, ctx.calls);
    }

    /// Checks a block in a new scope. Returns whether it always ends in `return`/`fail`.
    fn check_block(&mut self, ctx: &mut FnCtx<'a>, stmts: &'a [Stmt], new_scope: bool) -> bool {
        if new_scope {
            ctx.scopes.push(HashMap::new());
        }
        let mut terminated = false;
        let mut warned = false;
        for s in stmts {
            if terminated && !warned {
                self.warn("W0271", s.span(), "unreachable code").label =
                    Some("the statement above always returns or fails".into());
                warned = true;
            }
            if self.check_stmt(ctx, s) {
                terminated = true;
            }
        }
        if new_scope {
            ctx.scopes.pop();
        }
        terminated
    }

    fn declare(&mut self, ctx: &mut FnCtx<'a>, name: &'a Ident, var: Var<'a>) {
        let scope = ctx.scopes.last_mut().unwrap();
        if scope.contains_key(name.name.as_str()) {
            self.err(
                "E0241",
                name.span,
                format!("`{}` is already declared in this scope", name.name),
            );
            return;
        }
        scope.insert(name.name.as_str(), var);
    }

    fn check_stmt(&mut self, ctx: &mut FnCtx<'a>, s: &'a Stmt) -> bool {
        match s {
            Stmt::Step(st) => {
                self.check_step(ctx, st);
                false
            }
            Stmt::Let { name, value } => {
                let ty = self.type_of(ctx, value);
                self.declare(
                    ctx,
                    name,
                    Var {
                        ty,
                        kind: VarKind::Let,
                    },
                );
                false
            }
            Stmt::Assign { name, value } => {
                match ctx.lookup(&name.name).cloned() {
                    None => {
                        self.err(
                            "E0243",
                            name.span,
                            format!("`{}` is not declared", name.name),
                        )
                        .notes
                        .push(format!("declare it first with `let {} = ...`", name.name));
                        self.type_of(ctx, value);
                    }
                    Some(v) if v.kind != VarKind::Let => {
                        let what = match v.kind {
                            VarKind::Param => "a parameter",
                            VarKind::Step => "the result of a step",
                            _ => "a loop variable",
                        };
                        self.err(
                            "E0243",
                            name.span,
                            format!("`{}` is {what} and cannot be reassigned", name.name),
                        );
                    }
                    Some(v) => self.check_expr(ctx, value, &v.ty),
                }
                false
            }
            Stmt::If {
                cond,
                then,
                otherwise,
                ..
            } => {
                self.check_cond(ctx, cond);
                let facts = nonnull_facts(cond);
                let n = facts.len();
                ctx.nonnull.extend(facts);
                let t = self.check_block(ctx, then, true);
                ctx.nonnull.truncate(ctx.nonnull.len() - n);
                let e = match otherwise {
                    Some(b) => self.check_block(ctx, b, true),
                    None => false,
                };
                t && e
            }
            Stmt::Match {
                subject,
                arms,
                span,
            } => self.check_match(ctx, subject, arms, *span),
            Stmt::For {
                var, iter, body, ..
            } => {
                let it = self.type_of(ctx, iter);
                let elem = match it {
                    Ty::List(e) => *e,
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.err(
                            "E0254",
                            iter.span,
                            format!("`for` needs a list, found {other}"),
                        );
                        Ty::Unknown
                    }
                };
                ctx.scopes.push(HashMap::new());
                ctx.scopes.last_mut().unwrap().insert(
                    var.name.as_str(),
                    Var {
                        ty: elem,
                        kind: VarKind::Loop,
                    },
                );
                ctx.loop_depth += 1;
                self.check_block(ctx, body, false);
                ctx.loop_depth -= 1;
                ctx.scopes.pop();
                false
            }
            Stmt::Return { value, .. } => {
                let ret = ctx.ret.clone();
                self.check_expr(ctx, value, &ret);
                true
            }
            Stmt::Fail { message, .. } => {
                self.check_expr(ctx, message, &Ty::Str);
                true
            }
            Stmt::Expr(e) => {
                self.type_of(ctx, e);
                if !matches!(e.kind, ExprKind::Call(..)) {
                    self.warn("W0272", e.span, "this expression has no effect");
                }
                false
            }
        }
    }

    fn check_cond(&mut self, ctx: &mut FnCtx<'a>, cond: &'a Expr) {
        let t = self.type_of(ctx, cond);
        if !matches!(t, Ty::Bool | Ty::Unknown) {
            self.err(
                "E0255",
                cond.span,
                format!("condition must be bool, found {t}"),
            );
        }
    }

    fn check_step(&mut self, ctx: &mut FnCtx<'a>, st: &'a StepStmt) {
        let m = ctx.m;
        let mut arg_names = HashSet::new();
        for a in &st.args {
            self.type_of(ctx, &a.value);
            let name = match (&a.name, &a.value.kind) {
                (Some(n), _) => Some(n.name.as_str()),
                (None, ExprKind::Var(v)) => Some(v.as_str()),
                (None, ExprKind::Field(_, f)) => Some(f.name.as_str()),
                _ => {
                    self.err("E0244", a.value.span, "give this step argument a name")
                        .notes
                        .push(
                            "write it as `name = expression`; the name is what the model sees"
                                .into(),
                        );
                    None
                }
            };
            if let Some(n) = name
                && !arg_names.insert(n)
            {
                self.err(
                    "E0244",
                    a.value.span,
                    format!("two arguments of this step are both named `{n}`"),
                );
            }
        }
        let ty = self.resolve_type(m, &st.ret);
        if matches!(ty, Ty::Provider | Ty::Knowledge) {
            self.err("E0250", st.ret.span(), "a step must return data");
        }

        match &st.using {
            Some(q) => {
                if !matches!(self.resolve(m, q), Some((_, Sym::Provider(_)))) {
                    self.err("E0224", q.span, format!("unknown provider `{}`", q.text()));
                }
            }
            None => {
                if !matches!(self.syms[m].get("default"), Some(Sym::Provider(_))) {
                    self.err("E0225", st.name.span, format!("step `{}` has no provider", st.name.name))
                        .notes
                        .push("add `using <provider>` to the step, or declare `provider default = ...` in this module".into());
                }
            }
        }
        for k in &st.with {
            if !matches!(self.resolve(m, k), Some((_, Sym::Knowledge(_)))) {
                self.err("E0232", k.span, format!("unknown knowledge `{}`", k.text()));
            }
        }

        if ctx.steps.iter().any(|s| s.name == st.name.name) {
            self.err(
                "E0242",
                st.name.span,
                format!(
                    "step name `{}` is already used in this function",
                    st.name.name
                ),
            )
            .notes
            .push(
                "step names must be unique within a function so paths and traces are unambiguous"
                    .into(),
            );
        }
        ctx.steps.push(StepInfo {
            name: st.name.name.as_str(),
            ty: ty.clone(),
            in_loop: ctx.loop_depth > 0,
        });
        self.declare(
            ctx,
            &st.name,
            Var {
                ty,
                kind: VarKind::Step,
            },
        );
    }

    fn check_match(
        &mut self,
        ctx: &mut FnCtx<'a>,
        subject: &'a Expr,
        arms: &'a [Arm],
        span: Span,
    ) -> bool {
        let st = self.type_of(ctx, subject);
        let base = match &st {
            Ty::Opt(inner) => {
                self.warn(
                    "W0280",
                    subject.span,
                    format!("`match` subject may be null ({st})"),
                );
                (**inner).clone()
            }
            t => t.clone(),
        };
        let variants: Option<Vec<&'a str>> = match &base {
            Ty::Enum(em, en) => self
                .enum_decl(*em, en)
                .map(|e| e.variants.iter().map(|v| v.name.name.as_str()).collect()),
            _ => None,
        };

        let mut covered: HashSet<String> = HashSet::new();
        let mut wildcard = false;
        let mut all_terminate = true;
        for arm in arms {
            if wildcard {
                self.warn("W0263", arm.pattern.span(), "unreachable arm")
                    .label = Some("`_` above already matches everything".into());
            }
            let key = match &arm.pattern {
                Pattern::Wildcard(_) => {
                    wildcard = true;
                    None
                }
                Pattern::Variant(id) => {
                    match &variants {
                        Some(vs) if !vs.contains(&id.name.as_str()) => {
                            self.err(
                                "E0261",
                                id.span,
                                format!("`{}` is not a value of {base}", id.name),
                            )
                            .notes
                            .push(format!("values: {}", vs.join(", ")));
                        }
                        Some(_) => {}
                        None if base != Ty::Unknown => {
                            self.err(
                                "E0261",
                                id.span,
                                format!("`{}` is not a valid pattern for {base}", id.name),
                            )
                            .notes
                            .push("use a literal or `_`; only enums match by value name".into());
                        }
                        None => {}
                    }
                    Some(id.name.clone())
                }
                Pattern::Literal(e) => {
                    self.check_expr(ctx, e, &base);
                    Some(literal_key(e))
                }
            };
            if let Some(k) = key
                && !covered.insert(k.clone())
            {
                self.warn(
                    "W0262",
                    arm.pattern.span(),
                    format!("`{k}` is matched twice"),
                );
            }
            if !self.check_block(ctx, &arm.body, true) {
                all_terminate = false;
            }
        }

        let exhaustive = wildcard
            || match (&base, &variants) {
                (_, Some(vs)) => {
                    let missing: Vec<&str> = vs
                        .iter()
                        .copied()
                        .filter(|v| !covered.contains(*v))
                        .collect();
                    if !missing.is_empty() {
                        let list = missing
                            .iter()
                            .map(|v| format!("`{v}`"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        self.err(
                            "E0260",
                            span,
                            format!("`match` on {base} does not handle {list}"),
                        )
                        .notes
                        .push(
                            "every input needs a defined path: add the missing arms or a `_` arm"
                                .into(),
                        );
                    }
                    missing.is_empty()
                }
                (Ty::Bool, _) => {
                    let ok = covered.contains("true") && covered.contains("false");
                    if !ok {
                        self.err(
                            "E0260",
                            span,
                            "`match` on bool must handle both `true` and `false`, or use `_`",
                        );
                    }
                    ok
                }
                (Ty::Unknown, _) => true,
                (t, _) => {
                    self.err("E0260", span, format!("`match` on {t} needs a `_` arm"));
                    false
                }
            };
        // A non-exhaustive match was already reported as E0260 above; treating
        // it as terminating avoids a second, derived E0270 for the same cause.
        let _ = exhaustive;
        all_terminate && !arms.is_empty()
    }

    // ----- expressions -----

    /// Check `e` against an expected type. Record and list literals take their
    /// type from here; a bare name can stand for a value of an expected enum.
    fn check_expr(&mut self, ctx: &mut FnCtx<'a>, e: &'a Expr, expected: &Ty<'a>) {
        let target = match expected {
            Ty::Opt(inner) if !matches!(e.kind, ExprKind::Null) => inner.as_ref(),
            t => t,
        };
        match (&e.kind, target) {
            (ExprKind::Record(fields), Ty::Record(rm, rn)) => {
                let decl_fields = self.record_fields(*rm, rn);
                let mut seen = HashSet::new();
                for (k, v) in fields {
                    let key = k.text();
                    match decl_fields.iter().find(|(n, _, _)| *n == key) {
                        Some((_, fty, _)) => {
                            let fty = fty.clone();
                            self.check_expr(ctx, v, &fty);
                        }
                        None => {
                            let names = decl_fields
                                .iter()
                                .map(|(n, _, _)| *n)
                                .collect::<Vec<_>>()
                                .join(", ");
                            self.err("E0252", k.span, format!("{rn} has no field `{key}`"))
                                .notes
                                .push(format!("fields: {names}"));
                            self.type_of(ctx, v);
                        }
                    }
                    if !seen.insert(key.clone()) {
                        self.err("E0252", k.span, format!("field `{key}` is set twice"));
                    }
                }
                let missing: Vec<&str> = decl_fields
                    .iter()
                    .filter(|(n, t, _)| !matches!(t, Ty::Opt(_)) && !seen.contains(*n))
                    .map(|(n, _, _)| *n)
                    .collect();
                if !missing.is_empty() {
                    let list = missing
                        .iter()
                        .map(|n| format!("`{n}`"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.err("E0252", e.span, format!("{rn} is missing {list}"));
                }
            }
            (ExprKind::List(items), Ty::List(inner)) => {
                for it in items {
                    self.check_expr(ctx, it, inner);
                }
            }
            (ExprKind::Var(name), Ty::Enum(em, en)) if ctx.lookup(name).is_none() => {
                if let Some(ed) = self.enum_decl(*em, en)
                    && !ed.variants.iter().any(|v| v.name.name == *name)
                {
                    let vs = ed
                        .variants
                        .iter()
                        .map(|v| v.name.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.err("E0261", e.span, format!("`{name}` is not a value of {en}"))
                        .notes
                        .push(format!("values: {vs}"));
                }
            }
            _ => {
                let actual = self.type_of(ctx, e);
                if !assignable(expected, &actual) {
                    let d = self.err(
                        "E0250",
                        e.span,
                        format!("expected {expected}, found {actual}"),
                    );
                    if let Ty::Opt(inner) = &actual
                        && assignable(expected, inner)
                    {
                        d.notes
                            .push("the value may be null; check it with `!= null` first".into());
                    }
                }
            }
        }
    }

    fn type_of(&mut self, ctx: &mut FnCtx<'a>, e: &'a Expr) -> Ty<'a> {
        match &e.kind {
            ExprKind::Int(_) => Ty::Int,
            ExprKind::Float(_) => Ty::Num,
            ExprKind::Str(_) => Ty::Str,
            ExprKind::Bool(_) => Ty::Bool,
            ExprKind::Null => Ty::Null,
            ExprKind::Var(name) => match ctx.lookup(name) {
                Some(v) => self.narrow(ctx, e, v.ty.clone()),
                None => {
                    let d = self.err("E0240", e.span, format!("unknown name `{name}`"));
                    if builtin_fn(name) {
                        d.notes.push(format!(
                            "`{name}` is a built-in function; call it with parentheses"
                        ));
                    }
                    Ty::Unknown
                }
            },
            ExprKind::Field(base, field) => {
                let bt = self.type_of(ctx, base);
                let (bt, was_opt) = match bt {
                    Ty::Opt(inner) => (*inner, true),
                    t => (t, false),
                };
                if was_opt {
                    self.warn("W0280", base.span, "this value may be null")
                        .notes
                        .push(format!(
                            "check `{} != null` before reading `.{}`",
                            expr_text(base),
                            field.name
                        ));
                }
                let ft = match &bt {
                    Ty::Record(rm, rn) => match self
                        .record_fields(*rm, rn)
                        .into_iter()
                        .find(|(n, _, _)| *n == field.name)
                    {
                        Some((_, t, _)) => t,
                        None => {
                            let names = self
                                .record_fields(*rm, rn)
                                .iter()
                                .map(|(n, _, _)| *n)
                                .collect::<Vec<_>>()
                                .join(", ");
                            self.err(
                                "E0251",
                                field.span,
                                format!("{rn} has no field `{}`", field.name),
                            )
                            .notes
                            .push(format!("fields: {names}"));
                            Ty::Unknown
                        }
                    },
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.err("E0251", field.span, format!("{other} has no fields"));
                        Ty::Unknown
                    }
                };
                self.narrow(ctx, e, ft)
            }
            ExprKind::Index(base, idx) => {
                self.check_expr(ctx, idx, &Ty::Int);
                match self.type_of(ctx, base) {
                    Ty::List(t) => *t,
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.err(
                            "E0250",
                            base.span,
                            format!("only lists can be indexed, found {other}"),
                        );
                        Ty::Unknown
                    }
                }
            }
            ExprKind::Call(callee, args) => self.type_of_call(ctx, e, callee, args),
            ExprKind::Unary(op, inner) => {
                let t = self.type_of(ctx, inner);
                match op {
                    UnOp::Not => {
                        if !matches!(t, Ty::Bool | Ty::Unknown) {
                            self.err(
                                "E0250",
                                inner.span,
                                format!("`not` needs a bool, found {t}"),
                            );
                        }
                        Ty::Bool
                    }
                    UnOp::Neg => {
                        if !t.is_numeric() {
                            self.err(
                                "E0250",
                                inner.span,
                                format!("`-` needs a number, found {t}"),
                            );
                        }
                        if t == Ty::Int { Ty::Int } else { Ty::Num }
                    }
                }
            }
            ExprKind::Binary(op, l, r) => self.type_of_binary(ctx, *op, l, r),
            ExprKind::List(items) => {
                let mut elem = Ty::Unknown;
                for it in items {
                    let t = self.type_of(ctx, it);
                    if elem == Ty::Unknown {
                        elem = t;
                    } else if !assignable(&elem, &t) {
                        if assignable(&t, &elem) {
                            elem = t;
                        } else {
                            self.err(
                                "E0250",
                                it.span,
                                format!(
                                    "list items must have one type: expected {elem}, found {t}"
                                ),
                            );
                        }
                    }
                }
                Ty::List(Box::new(elem))
            }
            ExprKind::Record(fields) => {
                // Without an expected type the record's type is not known yet.
                for (_, v) in fields {
                    self.type_of(ctx, v);
                }
                Ty::Unknown
            }
        }
    }

    /// Strip `?` from a path that was checked against null in an enclosing condition.
    fn narrow(&self, ctx: &FnCtx<'a>, e: &Expr, t: Ty<'a>) -> Ty<'a> {
        if let Ty::Opt(inner) = &t
            && let Some(p) = e.as_path()
            && ctx.nonnull.contains(&p.join("."))
        {
            return (**inner).clone();
        }
        t
    }

    fn type_of_binary(
        &mut self,
        ctx: &mut FnCtx<'a>,
        op: BinOp,
        l: &'a Expr,
        r: &'a Expr,
    ) -> Ty<'a> {
        match op {
            BinOp::And | BinOp::Or => {
                self.check_cond(ctx, l);
                let facts = if op == BinOp::And {
                    nonnull_facts(l)
                } else {
                    vec![]
                };
                let n = facts.len();
                ctx.nonnull.extend(facts);
                self.check_cond(ctx, r);
                ctx.nonnull.truncate(ctx.nonnull.len() - n);
                Ty::Bool
            }
            BinOp::Eq | BinOp::Ne => {
                let lt = self.type_of(ctx, l);
                if lt == Ty::Unknown || lt == Ty::Null {
                    self.type_of(ctx, r);
                } else {
                    // Null is always comparable; check the rest against the left side.
                    if !matches!(r.kind, ExprKind::Null) {
                        let lt = match lt {
                            Ty::Opt(i) => *i,
                            t => t,
                        };
                        self.check_expr(ctx, r, &lt);
                    }
                }
                Ty::Bool
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let lt = self.type_of(ctx, l);
                let rt = self.type_of(ctx, r);
                self.numeric_operand(l, &lt, op);
                self.numeric_operand(r, &rt, op);
                Ty::Bool
            }
            BinOp::Add => {
                let lt = self.type_of(ctx, l);
                let rt = self.type_of(ctx, r);
                match (&lt, &rt) {
                    (Ty::Str, Ty::Str) => Ty::Str,
                    (Ty::List(a), Ty::List(b)) => {
                        if !assignable(a, b) && !assignable(b, a) {
                            self.err("E0250", r.span, format!("cannot join {lt} and {rt}"));
                        }
                        if **a == Ty::Unknown {
                            rt.clone()
                        } else {
                            lt.clone()
                        }
                    }
                    (Ty::Unknown, _) | (_, Ty::Unknown) => Ty::Unknown,
                    _ => {
                        self.numeric_operand(l, &lt, op);
                        self.numeric_operand(r, &rt, op);
                        arith_result(&lt, &rt)
                    }
                }
            }
            BinOp::Sub | BinOp::Mul | BinOp::Div => {
                let lt = self.type_of(ctx, l);
                let rt = self.type_of(ctx, r);
                self.numeric_operand(l, &lt, op);
                self.numeric_operand(r, &rt, op);
                if op == BinOp::Div {
                    Ty::Num
                } else {
                    arith_result(&lt, &rt)
                }
            }
        }
    }

    fn numeric_operand(&mut self, e: &Expr, t: &Ty, op: BinOp) {
        match t {
            Ty::Opt(inner) if inner.is_numeric() => {
                self.warn("W0280", e.span, "this value may be null")
                    .notes
                    .push(format!(
                        "using null with `{}` fails at run time; check `{} != null` first",
                        op_text(op),
                        expr_text(e)
                    ));
            }
            t if t.is_numeric() => {}
            Ty::Null => {
                self.err(
                    "E0250",
                    e.span,
                    format!("`{}` cannot be used with null", op_text(op)),
                );
            }
            t => {
                self.err(
                    "E0250",
                    e.span,
                    format!("`{}` needs numbers, found {t}", op_text(op)),
                );
            }
        }
    }

    fn type_of_call(
        &mut self,
        ctx: &mut FnCtx<'a>,
        e: &'a Expr,
        callee: &'a Expr,
        args: &'a [Expr],
    ) -> Ty<'a> {
        let Some(path) = callee.as_path() else {
            self.err("E0253", callee.span, "only named functions can be called");
            return Ty::Unknown;
        };
        // Built-ins.
        if path.len() == 1 && ctx.lookup(path[0]).is_none() {
            let name = path[0];
            if builtin_fn(name) {
                return self.builtin_call(ctx, e, name, args);
            }
        }
        // prom.aiProvider.* is only valid in a provider declaration.
        if path.first() == Some(&"prom") {
            self.err(
                "E0220",
                callee.span,
                "providers can only be created in a `provider` declaration",
            );
            return Ty::Provider;
        }
        let q = QualName {
            parts: path
                .iter()
                .map(|n| Ident {
                    name: n.to_string(),
                    span: callee.span,
                })
                .collect(),
            span: callee.span,
        };
        let (fm, fd) = match self.resolve(ctx.m, &q) {
            Some((fm, Sym::Fn(fd))) => (fm, fd),
            Some((_, other)) => {
                let kind = other.kind();
                self.err(
                    "E0253",
                    callee.span,
                    format!("`{}` is a {kind}, not a function", q.text()),
                );
                return Ty::Unknown;
            }
            None => {
                self.err(
                    "E0253",
                    callee.span,
                    format!("unknown function `{}`", q.text()),
                );
                for a in args {
                    self.type_of(ctx, a);
                }
                return Ty::Unknown;
            }
        };
        if args.len() != fd.params.len() {
            self.err(
                "E0253",
                e.span,
                format!(
                    "`{}` takes {} argument(s), got {}",
                    q.text(),
                    fd.params.len(),
                    args.len()
                ),
            );
        }
        for (a, p) in args.iter().zip(&fd.params) {
            let pt = self.quiet_type(fm, &p.ty);
            self.check_expr(ctx, a, &pt);
        }
        for a in args.iter().skip(fd.params.len()) {
            self.type_of(ctx, a);
        }
        ctx.calls.push((fm, fd.name.name.as_str()));
        self.quiet_type(fm, &fd.ret)
    }

    fn builtin_call(
        &mut self,
        ctx: &mut FnCtx<'a>,
        e: &'a Expr,
        name: &str,
        args: &'a [Expr],
    ) -> Ty<'a> {
        let want = match name {
            "sum" => 2,
            _ => 1,
        };
        if args.len() != want {
            self.err(
                "E0253",
                e.span,
                format!("`{name}` takes {want} argument(s), got {}", args.len()),
            );
            for a in args {
                self.type_of(ctx, a);
            }
            return Ty::Unknown;
        }
        match name {
            "len" => {
                let t = self.type_of(ctx, &args[0]);
                if !matches!(t, Ty::List(_) | Ty::Str | Ty::Unknown) {
                    self.err(
                        "E0250",
                        args[0].span,
                        format!("`len` needs a list or string, found {t}"),
                    );
                }
                Ty::Int
            }
            "sum" => {
                let t = self.type_of(ctx, &args[0]);
                match (&t, &args[1].kind) {
                    (Ty::List(inner), ExprKind::Str(field)) => {
                        if let Ty::Record(rm, rn) = inner.as_ref() {
                            match self
                                .record_fields(*rm, rn)
                                .into_iter()
                                .find(|(n, _, _)| n == field)
                            {
                                Some((_, ft, _)) if ft.is_numeric() => {}
                                Some((_, ft, _)) => {
                                    self.err(
                                        "E0250",
                                        args[1].span,
                                        format!("field `{field}` is {ft}, not a number"),
                                    );
                                }
                                None => {
                                    self.err(
                                        "E0251",
                                        args[1].span,
                                        format!("{rn} has no field `{field}`"),
                                    );
                                }
                            }
                        }
                    }
                    (Ty::Unknown, ExprKind::Str(_)) => {}
                    (_, ExprKind::Str(_)) => {
                        self.err(
                            "E0250",
                            args[0].span,
                            format!("`sum` needs a list, found {t}"),
                        );
                    }
                    _ => {
                        self.err(
                            "E0250",
                            args[1].span,
                            "the second argument of `sum` is a field name in quotes",
                        );
                    }
                }
                Ty::Num
            }
            "env" => {
                self.check_expr(ctx, &args[0], &Ty::Str);
                Ty::Str
            }
            "file" => {
                self.check_expr(ctx, &args[0], &Ty::Str);
                Ty::Knowledge
            }
            _ => unreachable!(),
        }
    }

    // ----- examples -----

    fn check_examples(&mut self, m: usize) {
        let module: &'a LoadedModule = &self.mods[m];
        for d in &module.ast.decls {
            let Decl::Fn(f) = d else { continue };
            for ex in &f.examples {
                self.check_example(m, f, ex);
            }
        }
    }

    /// Resolve a step reference used in `given`/`path`:
    /// `step`, `fn.step`, or `Alias.fn.step`.
    fn find_step(&self, m: usize, f: &'a FnDecl, q: &QualName) -> Option<StepInfo<'a>> {
        let (fm, fname, sname) = match q.parts.as_slice() {
            [s] => (m, f.name.name.as_str(), s.name.as_str()),
            [fnm, s] => (m, fnm.name.as_str(), s.name.as_str()),
            [alias, fnm, s] => (
                *self.mods[m].imports.get(&alias.name)?,
                fnm.name.as_str(),
                s.name.as_str(),
            ),
            _ => return None,
        };
        let key = self.syms[fm].get_key_value(fname).map(|(k, _)| *k)?;
        self.steps
            .get(&(fm, key))?
            .iter()
            .find(|s| s.name == sname)
            .cloned()
    }

    fn check_example(&mut self, m: usize, f: &'a FnDecl, ex: &'a Example) {
        let mut ctx = self.empty_ctx(m);

        // input
        match &ex.input {
            None => {
                if !f.params.is_empty() {
                    self.err(
                        "E0290",
                        ex.span,
                        format!("example \"{}\" has no `input`", ex.name),
                    );
                }
            }
            Some(Expr {
                kind: ExprKind::Record(fields),
                ..
            }) => {
                let mut seen = HashSet::new();
                for (k, v) in fields {
                    let key = k.text();
                    match f.params.iter().find(|p| p.name.name == key) {
                        Some(p) => {
                            let pt = self.quiet_type(m, &p.ty);
                            self.check_expr(&mut ctx, v, &pt);
                            seen.insert(key);
                        }
                        None => {
                            self.err(
                                "E0290",
                                k.span,
                                format!("`{}` has no parameter `{key}`", f.name.name),
                            );
                        }
                    }
                }
                for p in &f.params {
                    let optional = matches!(p.ty, TypeRef::Optional(..));
                    if !optional && !seen.contains(&p.name.name) {
                        self.err(
                            "E0290",
                            ex.input.as_ref().unwrap().span,
                            format!("`input` is missing parameter `{}`", p.name.name),
                        );
                    }
                }
            }
            Some(other) => {
                self.err(
                    "E0290",
                    other.span,
                    "`input` must be a record of parameter values, like `{ ticket: { ... } }`",
                );
            }
        }

        // given
        if let Some(g) = &ex.given {
            match &g.kind {
                ExprKind::Record(fields) => {
                    for (k, v) in fields {
                        match self.find_step(m, f, k) {
                            Some(step) => {
                                if step.in_loop {
                                    match &v.kind {
                                        ExprKind::List(items) => {
                                            for it in items {
                                                self.check_expr(&mut ctx, it, &step.ty);
                                            }
                                        }
                                        _ => {
                                            self.err("E0294", v.span, format!("step `{}` runs inside a loop; give a list with one value per iteration", k.text()));
                                        }
                                    }
                                } else {
                                    self.check_expr(&mut ctx, v, &step.ty);
                                }
                            }
                            None => {
                                self.err("E0291", k.span, format!("no step `{}` to pin with `given`", k.text()))
                                    .notes
                                    .push("write `step` for this function, or `Module.function.step` for another".into());
                            }
                        }
                    }
                }
                _ => {
                    self.err(
                        "E0291",
                        g.span,
                        "`given` must be a record mapping steps to outputs",
                    );
                }
            }
        }

        // path
        if let Some(path) = &ex.path {
            for q in path {
                if self.find_step(m, f, q).is_none() {
                    self.err(
                        "E0292",
                        q.span,
                        format!("unknown step `{}` in path", q.text()),
                    );
                }
            }
        }

        // fails
        if let Some(fl) = &ex.fails
            && !matches!(fl.kind, ExprKind::Str(_))
        {
            self.err(
                "E0295",
                fl.span,
                "`fails` must be the expected error message in quotes",
            );
        }

        match (&ex.path, &ex.fails) {
            (None, None) => {
                self.err(
                    "E0293",
                    ex.span,
                    format!("example \"{}\" needs a `path` or `fails`", ex.name),
                );
            }
            (Some(_), Some(_)) => {
                self.err(
                    "E0293",
                    ex.span,
                    format!(
                        "example \"{}\" has both `path` and `fails`; use one",
                        ex.name
                    ),
                );
            }
            _ => {}
        }
    }

    // ----- summary -----

    fn summaries(&self) -> Vec<FnSummary> {
        // A function uses AI if it has a step or calls a function that does.
        let mut ai: HashSet<(usize, &str)> = self
            .steps
            .iter()
            .filter(|(_, s)| !s.is_empty())
            .map(|(k, _)| *k)
            .collect();
        loop {
            let before = ai.len();
            for (k, callees) in &self.calls {
                if callees.iter().any(|c| ai.contains(c)) {
                    ai.insert(*k);
                }
            }
            if ai.len() == before {
                break;
            }
        }

        let mut out = vec![];
        for (mi, m) in self.mods.iter().enumerate() {
            for d in &m.ast.decls {
                let Decl::Fn(f) = d else { continue };
                let key = (mi, f.name.name.as_str());
                let steps = self
                    .steps
                    .get(&key)
                    .map(|s| s.iter().map(|s| s.name.to_string()).collect())
                    .unwrap_or_default();
                let offline_examples = f
                    .examples
                    .iter()
                    .filter(|ex| self.example_is_offline(mi, f, ex))
                    .count();
                out.push(FnSummary {
                    module: m.ast.name.name.clone(),
                    name: f.name.name.clone(),
                    steps,
                    uses_ai: ai.contains(&key),
                    examples: f.examples.len(),
                    offline_examples,
                });
            }
        }
        out
    }

    /// An example is offline if every step on its path is pinned by `given`
    /// (or it expects a failure and pins every step of the function).
    fn example_is_offline(&self, m: usize, f: &'a FnDecl, ex: &Example) -> bool {
        let pinned: HashSet<String> = match &ex.given {
            Some(Expr {
                kind: ExprKind::Record(fields),
                ..
            }) => fields
                .iter()
                .map(|(k, _)| canonical_step(m, f, k, self))
                .collect(),
            _ => HashSet::new(),
        };
        match &ex.path {
            Some(path) => path
                .iter()
                .all(|q| pinned.contains(&canonical_step(m, f, q, self))),
            None => {
                let own = self
                    .steps
                    .get(&(m, f.name.name.as_str()))
                    .map(|s| s.as_slice())
                    .unwrap_or(&[]);
                own.iter()
                    .all(|s| pinned.contains(&format!("{m}.{}.{}", f.name.name, s.name)))
            }
        }
    }
}

fn canonical_step(m: usize, f: &FnDecl, q: &QualName, c: &Checker) -> String {
    match q.parts.as_slice() {
        [s] => format!("{m}.{}.{}", f.name.name, s.name),
        [fnm, s] => format!("{m}.{}.{}", fnm.name, s.name),
        [alias, fnm, s] => match c.mods[m].imports.get(&alias.name) {
            Some(t) => format!("{t}.{}.{}", fnm.name, s.name),
            None => q.text(),
        },
        _ => q.text(),
    }
}

fn builtin_type(name: &str) -> Option<Ty<'static>> {
    Some(match name {
        "string" => Ty::Str,
        "int" => Ty::Int,
        "number" => Ty::Num,
        "bool" => Ty::Bool,
        _ => return None,
    })
}

fn builtin_fn(name: &str) -> bool {
    matches!(name, "len" | "sum" | "env" | "file")
}

fn arith_result<'a>(l: &Ty<'a>, r: &Ty<'a>) -> Ty<'a> {
    let strip = |t: &Ty<'a>| match t {
        Ty::Opt(i) => (**i).clone(),
        t => t.clone(),
    };
    if strip(l) == Ty::Int && strip(r) == Ty::Int {
        Ty::Int
    } else {
        Ty::Num
    }
}

/// Paths proven non-null by a condition: `a != null and b.c != null`.
fn nonnull_facts(e: &Expr) -> Vec<String> {
    match &e.kind {
        ExprKind::Binary(BinOp::And, l, r) => {
            let mut v = nonnull_facts(l);
            v.extend(nonnull_facts(r));
            v
        }
        ExprKind::Binary(BinOp::Ne, l, r) => match (&l.kind, &r.kind) {
            (_, ExprKind::Null) => l.as_path().map(|p| vec![p.join(".")]).unwrap_or_default(),
            (ExprKind::Null, _) => r.as_path().map(|p| vec![p.join(".")]).unwrap_or_default(),
            _ => vec![],
        },
        _ => vec![],
    }
}

fn literal_key(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Str(s) => format!("{s:?}"),
        ExprKind::Int(n) => n.to_string(),
        ExprKind::Float(f) => f.to_string(),
        ExprKind::Bool(b) => b.to_string(),
        ExprKind::Null => "null".into(),
        ExprKind::Unary(UnOp::Neg, i) => format!("-{}", literal_key(i)),
        _ => "?".into(),
    }
}

fn expr_text(e: &Expr) -> String {
    e.as_path()
        .map(|p| p.join("."))
        .unwrap_or_else(|| "value".into())
}

fn op_text(op: BinOp) -> &'static str {
    match op {
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::And => "and",
        BinOp::Or => "or",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
    }
}
