//! The types lowering needs, from the checker written in prom
//! (spec/typed.md §6.56).
//!
//! `selfhost/checker.prom`, asked with `project.typing`, writes down, flow
//! by flow, the type of every value it types, in the order the Rust
//! checker typed them (until prom 0.16), as `typing` (`checked.typing`):
//! for each value where it starts and ends in its file and its type, as the
//! prom checker writes types (`list of text`, `record /billing ticket 3`,
//! `one of 5:12\u{1}yes\u{1}no`, ...); the answer type of each `ask`; the
//! type of each input and of what the flow gives; whether a value that may
//! be missing is used unchecked in it (W0280); and the fields of every
//! record type and option. [`types`] reads that into the [`Types`] the Rust
//! checker recorded, the same calls in the same order, so the table is the
//! same, id for id, as it was then: each value found among the trees of
//! the project by where it starts and ends, each type interned, inner
//! types first, a record's fields after it, and each flow finished
//! ([`Types::finish_flow`]: definite assignment and the joins of its
//! variables, which work on the trees, not on the checker).
//!
//! Internal: nothing here is part of the language or of `stability.md`.

use crate::ast::*;
use crate::project::Project;
use crate::types::{FieldType, Type, TypeId, Types};
use crate::value::Value;
use std::collections::HashMap;

/// How a type is written down (`values.noted` in `selfhost/values.prom`).
const FOUND: i64 = 0;
const CHECKED_AS: i64 = 1;
const ASK: i64 = 2;
const INPUT: i64 = 3;
const GIVES: i64 = 4;

/// The [`Types`] of `p` from what the prom checker gives for it
/// (`checked.typing`), on the trees `p` has now. An error when `typing`
/// is not what the checker gives for these trees (never, but for a bug).
pub(crate) fn types(p: &Project, typing: &Value) -> Result<Types, String> {
    let field = |v: &'_ Value, name: &str| -> Result<Value, String> {
        match v {
            Value::Record(r) => r
                .get(name)
                .cloned()
                .ok_or_else(|| format!("the prom checker's types have no `{name}`")),
            _ => Err("the prom checker's types are not a record".into()),
        }
    };
    let fields = field(typing, "fields")?;
    let options = field(typing, "options")?;
    let variants = field(typing, "variants")?;
    let flows = field(typing, "flows")?;
    let Value::List(flows) = flows else {
        return Err("the prom checker's flows are not a list".into());
    };
    let mut r = Replay {
        p,
        types: Types::default(),
        fields: &fields,
        options: &options,
        variants: &variants,
        by_text: HashMap::new(),
        decls: HashMap::new(),
    };
    // As the Rust checker: about one expression for every 8 bytes of
    // source, and the types typed code needs whatever the program says.
    let bytes: usize = p
        .modules
        .iter()
        .map(|m| p.sources.get(m.file).text().len())
        .sum();
    r.types.reserve(bytes / 8);
    for t in [
        "integer",
        "number",
        "yes/no",
        "text",
        "missing",
        "nothing",
        "unknown",
        "list of unknown",
        "list of text",
        "optional integer",
        "optional number",
    ] {
        r.ty(t)?;
    }
    let mut flows = flows.iter();
    for module in &p.modules {
        let source = p.sources.get(module.file);
        let lines = Lines::of(source.text());
        for d in &module.ast.decls {
            let Decl::Flow(f) = d else { continue };
            let tf = flows
                .next()
                .ok_or("the prom checker typed fewer flows than the project has")?;
            r.flow(source, &lines, f, tf)?;
        }
    }
    if flows.next().is_some() {
        return Err("the prom checker typed more flows than the project has".into());
    }
    Ok(r.types)
}

/// The kind of a value, as the prom checker writes it with how it typed it
/// (`kind_code` in `selfhost/values.prom`): a value and the one it holds
/// may start and end at the same place (`c is not a mark`).
pub(crate) fn kind_code(e: &Expr) -> u8 {
    match &e.kind {
        ExprKind::Int(_) => 1,
        ExprKind::Float(_) => 2,
        ExprKind::Str(_) => 3,
        ExprKind::Bool(_) => 4,
        ExprKind::Missing => 5,
        ExprKind::Var(_) => 6,
        ExprKind::Field(..) => 7,
        ExprKind::Index(..) => 8,
        ExprKind::Call(..) => 9,
        ExprKind::Run(_) => 10,
        ExprKind::Unary(..) => 11,
        ExprKind::Binary(..) => 12,
        ExprKind::OneOf { .. } => 13,
        ExprKind::List(_) => 14,
        ExprKind::NewTable(..) => 15,
        ExprKind::Has(..) => 16,
        ExprKind::Record { .. } => 17,
        ExprKind::Update(..) => 18,
    }
}

/// The lines of a file, to find the byte offset of a line and column (a
/// column counted in characters) as [`crate::span::SourceFile::offset`]
/// does, without counting the characters of a line that has only ASCII.
struct Lines<'t> {
    text: &'t str,
    /// Where each line starts, and whether it is all ASCII.
    starts: Vec<(usize, bool)>,
}

impl<'t> Lines<'t> {
    fn of(text: &'t str) -> Lines<'t> {
        let mut starts = Vec::with_capacity(text.len() / 32 + 1);
        let mut at = 0;
        for line in text.split_inclusive('\n') {
            starts.push((at, line.is_ascii()));
            at += line.len();
        }
        starts.push((at, true));
        Lines { text, starts }
    }

    fn offset(&self, line: usize, col: usize) -> usize {
        let Some(&(start, ascii)) = self.starts.get(line.wrapping_sub(1)) else {
            return self.text.len();
        };
        let col = col.saturating_sub(1);
        let next = self.starts.get(line).map_or(self.text.len(), |s| s.0);
        if ascii && start + col < next {
            return start + col;
        }
        self.text[start..]
            .char_indices()
            .nth(col)
            .map_or(self.text.len(), |(i, _)| start + i)
    }
}

/// A key of [`Places::exact`]: where a value starts, how long it is and its
/// kind, in one word.
fn place_key(start: u32, end: u32, kind: u8) -> u64 {
    (u64::from(start) << 32)
        | (u64::from(end.wrapping_sub(start) & 0x07ff_ffff) << 5)
        | u64::from(kind & 31)
}

/// Hashes [`place_key`]s, which are distinct already.
#[derive(Default)]
struct KeyHasher(u64);

impl std::hash::Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3);
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (n ^ (n >> 29)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_u32(&mut self, n: u32) {
        self.write_u64(u64::from(n));
    }
}

type ByKey = std::hash::BuildHasherDefault<KeyHasher>;

