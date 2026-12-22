//! The types lowering needs, from the checker written in prom
//! (spec/typed.md §6.56).
//!
//! `selfhost/checker.prom`, asked with `project.typing`, writes down, flow
//! by flow, the type of every value it types, in the order the Rust
//! checker (`crate::check`) types them, as `typing` (`checked.typing`):
//! for each value where it starts and ends in its file and its type, as the
//! prom checker writes types (`list of text`, `record /billing ticket 3`,
//! `one of 5:12\u{1}yes\u{1}no`, ...); the answer type of each `ask`; the
//! type of each input and of what the flow gives; whether a value that may
//! be missing is used unchecked in it (W0280); and the fields of every
//! record type and option. [`types`] reads that into the [`Types`] the Rust
//! checker records (`check::types`), the same calls in the same order, so
//! the table is the same, id for id: each value found among the trees of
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
        .map(|m| p.sources.get(m.file).text.len())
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
        let lines = Lines::of(&source.text);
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
fn kind_code(e: &Expr) -> u8 {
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
        ExprKind::NewTable(_) => 15,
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
            "number" => Type::Number,
            "integer" => Type::Integer,
            "yes/no" => Type::YesNo,
            "missing" => Type::Missing,
            "nothing" => Type::Nothing,
            "unknown" => Type::Dyn,
            _ => {
                if let Some(inner) = text.strip_prefix("list of ") {
                    Type::List(self.ty(inner)?)
                } else if let Some(inner) = text.strip_prefix("table of ") {
                    Type::Table(self.ty(inner)?)
                } else if let Some(inner) = text.strip_prefix("optional ") {
                    Type::Optional(self.ty(inner)?)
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

/// The AI of lowering: it never asks.
#[cfg(not(target_arch = "wasm32"))]
struct NoAi;

#[cfg(not(target_arch = "wasm32"))]
impl crate::runtime::Ai for NoAi {
    fn ask(
        &self,
        req: &crate::runtime::AskRequest,
    ) -> Result<crate::runtime::Answer, crate::runtime::Halt> {
        Err(crate::runtime::Halt::Error(format!(
            "lowering asked the AI ({})",
            req.key.step
        )))
    }
}

/// The types lowering takes for the project of an executable made by `prom
/// build` (spec/typed.md §6.58): read from what the prom checker gave when
/// it was built, which the executable carries ([`Shapes::give_typing`]).
/// The executable has no selfhost program to run again: when they cannot
/// be read (never, but for a bug), a debug build stops and says why, and a
/// release build takes the Rust checker's.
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
        Err(e) => {
            if cfg!(debug_assertions) || std::env::var_os("PROM_TYPES_STRICT").is_some() {
                panic!("the types of the checker written in prom: {e}");
            }
            crate::check::types(p)
        }
    }
}

/// `--selfhost=compare` (spec/typed.md §6.56): the types the Rust checker
/// works out for `project` (`check::types`) against those the prom checker
/// gave it (kept by `crate::selfhost::load_typed_then`), then the project
/// lowered with each, the dynamic engines' IR and the typed engines' TIR.
/// Gives what differs, nothing when nothing does, and a line on what was
/// compared. The prom checker's types are kept by the project after.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn compare(project: &mut Project) -> (Vec<String>, String) {
    // What the prom checker gave stays with the project, for `prom build`
    // to carry into the executable (spec/typed.md §6.58).
    let prom = match project.shapes.typing_now().map(|t| types(project, &t)) {
        Some(Ok(t)) => t,
        Some(Err(e)) => return (vec![format!("  the types: {e}")], String::new()),
        None => {
            return (
                vec!["  the types: the prom checker gave none".into()],
                String::new(),
            );
        }
    };
    let rust = crate::check::types(project);
    let n_types = prom.len();
    let mut out = differences(project, &rust, &prom);
    let same_table = same_table(&rust, &prom);
    let dumps = |p: &Project| {
        let rt = crate::runtime::Runtime::new(p, &NoAi);
        let ir = rt.ir_dump();
        let (tir, raw) = rt.tir_compare_dump();
        (ir, tir, raw)
    };
    project.shapes.set_checked(rust);
    let (ir_r, tir_r, raw_r) = dumps(project);
    let rust = project.shapes.take_checked();
    project.shapes.set_checked(prom);
    let (ir_p, tir_p, raw_p) = dumps(project);
    drop(rust);
    for (what, a, b) in [
        ("the IR of the dynamic engines", &ir_r, &ir_p),
        ("the TIR of the typed engines", &tir_r, &tir_p),
    ] {
        if let Some(d) = first_difference(a, b) {
            out.push(format!("  {what}:\n{d}"));
        }
    }
    if same_table && let Some(d) = first_difference(&raw_r, &raw_p) {
        out.push(format!("  the TIR of the typed engines, by type id:\n{d}"));
    }
    if !same_table {
        out.push("  the types: the two tables of types are not the same, id for id".into());
    }
    let flows: usize = project
        .modules
        .iter()
        .map(|m| {
            m.ast
                .decls
                .iter()
                .filter(|d| matches!(d, Decl::Flow(_)))
                .count()
        })
        .sum();
    let lines = |s: &str| s.lines().count();
    let summary = format!(
        "{} type{}, {flows} flow{}, {} lines of IR and {} of TIR",
        n_types,
        if n_types == 1 { "" } else { "s" },
        if flows == 1 { "" } else { "s" },
        lines(&ir_p),
        lines(&tir_p)
    );
    (out, summary)
}

/// Whether two tables of types are the same, id for id, with the same
/// fields and options.
#[cfg(not(target_arch = "wasm32"))]
fn same_table(a: &Types, b: &Types) -> bool {
    a.len() == b.len()
        && (0..a.len()).all(|i| a.get(TypeId(i as u32)) == b.get(TypeId(i as u32)))
        && a.all_fields() == b.all_fields()
        && a.all_variants() == b.all_variants()
}

/// The first line where `a` (Rust's) and `b` (prom's) differ, with the
/// lines around it; `None` when they are the same.
#[cfg(not(target_arch = "wasm32"))]
fn first_difference(a: &str, b: &str) -> Option<String> {
    if a == b {
        return None;
    }
    let (a, b): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let at = (0..a.len().max(b.len()))
        .find(|&i| a.get(i) != b.get(i))
        .unwrap_or(0);
    let around = |lines: &[&str]| {
        let from = at.saturating_sub(4).min(lines.len());
        lines[from..(at + 3).min(lines.len())].join("\n")
    };
    Some(format!(
        "      rust:\n{}\n      prom:\n{}",
        around(&a),
        around(&b)
    ))
}

/// What differs between the types of the Rust checker (`a`) and of the
/// prom checker (`b`) for `p`: of each value, `ask` and flow, at most 20
/// lines, each where it is.
#[cfg(not(target_arch = "wasm32"))]
fn differences(p: &Project, a: &Types, b: &Types) -> Vec<String> {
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
                                "    {} the answer of `ask {}`: rust {x}, prom {y}",
                                place(q.name.span.start),
                                q.name.name
                            ));
                        }
                    }
                },
                &mut |e| {
                    let (x, y) = (show(a, a.expr(e)), show(b, b.expr(e)));
                    if x != y {
                        let text = &source.text[e.span.start as usize..e.span.end as usize];
                        let text: String = text.chars().take(40).collect();
                        found.push(format!(
                            "    {} `{}`: rust {x}, prom {y}",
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
                    "    flow {}:\n      rust:{x}\n      prom:{y}",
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
