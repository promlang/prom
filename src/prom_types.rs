//! Lowering's types and TIR, from `selfhost/lower.prom` (spec/typed.md
//! §6.82, §6.87, §6.93, §6.96).
//!
//! The prom checker, asked with `project.typing`, writes down the type of
//! every value it types (`checked.typing`); `lower.prom` works out from
//! that and the parser's trees the types each flow is lowered with (the
//! type table, the type of every value and `ask`, definite assignment and
//! the joins of the variables) and the TIR of every flow, as bytes
//! (spec/tir-codec.md §9). [`decode`] reads them into the [`Types`] the
//! engines lower with. There is no other lowering since §6.96.
//!
//! Internal: nothing here is part of the language or of `stability.md`.

use crate::ast::*;
use crate::project::Project;
use crate::types::{TypeId, Types};
use crate::value::Value;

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

/// `PROM_LOWER`, read once: lowering is `selfhost/lower.prom`'s alone
/// (spec/typed.md §6.96), so it is `prom` or empty, as when it is not set.
/// `rust` and `compare`, which asked for the lowering in Rust, deleted,
/// and any other value stop the process with exit code 2, saying so,
/// rather than run otherwise than asked.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn check_lower_env() {
    static CHECKED: std::sync::Once = std::sync::Once::new();
    CHECKED.call_once(|| {
        let Some(v) = std::env::var_os("PROM_LOWER") else {
            return;
        };
        let why = match v.to_str() {
            Some("prom") | Some("") => return,
            Some("rust") | Some("compare") => {
                "lowering in Rust is gone: `selfhost/lower.prom` lowers every flow (spec/typed.md §6.96); unset it"
            }
            _ => "it is `prom` (the default) or not set",
        };
        eprintln!("prom: PROM_LOWER is `{}`: {why}", v.to_string_lossy());
        std::process::exit(2)
    });
}