/// Where the values of a flow are, by where they start and end in the file
/// (byte offsets, as their spans) and their kind ([`kind_code`]).
struct Places<'a> {
    exact: HashMap<u64, &'a Expr, ByKey>,
    /// A record written as a block ends at the end of the block, not where
    /// its node ends: records are also found by where they start alone.
    records: HashMap<u32, &'a Expr, ByKey>,
    /// Each `ask`, by the line of its name.
    asks: HashMap<usize, &'a AskStmt>,
}

impl<'a> Places<'a> {
    fn of(source: &crate::span::SourceFile, f: &'a FlowDecl) -> Places<'a> {
        let mut exact = HashMap::with_capacity_and_hasher(64, ByKey::default());
        let mut records = HashMap::with_capacity_and_hasher(8, ByKey::default());
        let mut asks = HashMap::new();
        crate::runtime::tir::walk_stmts(
            &f.body,
            &mut |s| {
                if let Stmt::Ask(a) = s {
                    asks.entry(source.line_col(a.name.span.start as usize).0)
                        .or_insert(a);
                }
            },
            &mut |e| {
                exact
                    .entry(place_key(e.span.start, e.span.end, kind_code(e)))
                    .or_insert(e);
                if matches!(e.kind, ExprKind::Record { .. }) {
                    records.entry(e.span.start).or_insert(e);
                }
            },
        );
        Places {
            exact,
            records,
            asks,
        }
    }

    fn find(&self, start: usize, end: usize, kind: u8) -> Option<&'a Expr> {
        let (start, end) = (start as u32, end as u32);
        match kind {
            17 => self.records.get(&start),
            _ => self.exact.get(&place_key(start, end, kind)),
        }
        .copied()
    }
}

struct Replay<'p, 'v> {
    p: &'p Project,
    types: Types,
    /// `typing.fields`, `typing.options`, `typing.variants`.
    fields: &'v Value,
    options: &'v Value,
    variants: &'v Value,
    /// Each type as the prom checker writes it, interned.
    by_text: HashMap<String, TypeId>,
    /// Each record type and choice declared, by its symbol: the module and
    /// declaration.
    decls: HashMap<String, (usize, usize)>,
}

fn table_get<'v>(v: &'v Value, key: &str) -> Option<&'v Value> {
    match v {
        Value::Table(t) => t.get(key),
        _ => None,
    }
}

fn text_of(v: &Value) -> Result<&str, String> {
    match v {
        Value::Text(t) => Ok(t),
        _ => Err("the prom checker gave a type that is not a text".into()),
    }
}

impl<'p> Replay<'p, '_> {
    /// The types of flow `f` (`typed`, a `typed_flow`), as
    /// `Checker::check_flow` records them.
    fn flow(
        &mut self,
        source: &crate::span::SourceFile,
        lines: &Lines,
        f: &'p FlowDecl,
        typed: &Value,
    ) -> Result<(), String> {
        let Value::Record(rec) = typed else {
            return Err("a flow's types are not a record".into());
        };
        let (Some(Value::List(log)), Some(Value::List(texts))) =
            (rec.get("log"), rec.get("type_texts"))
        else {
            return Err("a flow's types have no log".into());
        };
        let unsound = matches!(rec.get("unsound"), Some(Value::Bool(true)));
        let texts: Vec<&str> = texts.iter().map(text_of).collect::<Result<_, _>>()?;
        // Each type of the flow, once interned: the texts are in the order
        // the log first names them, so they are interned in that order.
        let mut ids: Vec<Option<TypeId>> = vec![None; texts.len()];
        let mut places: Option<Places<'p>> = None;
        let mut inputs = vec![];
        let mut gives = None;
        let int = |v: &Value| match v {
            Value::Int(n) => Ok(*n),
            _ => Err("a flow's log holds what is not an integer".to_string()),
        };
        if log.len() % 3 != 0 {
            return Err(format!("the log of flow `{}` is cut short", f.name.name));
        }
        for entry in log.chunks(3) {
            // `how + 32 * kind + 1024 * type`, then where the value starts
            // and where it ends, each `line * 2^24 + column`
            // (`values.logged`).
            let code = int(&entry[0])?;
            let (how, kind) = (code % 32, ((code % 1024) / 32) as u8);
            let t = ((code / 1024) as usize).wrapping_sub(1);
            let (from, to) = (int(&entry[1])?, int(&entry[2])?);
            let (line, col) = ((from >> 24) as usize, (from & 0xff_ffff) as usize);
            let (end_line, end_col) = ((to >> 24) as usize, (to & 0xff_ffff) as usize);
            let text = *texts
                .get(t)
                .ok_or("a flow's log names a type it does not have")?;
            let mut id_of = |r: &mut Self| -> Result<TypeId, String> {
                match ids[t] {
                    Some(id) => Ok(id),
                    None => {
                        let id = r.ty(text)?;
                        ids[t] = Some(id);
                        Ok(id)
                    }
                }
            };
            match how {
                FOUND | CHECKED_AS => {
                    let places = places.get_or_insert_with(|| Places::of(source, f));
                    let start = lines.offset(line, col);
                    let end = lines.offset(end_line, end_col);
                    let e = places.find(start, end, kind).ok_or_else(|| {
                        format!(
                            "flow `{}`: no value starts at {line}:{col} and ends at {end_line}:{end_col}",
                            f.name.name,
                        )
                    })?;
                    let id = match (&e.kind, how) {
                        (ExprKind::Record { ty: None, fields }, FOUND) if text == "unknown" => {
                            self.structural(fields)
                        }
                        _ => id_of(self)?,
                    };
                    self.types.set_expr(e, id);
                    if text.starts_with("channel of ") {
                        self.types.set_handle(e, crate::types::Handle::Channel);
                    } else if text.starts_with("task of ") {
                        self.types.set_handle(e, crate::types::Handle::Task);
                    } else if text == "listener" {
                        self.types.set_handle(e, crate::types::Handle::Listener);
                    }
                }
                ASK => {
                    let places = places.get_or_insert_with(|| Places::of(source, f));
                    let a = *places.asks.get(&line).ok_or_else(|| {
                        format!("flow `{}`: no `ask` on line {line}", f.name.name)
                    })?;
                    let id = id_of(self)?;
                    self.types.set_ask(a, id);
                }
                INPUT => {
                    let i = f
                        .inputs
                        .get(inputs.len())
                        .ok_or("a flow's log has more inputs than the flow")?;
                    let id = id_of(self)?;
                    inputs.push((i.name.name.clone(), id));
                }
                GIVES => gives = Some(id_of(self)?),
                _ => {
                    return Err(format!(
                        "a flow's log says {how}, which is no way of typing"
                    ));
                }
            }
        }
        if inputs.len() != f.inputs.len() {
            return Err(format!(
                "flow `{}`: its inputs were not all typed",
                f.name.name
            ));
        }
        let gives =
            gives.ok_or_else(|| format!("flow `{}`: what it gives was not typed", f.name.name))?;
        self.types.finish_flow(f, inputs, Some(gives));
        if unsound {
            self.types.set_unsound(f);
        }
        Ok(())
    }

    /// The structural type of a record written without a type and without
    /// a type from context (`Checker::structural`).
    fn structural(&mut self, fields: &[(Ident, Expr)]) -> TypeId {
        let mut out: Vec<(String, TypeId)> = Vec::with_capacity(fields.len());
        for (k, v) in fields {
            let t = match self.types.expr(v) {
                Some(t) => t,
                None => self.types.dyn_type(),
            };
            out.push((k.name.clone(), t));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        self.types.intern(Type::Structural(out.into()))
    }

    /// The [`TypeId`] of a type as the prom checker writes it, interned as
    /// `Checker::type_id` interns the Rust checker's: what it holds first,
    /// a record's fields and a choice's options after it.
    fn ty(&mut self, text: &str) -> Result<TypeId, String> {
        if let Some(&id) = self.by_text.get(text) {
            return Ok(id);
        }
        let id = self.ty_new(text)?;
        self.by_text.insert(text.to_string(), id);
        Ok(id)
    }

    fn ty_new(&mut self, text: &str) -> Result<TypeId, String> {
        let t = match text {
            "text" => Type::Text,
            "bytes" => Type::Bytes,
            "number" => Type::Number,
            "integer" => Type::Integer,
            "yes/no" => Type::YesNo,
            "missing" => Type::Missing,
            "nothing" => Type::Nothing,
            "unknown" => Type::Dyn,
            // An open file (spec/system.md §8.5), a handle: held as a
            // `dyn` value.
            "stream" => Type::Dyn,
            // A child process (spec/system.md §10.2), a handle too.
            "process" => Type::Dyn,
            // A listener (spec/system.md §13), a shared handle.
            "listener" => Type::Dyn,
            // Channels, tasks and shared cells (spec/system.md §12).
            _ if text.starts_with("channel of ")
                || text.starts_with("task of ")
                || text.starts_with("shared cell of ") =>
            {
                Type::Dyn
            }
            _ => {
                if let Some(inner) = text.strip_prefix("list of ") {
                    Type::List(self.ty(inner)?)
                } else if let Some(inner) = text.strip_prefix("table of ") {
                    Type::Table(self.ty(inner)?, Keys::Text)
                } else if let Some(inner) = text.strip_prefix("table by integer of ") {
                    Type::Table(self.ty(inner)?, Keys::Integer)
                } else if let Some(inner) = text.strip_prefix("optional ") {
                    Type::Optional(self.ty(inner)?)
                } else if let Some(inner) = text.strip_prefix("outcome of ") {
                    // spec/system.md §6.2: with its options.
                    let inner = self.ty(inner)?;
                    return Ok(self.types.outcome(inner));
                } else if text == "system problem" {
                    return Ok(self.types.problem());
                } else if text == "folder entry" {
                    return Ok(self.types.builtin(crate::types::Builtin::Entry));
                } else if text == "file details" {
                    return Ok(self.types.builtin(crate::types::Builtin::Details));
                } else if text == "command" {
                    return Ok(self.types.builtin(crate::types::Builtin::Command));
                } else if text == "finished command" {
                    return Ok(self.types.builtin(crate::types::Builtin::Finished));
                } else if text.starts_with("record ") {
                    return self.record(text);
                } else if text.starts_with("choice ") {
                    return self.choice(text);
                } else if let Some(rest) = text.strip_prefix("one of ") {
                    // `one of <line>:<col>`, then each answer after `\u{1}`.
                    let options: Vec<String> =
                        rest.split('\u{1}').skip(1).map(String::from).collect();
                    Type::Choice {
                        decl: None,
                        options: options.into(),
                    }
                } else {
                    return Err(format!(
                        "the prom checker gave the type `{text}`, which is none"
                    ));
                }
            }
        };
        Ok(self.types.intern(t))
    }

    /// The module and declaration of the record type or choice `symbol`
    /// (`record <module> <name> <line>`).
    fn declared(&mut self, symbol: &str) -> Result<(usize, usize), String> {
        if let Some(&at) = self.decls.get(symbol) {
            return Ok(at);
        }
        let bad = || format!("the prom checker named `{symbol}`, which is declared nowhere");
        let mut parts = symbol.rsplitn(3, ' ');
        let line: usize = parts.next().and_then(|l| l.parse().ok()).ok_or_else(bad)?;
        let name = parts.next().ok_or_else(bad)?;
        let rest = parts.next().ok_or_else(bad)?;
        let (kind, module) = rest.split_once(' ').ok_or_else(bad)?;
        let m = self
            .p
            .modules
            .iter()
            .position(|x| x.rel == module)
            .ok_or_else(bad)?;
        let source = self.p.sources.get(self.p.modules[m].file);
        let decls = &self.p.modules[m].ast.decls;
        let named = |d: &Decl| match (kind, d) {
            ("record", Decl::Record(r)) if r.name.name == name => Some(r.name.span),
            ("choice", Decl::Choice(c)) if c.name.name == name => Some(c.name.span),
            _ => None,
        };
        let at = decls
            .iter()
            .position(|d| named(d).is_some_and(|s| source.line_col(s.start as usize).0 == line))
            .or_else(|| decls.iter().position(|d| named(d).is_some()))
            .ok_or_else(bad)?;
        self.decls.insert(symbol.to_string(), (m, at));
        Ok((m, at))
    }

    /// The fields of `key` (a record's symbol, or a choice's and an option
    /// after `\u{1}`), as [`FieldType`]s.
    fn fields_of(&mut self, key: &str) -> Result<Vec<FieldType>, String> {
        let Some(Value::List(list)) = table_get(self.fields, key) else {
            return Ok(vec![]);
        };
        let list: Vec<Value> = list.iter().cloned().collect();
        let mut out = Vec::with_capacity(list.len());
        for f in &list {
            let Value::Record(r) = f else {
                return Err("a field is not a record".into());
            };
            let name = text_of(r.get("name").unwrap_or(&Value::Missing))?.to_string();
            let ty = text_of(r.get("ty").unwrap_or(&Value::Missing))?.to_string();
            let optional = matches!(r.get("optional"), Some(Value::Bool(true)));
            let id = self.ty(&ty)?;
            out.push((name, id, optional));
        }
        Ok(out)
    }

    /// A record type, with its fields (`Checker::record_id`).
    fn record(&mut self, symbol: &str) -> Result<TypeId, String> {
        let (module, decl) = self.declared(symbol)?;
        let id = self.types.intern(Type::Record { module, decl });
        // Kept before its fields: a field may hold the record again.
        self.by_text.insert(symbol.to_string(), id);
        let fields = self.fields_of(symbol)?;
        self.types.set_fields(id, fields);
        Ok(id)
    }

    /// A choice declared, with the fields of its options when they have
    /// some (`Checker::type_id`, `Checker::variant_options`).
    fn choice(&mut self, symbol: &str) -> Result<TypeId, String> {
        let decl = self.declared(symbol)?;
        let options: Vec<String> = match table_get(self.options, symbol) {
            Some(Value::List(l)) => l
                .iter()
                .map(|o| text_of(o).map(String::from))
                .collect::<Result<_, _>>()?,
            _ => vec![],
        };
        let id = self.types.intern(Type::Choice {
            decl: Some(decl),
            options: options.clone().into(),
        });
        self.by_text.insert(symbol.to_string(), id);
        let variant = matches!(table_get(self.variants, symbol), Some(Value::Bool(true)));
        if variant && !self.types.has_variant(id) {
            // Marked first, so that an option holding the choice stops here.
            self.types.set_variant(id, vec![]);
            let mut out = vec![];
            for o in options {
                let fields = self.fields_of(&format!("{symbol}\u{1}{o}"))?;
                out.push((o, fields.into()));
            }
            self.types.set_variant(id, out);
        }
        Ok(id)
    }
}