/// Stops the process with exit code 101, saying `e`: a failure of
/// `selfhost/lower.prom`, which comes from prom's own code, never from the
/// user's. In the browser playground, a panic.
#[cfg(target_arch = "wasm32")]
pub(crate) fn lower_failed(e: &str) -> ! {
    panic!("lower.prom: {e}")
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn lower_failed(e: &str) -> ! {
    eprintln!("prom: lower.prom: {e}");
    eprintln!("prom: this is a bug in prom");
    std::process::exit(101)
}

/// The [`Types`] of `p` whose prom checker gave `typing`, worked out by
/// `selfhost/lower.prom`, with the TIR it made of every flow. A failure of
/// lower.prom stops the process, saying why; in the browser playground,
/// it is the error.
#[cfg(target_arch = "wasm32")]
pub(crate) fn types_lowering(p: &Project, typing: &Value) -> Result<Types, String> {
    from_prom(p, typing)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn types_lowering(p: &Project, typing: &Value) -> Result<Types, String> {
    check_lower_env();
    let started = std::time::Instant::now();
    let types = from_prom(p, typing).unwrap_or_else(|e| lower_failed(&e));
    if std::env::var_os("PROM_TYPED_STATS").is_some() {
        eprintln!(
            "typed: lowering's types worked out by lower.prom in {} us",
            started.elapsed().as_micros()
        );
    }
    Ok(types)
}

/// The [`Types`] `selfhost/lower.prom` works out for `p` from `typing`.
pub(crate) fn from_prom(p: &Project, typing: &Value) -> Result<Types, String> {
    decode(p, &prom_bytes(p, typing)?)
}

/// [`from_prom`], with the type of each value of each flow
/// ([`Types::values`]): what `prom fmt` asks for.
pub(crate) fn from_prom_values(p: &Project, typing: &Value) -> Result<Types, String> {
    decode_values(p, &prom_bytes(p, typing)?)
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

/// The magic of the bytes `selfhost/lower.prom` gives
/// (spec/tir-codec.md §9).
const FLOW_TYPES: &str = "prom flow types";

/// The [`Types`] of `p` read from the bytes `selfhost/lower.prom` gives
/// (spec/tir-codec.md §9); why not, when they are not such. The type of
/// each value is not kept ([`decode_values`] keeps them).
pub(crate) fn decode(p: &Project, bytes: &[u8]) -> Result<Types, String> {
    decode_with(p, bytes, false)
}

/// [`decode`], keeping the type of each value of each flow
/// ([`Types::values`]): what `prom fmt` tells a list from text with.
pub(crate) fn decode_values(p: &Project, bytes: &[u8]) -> Result<Types, String> {
    decode_with(p, bytes, true)
}

/// The flows of `p`, in order: each one's module, its declaration and its
/// name.
fn flows_of(p: &Project) -> Vec<(usize, usize, &str)> {
    p.modules
        .iter()
        .enumerate()
        .flat_map(|(m, module)| {
            module
                .decls()
                .decls
                .iter()
                .enumerate()
                .filter_map(move |(d, decl)| match decl {
                    crate::decls::Decl::Flow(f) => Some((m, d, f.name.as_str())),
                    _ => None,
                })
        })
        .collect()
}

fn decode_with(p: &Project, bytes: &[u8], values: bool) -> Result<Types, String> {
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
    let n = types.len();
    let id = |r: &mut Reader| -> Result<TypeId, String> {
        let t = r.u32().ok_or_else(cut)?;
        match (t as usize) < n {
            true => Ok(TypeId(t)),
            false => Err(cut()),
        }
    };
    let flows = flows_of(p);
    if r.len().ok_or_else(cut)? != flows.len() {
        return Err("lower.prom typed another number of flows than the project has".into());
    }
    for &(m, d, name) in &flows {
        if num(&mut r) != Some(m) || num(&mut r) != Some(d) {
            return Err(format!(
                "lower.prom gave the types of another flow than `{name}`"
            ));
        }
        let unsound = r.bool().ok_or_else(cut)?;
        let mut inputs = vec![];
        for _ in 0..r.len().ok_or_else(cut)? {
            let name = r.string().ok_or_else(cut)?;
            inputs.push((name, id(&mut r)?));
        }
        let gives = id(&mut r)?;
        let mut vars = std::collections::BTreeMap::new();
        for _ in 0..r.len().ok_or_else(cut)? {
            let name = r.string().ok_or_else(cut)?;
            vars.insert(name, id(&mut r)?);
        }
        // The variables by number, which the `run`s below name.
        let made = r.len().ok_or_else(cut)?;
        for _ in 0..made {
            r.string().ok_or_else(cut)?;
        }
        // The type of each value, by its number among the flow's values.
        let count = r.len().ok_or_else(cut)?;
        let mut typed = Vec::with_capacity(if values { count } else { 0 });
        for _ in 0..count {
            let at = num(&mut r)
                .and_then(|i| u32::try_from(i).ok())
                .ok_or_else(cut)?;
            let t = id(&mut r)?;
            if values {
                typed.push((at, t));
            }
        }
        // The answer of each `ask`, by its line.
        for _ in 0..r.len().ok_or_else(cut)? {
            num(&mut r).ok_or_else(cut)?;
            id(&mut r)?;
        }
        // The reads that may find their variable without a value.
        let maybe_unset = r.len().ok_or_else(cut)?;
        for _ in 0..maybe_unset {
            num(&mut r).ok_or_else(cut)?;
        }
        // The lists and tables that may have no value where they change.
        for _ in 0..r.len().ok_or_else(cut)? {
            num(&mut r).ok_or_else(cut)?;
        }
        // The variables surely set where each `run` runs.
        for _ in 0..r.len().ok_or_else(cut)? {
            r.bool().ok_or_else(cut)?;
            num(&mut r).ok_or_else(cut)?;
            for _ in 0..r.len().ok_or_else(cut)? {
                if num(&mut r).ok_or_else(cut)? >= made {
                    return Err(cut());
                }
            }
        }
        if values {
            typed.sort_unstable_by_key(|(at, _)| *at);
            types.set_values((m, d), typed.into());
        }
        types.set_flow(
            (m, d),
            crate::types::FlowTypes {
                vars,
                inputs,
                gives: Some(gives),
                maybe_unset,
            },
        );
        if unsound {
            types.set_unsound((m, d));
        }
    }
    // Version 2: the TIR of each flow lower.prom lowered, or why it did
    // not lower the flow (spec/typed.md §6.87).
    if r.len().ok_or_else(cut)? != flows.len() {
        return Err("lower.prom lowered another number of flows than the project has".into());
    }
    for &(m, d, name) in &flows {
        if num(&mut r) != Some(m) || num(&mut r) != Some(d) {
            return Err(format!(
                "lower.prom gave the TIR of another flow than `{name}`"
            ));
        }
        let tir = match r.bool().ok_or_else(cut)? {
            true => {
                let n = r.len().ok_or_else(cut)?;
                Ok(r.bytes(n).ok_or_else(cut)?.into())
            }
            false => Err(r.string().ok_or_else(cut)?.into()),
        };
        types.set_prom_tir((m, d), tir);
    }
    if !r.at_end() {
        return Err(cut());
    }
    Ok(types)
}