/// The types lowering takes for the project of an executable made by `prom
/// build` (spec/typed.md §6.58): read from what the prom checker gave when
/// it was built, which the executable carries ([`Shapes::give_typing`]).
/// Also the types of the selfhost programs' project with every tree
/// (`crate::selfhost::whole`), given when prom was built. There is no
/// selfhost program to run again: when they cannot be read (never, but for
/// a bug), the process stops and says why.
///
/// [`Shapes::give_typing`]: crate::runtime::Shapes::give_typing
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn carried(p: &Project) -> Types {
    let read = match p.shapes.take_typing() {
        Some(typing) => types(p, &typing),
        None => Err("the executable carries no types".into()),
    };
    match read {
        Ok(types) => types,
        Err(e) => panic!("the types of the checker written in prom: {e}"),
    }
}

/// Whether two tables of types are the same, id for id, with the same
/// fields and options.
#[cfg(test)]
pub(crate) fn same_table(a: &Types, b: &Types) -> bool {
    a.len() == b.len()
        && (0..a.len()).all(|i| a.get(TypeId(i as u32)) == b.get(TypeId(i as u32)))
        && a.all_fields() == b.all_fields()
        && a.all_variants() == b.all_variants()
}

/// What differs between two tables of types for `p`, `a` (the one wanted)
/// and `b`: of each value, `ask` and flow, at most 20 lines, each where it
/// is.
#[cfg(test)]
pub(crate) fn differences(p: &Project, a: &Types, b: &Types) -> Vec<String> {
    let mut lines = vec![];
    let mut count = 0usize;
    let show = |t: &Types, id: Option<TypeId>| match id {
        Some(id) => t.show(id, p),
        None => "none".to_string(),
    };
    for module in &p.modules {
        let source = p.sources.get(module.file);
        let place = |at: u32| {
            let (l, c) = source.line_col(at as usize);
            format!("{}:{l}:{c}", module.rel)
        };
        for d in &module.ast.decls {
            let Decl::Flow(f) = d else { continue };
            let mut found = vec![];
            let mut asked = vec![];
            crate::runtime::tir::walk_stmts(
                &f.body,
                &mut |s| {
                    if let Stmt::Ask(q) = s {
                        let (x, y) = (show(a, a.ask(q)), show(b, b.ask(q)));
                        if x != y {
                            asked.push(format!(
                                "    {} the answer of `ask {}`: want {x}, got {y}",
                                place(q.name.span.start),
                                q.name.name
                            ));
                        }
                    }
                },
                &mut |e| {
                    let (x, y) = (show(a, a.expr(e)), show(b, b.expr(e)));
                    if x != y {
                        let text = &source.text()[e.span.start as usize..e.span.end as usize];
                        let text: String = text.chars().take(40).collect();
                        found.push(format!(
                            "    {} `{}`: want {x}, got {y}",
                            place(e.span.start),
                            text.replace('\n', " ")
                        ));
                    }
                },
            );
            found.extend(asked);
            let flow = |t: &Types| match t.flow(f) {
                Some(ft) => {
                    let mut s = String::new();
                    for (n, id) in &ft.inputs {
                        s.push_str(&format!(" input {n}: {};", t.show(*id, p)));
                    }
                    for (n, id) in &ft.vars {
                        s.push_str(&format!(" {n}: {};", t.show(*id, p)));
                    }
                    if let Some(g) = ft.gives {
                        s.push_str(&format!(" gives {};", t.show(g, p)));
                    }
                    s.push_str(&format!(
                        " {} read(s) maybe unset; unsound {}",
                        ft.maybe_unset_count(),
                        t.is_unsound(f)
                    ));
                    s
                }
                None => "none".into(),
            };
            let (x, y) = (flow(a), flow(b));
            if x != y {
                found.push(format!(
                    "    flow {}:\n      want:{x}\n      got:{y}",
                    f.name.name
                ));
            }
            count += found.len();
            for line in found {
                if lines.len() < 20 {
                    lines.push(line);
                }
            }
        }
    }
    if count == 0 {
        return vec![];
    }
    vec![format!(
        "  the types ({count} difference{}{}):\n{}",
        if count == 1 { "" } else { "s" },
        if count > lines.len() {
            ", the first 20"
        } else {
            ""
        },
        lines.join("\n")
    )]
}

/// Where lowering takes its types and TIR from (`PROM_LOWER`, spec/typed.md
/// §6.82, §6.91): `selfhost/lower.prom` (`prom`, the default), the
/// lowering in Rust from what the checker gives (`rust`, kept as a way
/// back), or both, stopping on the first difference (`compare`). It says
/// the same of the flows lowered with every value `dyn` (§6.74, §6.93).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum LowerMode {
    Rust,
    Prom,
    Compare,
}

/// `PROM_LOWER`, read once; `prom` when it is not set (or empty); any
/// other value than `prom`, `rust` and `compare` stops the process with
/// exit code 2.
/// In the browser playground, lowering is `selfhost/lower.prom`'s.
#[cfg(target_arch = "wasm32")]
pub(crate) fn lower_mode() -> LowerMode {
    LowerMode::Prom
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn lower_mode() -> LowerMode {
    static MODE: std::sync::OnceLock<LowerMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var_os("PROM_LOWER") {
        None => LowerMode::Prom,
        Some(v) => match v.to_str() {
            Some("prom") | Some("") => LowerMode::Prom,
            Some("rust") => LowerMode::Rust,
            Some("compare") => LowerMode::Compare,
            _ => {
                eprintln!(
                    "prom: PROM_LOWER is `{}`: it is `prom` (the default), `rust` or `compare`",
                    v.to_string_lossy()
                );
                std::process::exit(2)
            }
        },
    })
}

/// Stops the process with exit code 101, saying `e`: with `PROM_LOWER`
/// `prom` (the default) or `compare`, a failure of `selfhost/lower.prom`
/// or a difference, which come from prom's own code, never from the
/// user's. With `prom`, it says how to lower in Rust instead.
#[cfg(target_arch = "wasm32")]
pub(crate) fn lower_failed(e: &str) -> ! {
    panic!("lower.prom: {e}")
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn lower_failed(e: &str) -> ! {
    match lower_mode() {
        LowerMode::Prom => {
            eprintln!("prom: PROM_LOWER=prom: {e}");
            eprintln!("prom: this is a bug in prom; PROM_LOWER=rust lowers in Rust instead");
        }
        _ => eprintln!("prom: PROM_LOWER=compare: {e}"),
    }
    std::process::exit(101)
}

/// The [`Types`] of `p` whose prom checker gave `typing`, from where
/// `PROM_LOWER` says ([`lower_mode`]). With `prom` and `compare`, a
/// failure of `selfhost/lower.prom` or a difference stops the process,
/// saying why: they are there to find one.
#[cfg(target_arch = "wasm32")]
pub(crate) fn types_lowering(p: &Project, typing: &Value) -> Result<Types, String> {
    from_prom(p, typing)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn types_lowering(p: &Project, typing: &Value) -> Result<Types, String> {
    let mode = lower_mode();
    if mode == LowerMode::Rust {
        return types(p, typing);
    }
    let stop = |e: String| -> ! { lower_failed(&e) };
    let stats = std::env::var_os("PROM_TYPED_STATS").is_some();
    let started = std::time::Instant::now();
    let mut from_prom = from_prom(p, typing).unwrap_or_else(|e| stop(e));
    if stats {
        eprintln!(
            "typed: lowering's types worked out by lower.prom in {} us",
            started.elapsed().as_micros()
        );
    }
    // A flow lower.prom left to the Rust lowering is lowered with the
    // types of its variables as Rust works them out. So the project's types
    // are then Rust's, with the TIR lower.prom made of every other flow, as
    // with `compare`, which checks that both agree (spec/typed.md §6.91,
    // step 8). Since §6.93 lower.prom lowers tasks, channels and shared
    // cells too, and no flow of the sweep is left to Rust.
    if mode == LowerMode::Prom && !from_prom.prom_left_any() {
        return Ok(from_prom);
    }
    let started = std::time::Instant::now();
    let mut from_rust = types(p, typing)?;
    if stats {
        eprintln!(
            "typed: lowering's types worked out in Rust in {} us",
            started.elapsed().as_micros()
        );
    }
    if mode == LowerMode::Compare
        && let Err(d) = same_types(p, &from_rust, &from_prom)
    {
        stop(format!(
            "the types lowering takes differ between Rust (want) and lower.prom (got):\n{d}"
        ));
    }
    // The flows lower.prom lowered, compared with those lowered in Rust
    // as each is lowered (spec/typed.md §6.87).
    from_rust.take_prom_tirs(&mut from_prom);
    Ok(from_rust)
}

/// The [`Types`] `selfhost/lower.prom` works out for `p` from `typing`.
pub(crate) fn from_prom(p: &Project, typing: &Value) -> Result<Types, String> {
    decode(p, &prom_bytes(p, typing)?)
}

/// The bytes of [`lower_aside`] being worked out: for the `typing` held at
/// this address, on the thread that works them out.
#[cfg(not(target_arch = "wasm32"))]
type Aside = (usize, std::thread::JoinHandle<Result<Vec<u8>, String>>);

#[cfg(not(target_arch = "wasm32"))]
static ASIDE: std::sync::Mutex<Option<Aside>> = std::sync::Mutex::new(None);

/// Starts working out the bytes `selfhost/lower.prom` gives for `p`, whose
/// check gave `reads` (each module's tokens and tree) and `typing`, on a
/// thread of its own (spec/typed.md §6.91): while the check's thread reads
/// the trees into Rust's, which lowering in prom does not need.
/// [`prom_bytes`] waits for them when it is given that `typing`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn lower_aside(p: &Project, reads: &[Value], typing: &Value) {
    let Value::Record(r) = typing else {
        return;
    };
    if reads.len() != p.modules.len() {
        return;
    }
    let modules: Vec<Value> = p
        .modules
        .iter()
        .zip(reads)
        .map(|(m, read)| {
            let declarations = match read {
                Value::Record(r) => match r.get("tree") {
                    Some(Value::Record(t)) => t.get("declarations").cloned(),
                    _ => None,
                },
                _ => None,
            };
            crate::selfhost::record(vec![
                ("name", Value::text(m.rel.as_str())),
                (
                    "declarations",
                    declarations.unwrap_or_else(|| Value::list(vec![])),
                ),
            ])
        })
        .collect();
    let mut inputs = vec![
        ("modules", Value::list(modules)),
        ("typing", typing.clone()),
    ];
    inputs.extend(lowering_inputs(p));
    let addr = r.addr();
    let work = std::thread::Builder::new()
        .name("prom-lower".into())
        .spawn(move || {
            let started = std::time::Instant::now();
            let out = crate::selfhost::lower_run("types_of", inputs)
                .map_err(|e| format!("lower.prom failed: {e}"))
                .and_then(|out| match out {
                    Value::Bytes(b) => Ok(b.as_slice().to_vec()),
                    _ => Err("lower.prom gave what is not bytes".to_string()),
                });
            if std::env::var_os("PROM_TYPED_STATS").is_some() {
                eprintln!(
                    "typed: lower.prom ran beside the reading of the trees in {} us",
                    started.elapsed().as_micros()
                );
            }
            out
        });
    if let Ok(work) = work {
        *ASIDE.lock().unwrap_or_else(|e| e.into_inner()) = Some((addr, work));
    }
}

/// The bytes `selfhost/lower.prom` gives for `p` and `typing`
/// (spec/tir-codec.md §9).
pub(crate) fn prom_bytes(p: &Project, typing: &Value) -> Result<Vec<u8>, String> {
    // Worked out beside the reading of the trees ([`lower_aside`]).
    #[cfg(not(target_arch = "wasm32"))]
    if let Value::Record(r) = typing {
        let mut aside = ASIDE.lock().unwrap_or_else(|e| e.into_inner());
        if aside.as_ref().is_some_and(|(at, _)| *at == r.addr())
            && let Some((_, work)) = aside.take()
        {
            drop(aside);
            let started = std::time::Instant::now();
            let out = work
                .join()
                .unwrap_or_else(|_| Err("lower.prom panicked".to_string()));
            if std::env::var_os("PROM_TYPED_STATS").is_some() {
                eprintln!(
                    "typed: lower.prom's bytes waited for {} us",
                    started.elapsed().as_micros()
                );
            }
            return out;
        }
    }
    // Worked out by the check already (`lower.check_sources`).
    if let Value::Record(r) = typing
        && let Some(Value::Bytes(b)) = r.get("lowered")
    {
        #[cfg(not(target_arch = "wasm32"))]
        if std::env::var_os("PROM_TYPED_STATS").is_some() {
            eprintln!(
                "typed: lower.prom's {} bytes given by the check",
                b.as_slice().len()
            );
        }
        return Ok(b.as_slice().to_vec());
    }
    let sources: Vec<Value> = p
        .modules
        .iter()
        .map(|m| {
            crate::selfhost::record(vec![
                ("name", Value::text(m.rel.as_str())),
                ("source", Value::text(p.sources.get(m.file).text())),
            ])
        })
        .collect();
    #[cfg(not(target_arch = "wasm32"))]
    let started = std::time::Instant::now();
    let mut inputs = vec![
        ("sources", Value::list(sources)),
        ("typing", typing.clone()),
    ];
    inputs.extend(lowering_inputs(p));
    let out = crate::selfhost::lower_run("flow_types", inputs)
        .map_err(|e| format!("lower.prom failed: {e}"))?;
    let Value::Bytes(b) = out else {
        return Err("lower.prom gave what is not bytes".into());
    };
    #[cfg(not(target_arch = "wasm32"))]
    if std::env::var_os("PROM_TYPED_STATS").is_some() {
        eprintln!(
            "typed: lower.prom ran in {} us and gave {} bytes",
            started.elapsed().as_micros(),
            b.as_slice().len()
        );
    }
    Ok(b.as_slice().to_vec())
}

/// The flows `roots` of `p` (by module and declaration; none: every flow
/// lowering keeps) and every flow they run, in turn, lowered with every
/// value `dyn` by `selfhost/lower.prom`
/// (spec/typed.md §6.93), in the order [`crate::runtime::Runtime`] takes
/// them: each flow's module, its place and its TIR, or why lower.prom did
/// not lower it. With what the prom checker gave of `p`'s types when they
/// were read ([`crate::runtime::Shapes::keep_typing`]), or, when they were
/// not (the project's typed program was taken from its cache), what it
/// gives when it checks `p` again; the files are read by the prom parser
/// again.
pub(crate) fn dynamic_tirs(p: &Project, roots: &[(usize, usize)]) -> Result<DynamicTirs, String> {
    let typing = match p.shapes.lowered_with() {
        Some(typing) => typing,
        #[cfg(target_arch = "wasm32")]
        None => return Err("no types of the prom checker to lower the flows with".into()),
        #[cfg(not(target_arch = "wasm32"))]
        None => {
            let typing = crate::selfhost::typing_of(p)
                .ok_or("the prom checker gave no types to lower the flows with")?;
            p.shapes.keep_typing(typing.clone());
            typing
        }
    };
    let sources: Vec<Value> = p
        .modules
        .iter()
        .map(|m| {
            crate::selfhost::record(vec![
                ("name", Value::text(m.rel.as_str())),
                ("source", Value::text(p.sources.get(m.file).text())),
            ])
        })
        .collect();
    let roots = roots
        .iter()
        .map(|&(m, d)| Value::Int(((m as i64) << 16) | d as i64))
        .collect();
    let mut inputs = vec![
        ("sources", Value::list(sources)),
        ("typing", typing),
        ("roots", Value::list(roots)),
    ];
    inputs.extend(lowering_inputs(p));
    let out = crate::selfhost::lower_run("dynamic_tirs", inputs)
        .map_err(|e| format!("lower.prom failed: {e}"))?;
    let Value::Bytes(b) = out else {
        return Err("lower.prom gave what is not bytes".into());
    };
    read_tirs(b.as_slice())
}

/// Flows lowered by `selfhost/lower.prom`: each one's module, its place
/// and its TIR, or why it was not lowered.
pub(crate) type DynamicTirs = Vec<(usize, usize, Result<Vec<u8>, String>)>;

/// [`DynamicTirs`] from the bytes `selfhost/lower.prom` writes them as
/// (spec/tir-codec.md §9: how many, then for each its module, its place,
/// and 1 with its TIR or 0 with why).
fn read_tirs(bytes: &[u8]) -> Result<DynamicTirs, String> {
    use crate::cache::bytes::Reader;
    let cut = || "the TIR lower.prom gave is cut short".to_string();
    let mut r = Reader::new(bytes);
    let num = |r: &mut Reader| r.uint().and_then(|n| usize::try_from(n).ok());
    let n = r.len().ok_or_else(cut)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let m = num(&mut r).ok_or_else(cut)?;
        let d = num(&mut r).ok_or_else(cut)?;
        let tir = match r.bool().ok_or_else(cut)? {
            true => {
                let n = r.len().ok_or_else(cut)?;
                Ok(r.bytes(n).ok_or_else(cut)?.to_vec())
            }
            false => Err(r.string().ok_or_else(cut)?.to_string()),
        };
        out.push((m, d, tir));
    }
    if !r.at_end() {
        return Err(cut());
    }
    Ok(out)
}

/// What `selfhost/lower.prom` needs of `p` besides its trees and types to
/// lower its flows (spec/typed.md §6.87): the path of each module's file,
/// as a message of the TIR names it, and `max_repeat`.
pub(crate) fn lowering_inputs(p: &Project) -> Vec<(&'static str, Value)> {
    let paths = p
        .modules
        .iter()
        .map(|m| Value::text(p.sources.get(m.file).path.display().to_string().as_str()))
        .collect();
    vec![
        ("paths", Value::list(paths)),
        ("max_repeat", Value::Int(p.config.max_repeat as i64)),
    ]
}

/// What a walk of a flow meets, in order (`walk_stmts`): its lines and
/// its values, each numbered by its place here.
struct Numbered<'a> {
    stmts: Vec<&'a Stmt>,
    exprs: Vec<&'a Expr>,
}

#[cfg(not(target_arch = "wasm32"))]
fn numbered(f: &FlowDecl) -> Numbered<'_> {
    let mut at = Numbered {
        stmts: vec![],
        exprs: vec![],
    };
    at.walk(f);
    at
}

impl<'a> Numbered<'a> {
    /// What a walk of `f` meets, in the room of the last flow walked.
    fn walk(&mut self, f: &'a FlowDecl) {
        let (stmts, exprs) = (&mut self.stmts, &mut self.exprs);
        stmts.clear();
        exprs.clear();
        crate::runtime::tir::walk_stmts(&f.body, &mut |s| stmts.push(s), &mut |e| exprs.push(e));
    }
}

/// The magic of the bytes `selfhost/lower.prom` gives
/// (spec/tir-codec.md §9).
const FLOW_TYPES: &str = "prom flow types";

/// The [`Types`] of `p` read from the bytes `selfhost/lower.prom` gives
/// (spec/tir-codec.md §9); why not, when they are not such.
pub(crate) fn decode(p: &Project, bytes: &[u8]) -> Result<Types, String> {
    use crate::cache::bytes::Reader;
    let mut r = Reader::new(bytes);
    let cut = || "the flow types lower.prom gave are cut short or damaged".to_string();
    if r.str() != Some(FLOW_TYPES) {
        return Err("lower.prom gave bytes that are not flow types".into());
    }
    if r.uint() != Some(2) {
        return Err("lower.prom gave flow types of another version".into());
    }
    // A number that is not a count (a module, a declaration, a node).
    let num = |r: &mut Reader| r.uint().and_then(|n| usize::try_from(n).ok());
    let (mut types, closed) = crate::runtime::tir::keep::read_types(&mut r).ok_or_else(cut)?;
    if closed.iter().any(|c| *c) {
        return Err("lower.prom closed a record type".into());
    }
    if !crate::runtime::tir::keep::types_declared(p, &types) {
        return Err("lower.prom gave types that are not the project's declarations".into());
    }
    // Room for the types of the values, as `types` makes.
    let source: usize = p
        .modules
        .iter()
        .map(|m| p.sources.get(m.file).text().len())
        .sum();
    types.reserve(source / 8);
    let n = types.len();
    let id = |r: &mut Reader, made: usize| -> Result<TypeId, String> {
        let t = r.u32().ok_or_else(cut)?;
        match (t as usize) < made {
            true => Ok(TypeId(t)),
            false => Err(cut()),
        }
    };
    let flows: Vec<(usize, usize, &FlowDecl)> = p
        .modules
        .iter()
        .enumerate()
        .flat_map(|(m, module)| {
            module
                .ast
                .decls
                .iter()
                .enumerate()
                .filter_map(move |(d, decl)| match decl {
                    Decl::Flow(f) => Some((m, d, f)),
                    _ => None,
                })
        })
        .collect();
    if r.len().ok_or_else(cut)? != flows.len() {
        return Err("lower.prom typed another number of flows than the project has".into());
    }
    let mut at = Numbered {
        stmts: vec![],
        exprs: vec![],
    };
    let mut lowered = Vec::with_capacity(flows.len());
    for (m, d, f) in flows {
        lowered.push((m, d, f));
        if num(&mut r) != Some(m) || num(&mut r) != Some(d) {
            return Err(format!(
                "lower.prom gave the types of another flow than `{}`",
                f.name.name
            ));
        }
        at.walk(f);
        let unsound = r.bool().ok_or_else(cut)?;
        let mut inputs = vec![];
        for _ in 0..r.len().ok_or_else(cut)? {
            let name = r.string().ok_or_else(cut)?;
            inputs.push((name, id(&mut r, n)?));
        }
        let gives = id(&mut r, n)?;
        let mut vars = std::collections::BTreeMap::new();
        for _ in 0..r.len().ok_or_else(cut)? {
            let name = r.string().ok_or_else(cut)?;
            vars.insert(name, id(&mut r, n)?);
        }
        let made = (0..r.len().ok_or_else(cut)?)
            .map(|_| r.string().ok_or_else(cut))
            .collect::<Result<Vec<_>, _>>()?;
        let node = |r: &mut Reader, of: usize| -> Result<usize, String> {
            let i = num(r).ok_or_else(cut)?;
            match i < of {
                true => Ok(i),
                false => Err(format!(
                    "lower.prom named a node flow `{}` does not have",
                    f.name.name
                )),
            }
        };
        for _ in 0..r.len().ok_or_else(cut)? {
            let e = at.exprs[node(&mut r, at.exprs.len())?];
            types.set_expr(e, id(&mut r, n)?);
        }
        for _ in 0..r.len().ok_or_else(cut)? {
            let Stmt::Ask(a) = at.stmts[node(&mut r, at.stmts.len())?] else {
                return Err("lower.prom gave the answer of a line that is no `ask`".into());
            };
            types.set_ask(a, id(&mut r, n)?);
        }
        let maybe_unset = (0..r.len().ok_or_else(cut)?)
            .map(|_| node(&mut r, at.exprs.len()).map(|i| at.exprs[i]))
            .collect::<Result<Vec<_>, _>>()?;
        let unset_targets = (0..r.len().ok_or_else(cut)?)
            .map(|_| node(&mut r, at.stmts.len()).map(|i| at.stmts[i]))
            .collect::<Result<Vec<_>, _>>()?;
        let mut runs = vec![];
        for _ in 0..r.len().ok_or_else(cut)? {
            let run = match r.bool().ok_or_else(cut)? {
                false => match at.stmts[node(&mut r, at.stmts.len())?] {
                    Stmt::HandOver { run, .. } => run,
                    _ => return Err("lower.prom gave a `hand over to` that is none".into()),
                },
                true => match &at.exprs[node(&mut r, at.exprs.len())?].kind {
                    ExprKind::Run(run) => run,
                    _ => return Err("lower.prom gave a `run` that is none".into()),
                },
            };
            let set = (0..r.len().ok_or_else(cut)?)
                .map(|_| num(&mut r).ok_or_else(cut))
                .collect::<Result<Vec<_>, _>>()?;
            runs.push((run, set));
        }
        let ft = crate::types::FlowTypes::from_parts(
            vars,
            inputs,
            Some(gives),
            made,
            runs,
            unset_targets,
            maybe_unset,
        )
        .ok_or_else(cut)?;
        types.set_flow(f, ft);
        if unsound {
            types.set_unsound(f);
        }
    }
    // Version 2: the TIR of each flow lower.prom lowered, or why it left
    // the flow to the Rust lowering (spec/typed.md §6.87).
    if r.len().ok_or_else(cut)? != lowered.len() {
        return Err("lower.prom lowered another number of flows than the project has".into());
    }
    for (m, d, f) in lowered {
        if num(&mut r) != Some(m) || num(&mut r) != Some(d) {
            return Err(format!(
                "lower.prom gave the TIR of another flow than `{}`",
                f.name.name
            ));
        }
        let tir = match r.bool().ok_or_else(cut)? {
            true => {
                let n = r.len().ok_or_else(cut)?;
                Ok(r.bytes(n).ok_or_else(cut)?.into())
            }
            false => Err(r.string().ok_or_else(cut)?.into()),
        };
        types.set_prom_tir(f, tir);
    }
    if !r.at_end() {
        return Err(cut());
    }
    Ok(types)
}

#[cfg(not(target_arch = "wasm32"))]
/// Why `b` (from `selfhost/lower.prom`) is not `a` (from Rust), for the
/// project `p`: the first difference, said so it can be found.
pub(crate) fn same_types(p: &Project, a: &Types, b: &Types) -> Result<(), String> {
    if a.len() != b.len() {
        let first = (0..a.len().min(b.len()))
            .find(|&i| a.get(TypeId(i as u32)) != b.get(TypeId(i as u32)))
            .unwrap_or(a.len().min(b.len()));
        return Err(format!(
            "  the tables of types: {} types in Rust, {} in lower.prom; the first that differs is number {first}: {:?} and {:?}",
            a.len(),
            b.len(),
            (first < a.len()).then(|| a.get(TypeId(first as u32))),
            (first < b.len()).then(|| b.get(TypeId(first as u32))),
        ));
    }
    for i in 0..a.len() {
        let t = TypeId(i as u32);
        if a.get(t) != b.get(t) {
            return Err(format!(
                "  type number {i}: {:?} in Rust, {:?} in lower.prom",
                a.get(t),
                b.get(t)
            ));
        }
    }
    if a.all_fields() != b.all_fields() {
        let (x, y) = (a.all_fields(), b.all_fields());
        let at = x
            .iter()
            .zip(&y)
            .position(|(f, g)| f != g)
            .unwrap_or(x.len().min(y.len()));
        return Err(format!(
            "  the fields of the record types: in Rust {:?}, in lower.prom {:?}",
            x.get(at),
            y.get(at)
        ));
    }
    if a.all_variants() != b.all_variants() {
        let (x, y) = (a.all_variants(), b.all_variants());
        let at = x
            .iter()
            .zip(&y)
            .position(|(f, g)| f != g)
            .unwrap_or(x.len().min(y.len()));
        return Err(format!(
            "  the options of the choices with fields: in Rust {:?}, in lower.prom {:?}",
            x.get(at),
            y.get(at)
        ));
    }
    let show = |t: &Types, id: Option<TypeId>| match id {
        Some(id) => t.show(id, p),
        None => "none".to_string(),
    };
    for module in &p.modules {
        let source = p.sources.get(module.file);
        let place = |at: u32| {
            let (l, c) = source.line_col(at as usize);
            format!("{}:{l}:{c}", module.rel)
        };
        for d in &module.ast.decls {
            let Decl::Flow(f) = d else { continue };
            let at = numbered(f);
            for (i, e) in at.exprs.iter().enumerate() {
                if a.expr(e) != b.expr(e) {
                    let text = &source.text()[e.span.start as usize..e.span.end as usize];
                    let text: String = text.chars().take(40).collect();
                    return Err(format!(
                        "  flow `{}`, value number {i} at {} `{}`: {} in Rust, {} in lower.prom",
                        f.name.name,
                        place(e.span.start),
                        text.replace('\n', " "),
                        show(a, a.expr(e)),
                        show(b, b.expr(e)),
                    ));
                }
            }
            for s in &at.stmts {
                if let Stmt::Ask(q) = s
                    && a.ask(q) != b.ask(q)
                {
                    return Err(format!(
                        "  flow `{}`, the answer of `ask {}` at {}: {} in Rust, {} in lower.prom",
                        f.name.name,
                        q.name.name,
                        place(q.name.span.start),
                        show(a, a.ask(q)),
                        show(b, b.ask(q)),
                    ));
                }
            }
            if a.is_unsound(f) != b.is_unsound(f) {
                return Err(format!(
                    "  flow `{}`: W0280 {} in Rust, {} in lower.prom",
                    f.name.name,
                    a.is_unsound(f),
                    b.is_unsound(f)
                ));
            }
            let (x, y) = (a.flow(f), b.flow(f));
            if x == y {
                continue;
            }
            let (Some(x), Some(y)) = (x, y) else {
                return Err(format!(
                    "  flow `{}`: its variables are worked out in {} only",
                    f.name.name,
                    if x.is_some() { "Rust" } else { "lower.prom" }
                ));
            };
            let name = &f.name.name;
            let shown = |t: &Types, v: &[(String, TypeId)]| -> String {
                v.iter()
                    .map(|(n, id)| format!("{n}: {}", t.show(*id, p)))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            if x.inputs != y.inputs {
                return Err(format!(
                    "  flow `{name}`: its inputs are {} in Rust, {} in lower.prom",
                    shown(a, &x.inputs),
                    shown(b, &y.inputs)
                ));
            }
            if x.gives != y.gives {
                return Err(format!(
                    "  flow `{name}`: it gives {} in Rust, {} in lower.prom",
                    show(a, x.gives),
                    show(b, y.gives)
                ));
            }
            if x.vars != y.vars {
                let (vx, vy): (Vec<_>, Vec<_>) = (
                    x.vars.iter().map(|(n, t)| (n.clone(), *t)).collect(),
                    y.vars.iter().map(|(n, t)| (n.clone(), *t)).collect(),
                );
                let at = vx.iter().zip(&vy).position(|(u, v)| u != v).unwrap_or(0);
                return Err(format!(
                    "  flow `{name}`: its variables differ, first at {}: {} in Rust, {} in lower.prom",
                    at,
                    vx.get(at)
                        .map_or("none".into(), |(n, t)| format!("{n}: {}", a.show(*t, p))),
                    vy.get(at)
                        .map_or("none".into(), |(n, t)| format!("{n}: {}", b.show(*t, p))),
                ));
            }
            if x.made_names() != y.made_names() {
                return Err(format!(
                    "  flow `{name}`: its variables are numbered {:?} in Rust, {:?} in lower.prom",
                    x.made_names(),
                    y.made_names()
                ));
            }
            for (i, e) in at.exprs.iter().enumerate() {
                if x.maybe_unset(e) != y.maybe_unset(e) {
                    return Err(format!(
                        "  flow `{name}`, value number {i} at {}: may find its variable without a value: {} in Rust, {} in lower.prom",
                        place(e.span.start),
                        x.maybe_unset(e),
                        y.maybe_unset(e)
                    ));
                }
                if let ExprKind::Run(run) = &e.kind
                    && x.set_at(run) != y.set_at(run)
                {
                    return Err(format!(
                        "  flow `{name}`, the `run` at {}: the variables surely set there are {:?} in Rust, {:?} in lower.prom",
                        place(e.span.start),
                        x.set_at(run),
                        y.set_at(run)
                    ));
                }
            }
            for (i, s) in at.stmts.iter().enumerate() {
                if x.target_maybe_unset(s) != y.target_maybe_unset(s) {
                    return Err(format!(
                        "  flow `{name}`, line number {i}: its list or table may have no value: {} in Rust, {} in lower.prom",
                        x.target_maybe_unset(s),
                        y.target_maybe_unset(s)
                    ));
                }
                if let Stmt::HandOver { run, .. } = s
                    && x.set_at(run) != y.set_at(run)
                {
                    return Err(format!(
                        "  flow `{name}`, `hand over to` (line number {i}): the variables surely set there are {:?} in Rust, {:?} in lower.prom",
                        x.set_at(run),
                        y.set_at(run)
                    ));
                }
            }
            return Err(format!(
                "  flow `{name}`: its types differ (how is not shown)"
            ));
        }
    }
    Ok(())
}
