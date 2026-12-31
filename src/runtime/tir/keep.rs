//! A typed program as bytes, to keep it between processes (spec/typed.md
//! §6.10): the type table the TIR names, then each flow's TIR as the typed
//! engines run it (ownership explicit and verified), with the signature
//! ownership gave it and whether the checker found its types may not hold
//! (W0280). Each flow's questions are kept as they are written (the type
//! after `answer is`, the documents by name), and what they are told is
//! made again from the project when they are read ([`asks_of_project`]).
//!
//! The type table has no types of expressions or variables (they are found
//! by the addresses of the trees of one process, [`Types`]): only what
//! layouts, schemas and the verifier read. The ids are the ones the TIR
//! names, so the table and the TIR are kept and read back together, never
//! one with another process's other.
//!
//! What is read back is checked before it is used: the table is one
//! [`Types::intern`] could have made ([`Types::from_table`]), every record
//! and choice it names is declared where it says in the project, the flows
//! are the project's flows, in order, each call runs one of them with as
//! many values as it has inputs, and each flow's TIR passes the verifier
//! again, its count balance and the ownership of its calls included
//! ([`super::verify_owned`]). Anything else (bytes cut or changed, another
//! format) gives `None`: a miss.
//!
//! The browser playground only reads a flow's TIR and what is kept apart
//! from it, for the program linked into it (spec/typed.md §6.63): the rest
//! is built there but never used.
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

use super::*;
use crate::cache::bytes::{Reader, Writer};
use crate::types::{Builtin, FieldType, VariantOption};
use std::collections::HashMap;

/// The version of the format; another one is a miss. (The key of an entry
/// names the build of prom too: a prom whose TIR changes never reads one
/// written by another.)
///
/// spec/tir-codec.md is the layout, byte for byte.
pub(crate) const FORMAT: u64 = 6;
/// The tag of [`Inst::Lift`] (format 2).
const LIFT: u8 = 39;
/// The tag of [`Inst::Deep`] (format 2; with how many levels more since
/// format 3).
const DEEP: u8 = 40;
/// The tag of [`Inst::Reserve`] (format 4, which has [`IntOp::Step`] too).
const RESERVE: u8 = 41;
// Format 5: the record types closed (spec/typed.md §6.35), after the table.
// Format 6: the questions of a flow, and whether its ownership is explicit,
// after its TIR (spec/typed.md §6.79): a program that asks is kept too.

/// The flows of a typed program read back ([`decode_flows`]): the TIR of
/// each flow in the order the project declares them, which flows' types may
/// not hold, and the signatures ownership gave them.
pub(crate) struct Flows {
    pub tirs: Vec<Tir>,
    pub unsound: Vec<bool>,
    /// How each runs ([`super::super::tvm::modes`]).
    pub modes: Vec<super::super::tvm::Mode>,
    pub sigs: Signatures,
}

/// The bytes of a typed program: `types`, which record types are closed
/// (`closed`, by [`TypeId`], as [`Layouts::closed`] gives them), and for
/// each flow its TIR, the signature ownership gave it ([`Signatures`]) and
/// whether its types may not hold. `None` when a flow's ownership is not
/// explicit (never, for a program made to run) or a constant cannot be
/// written. A program that asks is kept: its questions' answers by the
/// type written ([`AskInfo::answer_ty`]), their shapes made again when the
/// program is read ([`flows_of_project`]).
pub(crate) fn encode(
    types: &Types,
    closed: &[bool],
    flows: &[(&Tir, bool)],
    sigs: &Signatures,
) -> Option<Vec<u8>> {
    let mut w = Writer::default();
    encode_types(&mut w, types, closed);
    w.len(flows.len());
    for (t, unsound) in flows {
        if !t.owned {
            return None;
        }
        w.len(t.module);
        w.len(t.decl);
        w.bool(*unsound);
        let own = sigs.owned.get(&(t.module, t.decl))?;
        w.len(own.len());
        for &o in own.iter() {
            w.bool(o);
        }
        let mut fw = Writer::default();
        tir(&mut fw, t)?;
        w.len(fw.buf.len());
        w.buf.extend_from_slice(&fw.buf);
    }
    Some(w.buf)
}

/// The type table of the typed program of `bytes` ([`encode`]) for the
/// project `p`, checked as the module says, which record types are closed,
/// and where the flows start in `bytes` ([`decode_flows`]); `None` when it
/// is not one. Read first, and alone: values can be made typed with its
/// layouts while the flows are read.
#[cfg(test)]
pub(crate) fn decode_types(p: &Project, bytes: &[u8]) -> Option<(Types, Vec<bool>, usize)> {
    let (types, closed, at) = decode_types_alone(bytes)?;
    types_declared(p, &types).then_some((types, closed, at))
}

/// [`decode_types`] without the project: the table read, not yet checked
/// against the declarations ([`types_declared`]). The selfhost programs'
/// is read so while their trees are being made (`crate::selfhost`).
pub(crate) fn decode_types_alone(bytes: &[u8]) -> Option<(Types, Vec<bool>, usize)> {
    let mut r = Reader::new(bytes);
    let (types, closed) = read_types(&mut r)?;
    let at = bytes.len() - r.rest().len();
    Some((types, closed, at))
}

/// Writes the type table `types` and which record types are closed
/// (`closed`): the start of [`encode`], and of the program linked into
/// prom (`tvm::linked`, spec/typed.md §6.50).
pub(crate) fn encode_types(w: &mut Writer, types: &Types, closed: &[bool]) {
    w.uint(FORMAT);
    w.len(types.len());
    for i in 0..types.len() {
        ty(w, types.get(TypeId(i as u32)));
    }
    let fields = types.all_fields();
    w.len(fields.len());
    for (t, f) in fields {
        w.uint(t.0.into());
        field_types(w, f);
    }
    let variants = types.all_variants();
    w.len(variants.len());
    for (t, o) in variants {
        w.uint(t.0.into());
        w.len(o.len());
        for (name, f) in o {
            w.str(name);
            field_types(w, f);
        }
    }
    let closed: Vec<u32> = (0..closed.len() as u32)
        .filter(|&i| closed[i as usize])
        .collect();
    w.len(closed.len());
    for t in closed {
        w.uint(t.into());
    }
}

/// The type table [`encode_types`] wrote and which record types are
/// closed, not checked against any project.
pub(crate) fn read_types(r: &mut Reader) -> Option<(Types, Vec<bool>)> {
    if r.uint()? != FORMAT {
        return None;
    }
    let n = r.len()?;
    let mut table = Vec::with_capacity(n);
    for _ in 0..n {
        table.push(read_ty(r)?);
    }
    let mut fields = vec![];
    for _ in 0..r.len()? {
        fields.push((TypeId(r.u32()?), read_field_types(r)?));
    }
    let mut variants = vec![];
    for _ in 0..r.len()? {
        let t = TypeId(r.u32()?);
        let mut o: Vec<VariantOption> = vec![];
        for _ in 0..r.len()? {
            o.push((r.string()?, read_field_types(r)?));
        }
        variants.push((t, o.into_boxed_slice()));
    }
    let types = Types::from_table(table, fields, variants)?;
    let mut closed = vec![false; types.len()];
    for _ in 0..r.len()? {
        *closed.get_mut(r.number()?)? = true;
    }
    Some((types, closed))
}

/// The bytes of `t`'s TIR alone, read back by [`decode_tir`]: for the
/// program linked into prom (`tvm::linked`), whose flows ask nothing;
/// `None` for a flow that asks (its questions' shapes would be made from a
/// project the image does not have), or whose ownership is not explicit.
pub(crate) fn encode_tir(t: &Tir) -> Option<Vec<u8>> {
    if !t.asks.is_empty() || !t.owned {
        return None;
    }
    let mut w = Writer::default();
    tir(&mut w, t)?;
    Some(w.buf)
}

/// The bytes of `t`'s TIR, whatever it holds, ownership explicit or not
/// (the flows of a lowered program lowered with every value `dyn`,
/// [`super::lowered`]); `None` when a constant cannot be written.
pub(crate) fn encode_any_tir(t: &Tir) -> Option<Vec<u8>> {
    let mut w = Writer::default();
    tir(&mut w, t)?;
    Some(w.buf)
}

/// The TIR [`encode_any_tir`] wrote, as flow `decl` of module `module` in
/// a program of `types` types, not verified, with whether each input has a
/// shape ([`shapes_of_project`] makes them).
pub(crate) fn read_any_tir(
    types: usize,
    module: usize,
    decl: usize,
    bytes: &[u8],
) -> Option<(Tir, Box<[bool]>)> {
    read_tir(types, module, decl, bytes)
}

/// The TIR of flow `decl` of module `module` that [`encode_tir`] wrote,
/// not verified, the shapes of its inputs left out ([`Bridge::inputs`]
/// has `None` for each), in a program of `types` types.
pub(crate) fn decode_tir(types: usize, module: usize, decl: usize, bytes: &[u8]) -> Option<Tir> {
    read_tir(types, module, decl, bytes).map(|(t, _)| t)
}

/// Writes what a run on machine code needs of TIR `t` ([`Apart`]): the
/// bytes of a new frame to zero (`zero`) and the instructions at the
/// places `kernel` says (sorted), those its machine code runs through
/// the kernel.
pub(crate) fn encode_apart(w: &mut Writer, t: &Tir, zero: &[(u32, u32)], kernel: &[u32]) {
    regs(w, &t.inputs);
    for &r in &t.inputs {
        w.u8(match t.regs[r as usize].own {
            Own::Bytes => 0,
            Own::Owned => 1,
            Own::Borrowed => 2,
        });
    }
    w.uint(t.gives.0.into());
    w.len(t.texts.len());
    for s in &t.texts {
        w.str(s.as_str());
    }
    w.len(t.lists.len());
    for l in &t.lists {
        regs(w, l);
    }
    w.len(t.unwinds.len());
    for u in &t.unwinds {
        w.len(u.len());
        for part in u.iter() {
            w.uint(part.reg.into());
            w.uint(part.field.into());
        }
    }
    switches(w, &t.switches);
    w.str(&t.bridge.flow);
    w.len(t.bridge.inputs.len());
    for (name, ty, _) in t.bridge.inputs.iter() {
        w.str(name);
        w.uint(ty.0.into());
    }
    w.len(zero.len());
    for &(at, n) in zero {
        w.uint(at.into());
        w.uint(n.into());
    }
    let insts: Vec<&Inst> = t.blocks.iter().flat_map(|b| b.code.iter()).collect();
    w.len(kernel.len());
    for &k in kernel {
        w.uint(k.into());
        inst(w, insts[k as usize]);
    }
}

/// What [`encode_apart`] wrote, in a program of `types` types; `None`
/// when `bytes` are not that.
pub(crate) fn decode_apart(types: usize, bytes: &[u8]) -> Option<Apart> {
    let r = &mut Reader::new(bytes);
    let inputs = read_regs(r)?;
    let mut owns = Vec::with_capacity(inputs.len());
    for _ in 0..inputs.len() {
        owns.push(match r.u8()? {
            0 => Own::Bytes,
            1 => Own::Owned,
            2 => Own::Borrowed,
            _ => return None,
        });
    }
    let ty = |r: &mut Reader| -> Option<TypeId> {
        let t = r.u32()?;
        ((t as usize) < types).then_some(TypeId(t))
    };
    let gives = ty(r)?;
    let n = r.len()?;
    let mut texts = Vec::with_capacity(room(n));
    for _ in 0..n {
        texts.push(Text::from(r.str()?));
    }
    let n = r.len()?;
    let mut lists = Vec::with_capacity(room(n));
    for _ in 0..n {
        lists.push(read_regs(r)?);
    }
    let n = r.len()?;
    let mut unwinds = Vec::with_capacity(room(n));
    for _ in 0..n {
        let k = r.len()?;
        let mut u = Vec::with_capacity(room(k));
        for _ in 0..k {
            u.push(Part {
                reg: r.u32()?,
                field: r.u32()?,
            });
        }
        unwinds.push(u.into_boxed_slice());
    }
    let switches = read_switches(r)?;
    let flow = r.string()?;
    let n = r.len()?;
    let mut bridge = Vec::with_capacity(room(n));
    for _ in 0..n {
        let name = r.string()?;
        bridge.push((name, ty(r)?, None));
    }
    let n = r.len()?;
    let mut zero = Vec::with_capacity(room(n));
    for _ in 0..n {
        zero.push((r.u32()?, r.u32()?));
    }
    let n = r.len()?;
    let mut kernel = Vec::with_capacity(room(n));
    for _ in 0..n {
        kernel.push((r.u32()?, read_inst(r)?));
    }
    if !r.at_end() || !kernel.is_sorted_by_key(|(k, _)| *k) {
        return None;
    }
    Some(Apart {
        inputs,
        owns: owns.into(),
        gives,
        texts: texts.into(),
        lists: lists.into(),
        unwinds: unwinds.into(),
        switches: switches.into(),
        flow,
        bridge: bridge.into(),
        zero: zero.into(),
        kernel: kernel.into(),
    })
}

/// Writes constants (the machine code of a flow linked into prom reads
/// some through its pool, `tvm::tnative`).
#[cfg_attr(not(prom_native), allow(dead_code))]
pub(crate) fn encode_konsts(w: &mut Writer, consts: &[Konst]) -> Option<()> {
    w.len(consts.len());
    for k in consts {
        konst(w, k)?;
    }
    Some(())
}

/// The constants [`encode_konsts`] wrote, of the program linked into prom
/// (made once per process), read where they are in the binary: each text
/// left empty, its string pushed on `texts` with its place among the
/// constants, to be made with the others at once ([`Text::in_binary`],
/// spec/typed.md §6.53).
#[cfg_attr(not(prom_native), allow(dead_code))]
pub(crate) fn decode_konsts_in_binary(
    r: &mut Reader<'static>,
    texts: &mut Vec<(usize, &'static str)>,
) -> Option<Vec<Konst>> {
    let n = r.len()?;
    let mut out = Vec::with_capacity(room(n));
    for i in 0..n {
        out.push(read_konst_as(r, &mut |s| {
            texts.push((i, s));
            Text::from("")
        })?);
    }
    Some(out)
}

/// Whether every record and choice the table `types` names is declared
/// where it says in `p`, and every record type has its fields.
pub(crate) fn types_declared(p: &Project, types: &Types) -> bool {
    for i in 0..types.len() {
        let id = TypeId(i as u32);
        let declared = match types.get(id) {
            Type::Record { module, decl } => {
                matches!(
                    p.modules
                        .get(*module)
                        .and_then(|m| m.decls().decls.get(*decl)),
                    Some(Decl::Record(_))
                ) && types.has_fields(id)
            }
            Type::Choice {
                decl: Some((module, decl)),
                ..
            } => matches!(
                p.modules
                    .get(*module)
                    .and_then(|m| m.decls().decls.get(*decl)),
                Some(Decl::Choice(_))
            ),
            _ => true,
        };
        if !declared {
            return false;
        }
    }
    true
}

/// The flows of a typed program ([`encode`]): `bytes` from where
/// [`decode_types`] says they start, `types` and `layouts` what it read
/// and their layouts. Checked as the module says, and the record types
/// closed in `layouts` are those the flows close (`closed`); `None` when
/// they are not the project's.
pub(crate) fn decode_flows(
    rt: &Runtime,
    types: &Types,
    layouts: &Layouts,
    bytes: &[u8],
) -> Option<Flows> {
    flows_of_project(
        rt,
        types,
        layouts,
        decode_flows_alone(types, layouts, bytes)?,
    )
}

/// The flows of a typed program read and verified without the project
/// ([`decode_flows_alone`]): which flows they say they are, their TIR (the
/// shapes of their inputs left out: [`Bridge::inputs`] has `None` for
/// each), whether each input has a shape, which flows' types may not hold
/// and the signatures ownership gave them. Made into the project's flows by
/// [`flows_of_project`].
pub(crate) struct FlowsAlone {
    want: Vec<(usize, usize)>,
    tirs: Vec<Tir>,
    shaped: Vec<Box<[bool]>>,
    /// Whether each runs branches together (`tvm::runs_together`).
    together: Vec<bool>,
    unsound: Vec<bool>,
    sigs: Signatures,
}

/// [`decode_flows`] without the project: every flow read and verified
/// (the verifier needs only the types, their layouts and the signatures),
/// so that it is done on a thread of its own while the project's trees are
/// made (`tvm::KeptAhead`). What needs the project is checked by
/// [`flows_of_project`].
pub(crate) fn decode_flows_alone(
    types: &Types,
    layouts: &Layouts,
    bytes: &[u8],
) -> Option<FlowsAlone> {
    verify_flows(read_flows(types, bytes)?, types, layouts)
}

/// The flows of a typed program read, not yet verified ([`read_flows`]).
pub(crate) struct FlowsRead {
    want: Vec<(usize, usize)>,
    tirs: Vec<(Tir, Box<[bool]>)>,
    unsound: Vec<bool>,
    sigs: Signatures,
}

/// Reads each flow of a typed program (`bytes` from where
/// [`decode_types`] says they start) on threads, the largest first, without
/// verifying it: that needs the layouts of the types, made meanwhile
/// (`tvm::KeptAhead`); [`verify_flows`] does it.
pub(crate) fn read_flows(types: &Types, bytes: &[u8]) -> Option<FlowsRead> {
    let mut r = Reader::new(bytes);
    let n = r.len()?;
    let mut want = Vec::with_capacity(room(n));
    let mut sigs = Signatures::default();
    let mut unsound = Vec::with_capacity(room(n));
    let mut blobs = Vec::with_capacity(room(n));
    for _ in 0..n {
        let (m, d) = (r.number()?, r.number()?);
        want.push((m, d));
        unsound.push(r.bool()?);
        let mut own = vec![];
        for _ in 0..r.len()? {
            own.push(r.bool()?);
        }
        sigs.owned.insert((m, d), own.into());
        let n = r.len()?;
        blobs.push(r.bytes(n)?);
    }
    if !r.at_end() {
        return None;
    }
    // Each flow read on threads, as lowering makes them, the largest first.
    let mut made: Vec<Option<(Tir, Box<[bool]>)>> = blobs.iter().map(|_| None).collect();
    let cost: Vec<usize> = blobs.iter().map(|b| b.len()).collect();
    par_each_costed(&mut made, &cost, |k, out| {
        let (m, d) = want[k];
        *out = read_tir(types.len(), m, d, blobs[k]);
    });
    Some(FlowsRead {
        want,
        tirs: made.into_iter().collect::<Option<_>>()?,
        unsound,
        sigs,
    })
}

/// The flows read by [`read_flows`], each verified on threads, the largest
/// first (as `Runtime::verify_owned` verifies each), and whether it runs
/// branches together found while it is at hand.
pub(crate) fn verify_flows(
    read: FlowsRead,
    types: &Types,
    layouts: &Layouts,
) -> Option<FlowsAlone> {
    let FlowsRead {
        want,
        tirs: read,
        unsound,
        sigs,
    } = read;
    let cost: Vec<usize> = read.iter().map(|(t, _)| t.blocks.len()).collect();
    // Each flow with whether its inputs have shapes and whether it runs
    // branches together; `None` once the verifier refuses it.
    type Checked = (Tir, Box<[bool]>, bool);
    let mut made: Vec<Option<Checked>> =
        read.into_iter().map(|(t, s)| Some((t, s, false))).collect();
    let shared = super::SharedLayouts(layouts);
    par_each_costed(&mut made, &cost, |_, out| {
        let Some((t, _, together)) = out else { return };
        // A flow of a program to run has its ownership explicit.
        if !t.owned {
            *out = None;
            return;
        }
        match Runtime::verify_one(t, &sigs, types, shared.get()) {
            Ok(()) => *together = super::super::tvm::runs_together(t),
            Err(_) => *out = None,
        }
    });
    let made: Vec<Checked> = made.into_iter().collect::<Option<_>>()?;
    let mut tirs = Vec::with_capacity(made.len());
    let mut shaped = Vec::with_capacity(made.len());
    let mut together = Vec::with_capacity(made.len());
    for (t, s, g) in made {
        tirs.push(t);
        shaped.push(s);
        together.push(g);
    }
    Some(FlowsAlone {
        want,
        tirs,
        shaped,
        together,
        unsound,
        sigs,
    })
}

/// The flows read by [`decode_flows_alone`] as the flows of the project of
/// `rt`: `None` when they are not its flows, in order, a call does not run
/// one of them with a value for each input, an input's shape is not there
/// as it was written, or they do not close the record types `layouts`
/// closes. The shapes of the inputs are made here, the project's own.
pub(crate) fn flows_of_project(
    rt: &Runtime,
    types: &Types,
    layouts: &Layouts,
    alone: FlowsAlone,
) -> Option<Flows> {
    let p = rt.p;
    // The flows of the project a run lowers, in order.
    let want: Vec<(usize, usize)> = p
        .modules
        .iter()
        .enumerate()
        .filter(|&(m, _)| p.lowers(m))
        .flat_map(|(m, module)| {
            module.decls().decls.iter().filter_map(move |d| match d {
                Decl::Flow(f) => Some((m, f.decl)),
                _ => None,
            })
        })
        .collect();
    let FlowsAlone {
        want: read,
        mut tirs,
        shaped,
        together,
        unsound,
        sigs,
    } = alone;
    if read != want {
        return None;
    }
    // Today's shape of each input's type and of each question's answer,
    // made again in this process: the project's own.
    for (t, shaped) in tirs.iter_mut().zip(&shaped) {
        shapes_of_project(rt, types, t, shaped)?;
    }
    // The calls run flows of the project with a value for each input, and
    // give them as each takes them.
    let by_decl: HashMap<(usize, usize), usize> =
        want.iter().enumerate().map(|(k, &w)| (w, k)).collect();
    for t in &tirs {
        for c in &t.calls {
            let g = &tirs[*by_decl.get(&(c.module, c.decl))?];
            if c.args.len() != g.inputs.len()
                || c.owned.len() != g.inputs.len()
                || c.inputs.len() != g.inputs.len()
            {
                return None;
            }
        }
    }
    // The types are closed as these very flows close them: a value they
    // make of a `Value` or widen is never of a closed type.
    let modes = super::super::tvm::modes_of(p, &tirs, &unsound, &together);
    let closed = closed_by(types, &tirs, &modes);
    if (0..types.len()).any(|i| closed[i] != layouts.is_closed(TypeId(i as u32))) {
        return None;
    }
    Some(Flows {
        tirs,
        unsound,
        modes,
        sigs,
    })
}

/// What the bytes of TIR `t` do not hold, made with the project of `rt`
/// as lowering made it: today's shape of each input's type (the project's
/// own, `Runtime::shared_schema`; most are made once, then found), which
/// `shaped` says each input has, and its questions' shapes and documents
/// ([`asks_of_project`]). `None` when an input's shape is not there as it
/// was written.
pub(crate) fn shapes_of_project(
    rt: &Runtime,
    types: &Types,
    t: &mut Tir,
    shaped: &[bool],
) -> Option<()> {
    if t.bridge.inputs.len() != shaped.len() {
        return None;
    }
    for ((_, ty, schema), &has) in t.bridge.inputs.iter_mut().zip(shaped.iter()) {
        let made = crate::typed::schema_of(rt, rt.p, types, *ty);
        if made.is_some() != has {
            return None;
        }
        *schema = made;
    }
    asks_of_project(rt, t);
    Some(())
}

/// A number that is not a count (a module, a declaration, how many
/// times): [`Reader::len`] would refuse one above the bytes left.
trait Number {
    fn number(&mut self) -> Option<usize>;
}

impl Number for Reader<'_> {
    fn number(&mut self) -> Option<usize> {
        usize::try_from(self.uint()?).ok()
    }
}

fn ty(w: &mut Writer, t: &Type) {
    match t {
        Type::Dyn => w.u8(0),
        Type::Integer => w.u8(1),
        Type::Number => w.u8(2),
        Type::YesNo => w.u8(3),
        Type::Text => w.u8(4),
        Type::Bytes => w.u8(13),
        Type::Missing => w.u8(5),
        Type::Nothing => w.u8(6),
        Type::List(i) => {
            w.u8(7);
            w.uint(i.0.into());
        }
        Type::Table(i, Keys::Text) => {
            w.u8(8);
            w.uint(i.0.into());
        }
        Type::Table(i, Keys::Integer) => {
            w.u8(18);
            w.uint(i.0.into());
        }
        Type::Optional(i) => {
            w.u8(9);
            w.uint(i.0.into());
        }
        Type::Record { module, decl } => {
            w.u8(10);
            w.len(*module);
            w.len(*decl);
        }
        Type::Choice { decl, options } => {
            w.u8(11);
            match decl {
                Some((m, d)) => {
                    w.u8(1);
                    w.len(*m);
                    w.len(*d);
                }
                None => w.u8(0),
            }
            w.len(options.len());
            for o in options.iter() {
                w.str(o);
            }
        }
        Type::Outcome(i) => {
            w.u8(14);
            w.uint(i.0.into());
        }
        Type::Builtin(b) => w.u8(match b {
            Builtin::Problem => 15,
            Builtin::Entry => 16,
            Builtin::Details => 17,
            Builtin::Command => 19,
            Builtin::Finished => 20,
        }),
        Type::Structural(f) => {
            w.u8(12);
            w.len(f.len());
            for (name, t) in f.iter() {
                w.str(name);
                w.uint(t.0.into());
            }
        }
    }
}

fn read_ty(r: &mut Reader) -> Option<Type> {
    Some(match r.u8()? {
        0 => Type::Dyn,
        1 => Type::Integer,
        2 => Type::Number,
        3 => Type::YesNo,
        4 => Type::Text,
        13 => Type::Bytes,
        5 => Type::Missing,
        6 => Type::Nothing,
        7 => Type::List(TypeId(r.u32()?)),
        8 => Type::Table(TypeId(r.u32()?), Keys::Text),
        18 => Type::Table(TypeId(r.u32()?), Keys::Integer),
        9 => Type::Optional(TypeId(r.u32()?)),
        14 => Type::Outcome(TypeId(r.u32()?)),
        15 => Type::Builtin(Builtin::Problem),
        16 => Type::Builtin(Builtin::Entry),
        17 => Type::Builtin(Builtin::Details),
        19 => Type::Builtin(Builtin::Command),
        20 => Type::Builtin(Builtin::Finished),
        10 => Type::Record {
            module: r.number()?,
            decl: r.number()?,
        },
        11 => {
            let decl = match r.u8()? {
                0 => None,
                1 => Some((r.number()?, r.number()?)),
                _ => return None,
            };
            let mut options = vec![];
            for _ in 0..r.len()? {
                options.push(r.string()?);
            }
            Type::Choice {
                decl,
                options: options.into(),
            }
        }
        12 => {
            let mut f = vec![];
            for _ in 0..r.len()? {
                f.push((r.string()?, TypeId(r.u32()?)));
            }
            Type::Structural(f.into())
        }
        _ => return None,
    })
}

fn field_types(w: &mut Writer, f: &[FieldType]) {
    w.len(f.len());
    for (name, t, optional) in f {
        w.str(name);
        w.uint(t.0.into());
        w.bool(*optional);
    }
}

fn read_field_types(r: &mut Reader) -> Option<Box<[FieldType]>> {
    let mut f = vec![];
    for _ in 0..r.len()? {
        f.push((r.string()?, TypeId(r.u32()?), r.bool()?));
    }
    Some(f.into())
}

fn switches(w: &mut Writer, switches: &[SwitchInfo]) {
    w.len(switches.len());
    for s in switches {
        w.len(s.cases.len());
        for (case, b) in s.cases.iter() {
            match case {
                Case::Option(o) => {
                    w.u8(0);
                    w.uint((*o).into());
                }
                Case::Text(s) => {
                    w.u8(1);
                    w.str(s.as_str());
                }
            }
            w.uint((*b).into());
        }
        w.uint(s.default.into());
    }
}

fn read_switches(r: &mut Reader) -> Option<Vec<SwitchInfo>> {
    let mut switches = vec![];
    for _ in 0..r.len()? {
        let mut cases = vec![];
        for _ in 0..r.len()? {
            let case = match r.u8()? {
                0 => Case::Option(r.u32()?),
                1 => Case::Text(Text::from(r.str()?)),
                _ => return None,
            };
            cases.push((case, r.u32()?));
        }
        switches.push(SwitchInfo {
            cases: cases.into(),
            default: r.u32()?,
        });
    }
    Some(switches)
}

fn regs(w: &mut Writer, regs: &[Reg]) {
    w.len(regs.len());
    for &g in regs {
        w.uint(g.into());
    }
}

fn read_regs(r: &mut Reader) -> Option<Box<[Reg]>> {
    let n = r.len()?;
    let mut out = Vec::with_capacity(room(n));
    for _ in 0..n {
        out.push(r.u32()?);
    }
    Some(out.into())
}

/// The room to make for `n` items read: `n`, which [`Reader::len`] keeps
/// below the bytes left, but not so much that bytes made up could make
/// the reader take far more memory than they hold before they are found
/// short.
fn room(n: usize) -> usize {
    n.min(1 << 12)
}

/// The registers of the TIR [`encode_tir`] wrote, each where it is in the
/// frame and its type, read from its start without the rest: what a flow
/// linked without its registers apart from its TIR runs with
/// (`tvm::linked`, spec/typed.md §6.96). `None` when the bytes are not
/// such, or a type is not one of the program's `types`.
pub(crate) fn tir_regs(bytes: &[u8], types: usize) -> Option<Vec<(u32, TypeId)>> {
    let r = &mut Reader::new(bytes);
    r.str()?;
    let n = r.len()?;
    let mut out = Vec::with_capacity(room(n));
    for _ in 0..n {
        let ty = r.u32()?;
        if ty as usize >= types {
            return None;
        }
        let at = r.u32()?;
        r.u8()?;
        if r.u8()? == 1 {
            r.str()?;
        }
        r.u8()?;
        out.push((at, TypeId(ty)));
    }
    Some(out)
}

/// `None` when a constant cannot be written.
fn tir(w: &mut Writer, t: &Tir) -> Option<()> {
    w.str(&t.name);
    w.len(t.regs.len());
    for g in &t.regs {
        w.uint(g.ty.0.into());
        w.uint(g.at.into());
        w.u8(match g.role {
            Role::Input => 0,
            Role::Var => 1,
            Role::Present => 2,
            Role::Item => 3,
            Role::Temp => 4,
        });
        match &g.name {
            Some(n) => {
                w.u8(1);
                w.str(n);
            }
            None => w.u8(0),
        }
        w.u8(match g.own {
            Own::Bytes => 0,
            Own::Owned => 1,
            Own::Borrowed => 2,
        });
    }
    w.uint(t.frame.into());
    regs(w, &t.inputs);
    w.uint(t.gives.0.into());
    w.len(t.blocks.len());
    for b in &t.blocks {
        w.len(b.code.len());
        for i in &b.code {
            inst(w, i);
        }
        term(w, &b.end);
        w.len(b.unwind.len());
        for &u in &b.unwind {
            w.uint(u.into());
        }
    }
    w.len(t.consts.len());
    for k in &t.consts {
        konst(w, k)?;
    }
    w.len(t.texts.len());
    for s in &t.texts {
        w.str(s.as_str());
    }
    w.len(t.lists.len());
    for l in &t.lists {
        regs(w, l);
    }
    w.len(t.records.len());
    for rec in &t.records {
        opt_u32(w, rec.option);
        w.len(rec.values.len());
        for v in rec.values.iter() {
            opt_u32(w, *v);
        }
    }
    w.len(t.calls.len());
    for c in &t.calls {
        w.len(c.module);
        w.len(c.decl);
        w.str(&c.flow);
        regs(w, &c.args);
        w.len(c.owned.len());
        for &o in c.owned.iter() {
            w.bool(o);
        }
        w.len(c.inputs.len());
        for i in c.inputs.iter() {
            w.uint(i.0.into());
        }
        w.uint(c.gives.0.into());
        w.uint(c.more.into());
    }
    switches(w, &t.switches);
    w.len(t.togethers.len());
    for branches in &t.togethers {
        w.len(branches.len());
        for &(g, b) in branches.iter() {
            w.uint(g.into());
            w.uint(b.into());
        }
    }
    w.len(t.together_reads.len());
    for l in &t.together_reads {
        regs(w, l);
    }
    w.uint(t.max_repeat);
    w.str(&t.bridge.flow);
    w.len(t.bridge.inputs.len());
    for (name, ty, schema) in t.bridge.inputs.iter() {
        w.str(name);
        w.uint(ty.0.into());
        w.bool(schema.is_some());
    }
    w.uint(t.bridge.gives.0.into());
    w.len(t.reasons.len());
    for (why, n) in &t.reasons {
        w.str(why);
        w.len(*n);
    }
    w.uint(t.dyn_ty.0.into());
    w.len(t.unwinds.len());
    for u in &t.unwinds {
        w.len(u.len());
        for part in u.iter() {
            w.uint(part.reg.into());
            w.uint(part.field.into());
        }
    }
    w.len(t.naive.0);
    w.len(t.naive.1);
    w.len(t.edge_blocks);
    w.uint(t.renamed_from.into());
    // Format 6: the questions, and whether ownership is explicit.
    w.len(t.asks.len());
    for a in &t.asks {
        ask(w, a);
    }
    w.bool(t.owned);
    Some(())
}

/// A question ([`AskInfo`]): its name, prompt, the type of its answer as
/// written (its shape is made again from it, [`flows_of_project`]), the
/// model, the documents by their dotted names (their files are found again
/// in the project that reads it), whether a `when` with `otherwise`
/// follows, the values it is asked about and whether they were given.
fn ask(w: &mut Writer, a: &AskInfo) {
    use crate::decls::codec;
    w.str(&a.name);
    w.str(&a.prompt);
    codec::type_name(w, &a.answer_ty);
    codec::opt_str(w, a.using.as_deref());
    w.len(a.with.len());
    for d in a.with.iter() {
        w.str(&d.name);
    }
    w.bool(a.fallback);
    w.len(a.about.len());
    for (name, r) in a.about.iter() {
        w.str(name);
        w.uint((*r).into());
    }
    w.bool(a.given);
}

fn read_ask(r: &mut Reader) -> Option<AskInfo> {
    use crate::decls::codec;
    let name = r.string()?;
    let prompt = r.string()?;
    let answer_ty = codec::read_type_name(r)?;
    let using = codec::read_opt_str(r)?;
    let n = r.len()?;
    let mut with = Vec::with_capacity(room(n));
    for _ in 0..n {
        with.push(AskDoc {
            name: r.string()?,
            path: None,
        });
    }
    let fallback = r.bool()?;
    let n = r.len()?;
    let mut about = Vec::with_capacity(room(n));
    for _ in 0..n {
        about.push((r.string()?, r.u32()?));
    }
    Some(AskInfo {
        name,
        prompt,
        // Made with the project's declarations ([`asks_of_project`]).
        answer: crate::value::Schema::Any,
        answer_ty,
        using,
        with: with.into(),
        fallback,
        about: about.into(),
        given: r.bool()?,
    })
}

/// The shapes of the answers of `t`'s questions and the files of their
/// documents, made with the project of `rt` as lowering made them
/// ([`Runtime::schema`], [`Runtime::document_path`]): what the bytes of a
/// TIR do not hold ([`read_ask`]).
pub(crate) fn asks_of_project(rt: &Runtime, t: &mut Tir) {
    let m = t.module;
    for a in &mut t.asks {
        a.answer = rt.schema(m, &a.answer_ty);
        for d in a.with.iter_mut() {
            let parts: Vec<String> = d.name.split('.').map(String::from).collect();
            d.path = rt.document_path(m, &parts);
        }
    }
}

/// The TIR of flow `decl` of module `module` from `bytes`, with whether
/// each of its inputs has a shape ([`Bridge::inputs`], left `None` here:
/// [`flows_of_project`] makes them).
fn read_tir(types: usize, module: usize, decl: usize, bytes: &[u8]) -> Option<(Tir, Box<[bool]>)> {
    let r = &mut Reader::new(bytes);
    let name = r.string()?;
    let n = r.len()?;
    let mut regs_ = Vec::with_capacity(room(n));
    for _ in 0..n {
        let ty = TypeId(r.u32()?);
        let at = r.u32()?;
        let role = match r.u8()? {
            0 => Role::Input,
            1 => Role::Var,
            2 => Role::Present,
            3 => Role::Item,
            4 => Role::Temp,
            _ => return None,
        };
        let name = match r.u8()? {
            0 => None,
            1 => Some(r.str()?.into()),
            _ => return None,
        };
        let own = match r.u8()? {
            0 => Own::Bytes,
            1 => Own::Owned,
            2 => Own::Borrowed,
            _ => return None,
        };
        regs_.push(RegInfo {
            ty,
            at,
            role,
            name,
            own,
        });
    }
    let frame = r.u32()?;
    let inputs = read_regs(r)?.into_vec();
    let gives = TypeId(r.u32()?);
    let n = r.len()?;
    let mut blocks = Vec::with_capacity(room(n));
    for _ in 0..n {
        let n = r.len()?;
        let mut code = Vec::with_capacity(room(n));
        for _ in 0..n {
            code.push(read_inst(r)?);
        }
        let end = read_term(r)?;
        let n = r.len()?;
        let mut unwind = Vec::with_capacity(room(n));
        for _ in 0..n {
            unwind.push(r.u32()?);
        }
        blocks.push(Block { code, end, unwind });
    }
    let mut consts = vec![];
    for _ in 0..r.len()? {
        consts.push(read_konst(r)?);
    }
    let mut texts = vec![];
    for _ in 0..r.len()? {
        texts.push(Text::from(r.str()?));
    }
    let mut lists = vec![];
    for _ in 0..r.len()? {
        lists.push(read_regs(r)?);
    }
    let mut records = vec![];
    for _ in 0..r.len()? {
        let option = read_opt_u32(r)?;
        let mut values = vec![];
        for _ in 0..r.len()? {
            values.push(read_opt_u32(r)?);
        }
        records.push(RecordInfo {
            option,
            values: values.into(),
        });
    }
    let mut calls = vec![];
    for _ in 0..r.len()? {
        let module = r.number()?;
        let decl = r.number()?;
        let flow = r.string()?;
        let args = read_regs(r)?;
        let mut owned = vec![];
        for _ in 0..r.len()? {
            owned.push(r.bool()?);
        }
        let mut ins = vec![];
        for _ in 0..r.len()? {
            ins.push(TypeId(r.u32()?));
        }
        let gives = TypeId(r.u32()?);
        let more = r.u32()?;
        calls.push(CallInfo {
            module,
            decl,
            flow,
            args,
            owned: owned.into(),
            inputs: ins.into(),
            gives,
            more,
        });
    }
    let switches = read_switches(r)?;
    let mut togethers = vec![];
    for _ in 0..r.len()? {
        let mut branches = vec![];
        for _ in 0..r.len()? {
            branches.push((r.u32()?, r.u32()?));
        }
        togethers.push(branches.into_boxed_slice());
    }
    let mut together_reads = vec![];
    for _ in 0..r.len()? {
        together_reads.push(read_regs(r)?);
    }
    let max_repeat = r.uint()?;
    let bridge_flow = r.string()?;
    let mut bridge_inputs = vec![];
    let mut shaped = vec![];
    for _ in 0..r.len()? {
        let name = r.string()?;
        let ty = TypeId(r.u32()?);
        if ty.0 as usize >= types {
            return None;
        }
        shaped.push(r.bool()?);
        bridge_inputs.push((name, ty, None));
    }
    let bridge = Bridge {
        flow: bridge_flow,
        inputs: bridge_inputs.into(),
        gives: TypeId(r.u32()?),
    };
    let mut reasons = BTreeMap::new();
    for _ in 0..r.len()? {
        let why = reason(r.str()?);
        reasons.insert(why, r.number()?);
    }
    let dyn_ty = TypeId(r.u32()?);
    let mut unwinds = vec![];
    for _ in 0..r.len()? {
        let mut u = vec![];
        for _ in 0..r.len()? {
            u.push(Part {
                reg: r.u32()?,
                field: r.u32()?,
            });
        }
        unwinds.push(u.into_boxed_slice());
    }
    let naive = (r.number()?, r.number()?);
    let edge_blocks = r.number()?;
    let renamed_from = r.u32()?;
    let n = r.len()?;
    let mut asks = Vec::with_capacity(room(n));
    for _ in 0..n {
        asks.push(read_ask(r)?);
    }
    let owned = r.bool()?;
    if !r.at_end() {
        return None;
    }
    // Every type it names is in the table: what reads a flow's TIR after
    // the verifier (layouts, shapes, the engines) indexes the table by
    // them.
    let in_table = |t: &TypeId| (t.0 as usize) < types;
    let named = [gives, bridge.gives, dyn_ty].into_iter().chain(
        calls
            .iter()
            .flat_map(|c| c.inputs.iter().copied().chain([c.gives])),
    );
    if !named.into_iter().all(|t| in_table(&t)) {
        return None;
    }
    Some((
        Tir {
            module,
            decl,
            name,
            regs: regs_,
            frame,
            inputs,
            gives,
            blocks,
            consts,
            texts,
            lists,
            records,
            calls,
            asks,
            switches,
            togethers,
            together_reads,
            max_repeat,
            bridge,
            reasons,
            dyn_ty,
            owned,
            unwinds,
            naive,
            edge_blocks,
            renamed_from,
        },
        shaped.into(),
    ))
}

/// The reason lowering gave (a text of the program, [`Tir::reasons`]) read
/// back: each kept once per process.
fn reason(s: &str) -> &'static str {
    static KEPT: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(k) = kept.iter().find(|k| **k == s) {
        return k;
    }
    let k: &'static str = Box::leak(s.to_string().into_boxed_str());
    kept.push(k);
    k
}

fn opt_u32(w: &mut Writer, v: Option<u32>) {
    match v {
        Some(v) => {
            w.u8(1);
            w.uint(v.into());
        }
        None => w.u8(0),
    }
}

fn read_opt_u32(r: &mut Reader) -> Option<Option<u32>> {
    match r.u8()? {
        0 => Some(None),
        1 => Some(Some(r.u32()?)),
        _ => None,
    }
}

fn konst(w: &mut Writer, k: &Konst) -> Option<()> {
    match k {
        Konst::Int(n) => {
            w.u8(0);
            w.int(*n);
        }
        Konst::Num(f) => {
            w.u8(1);
            w.f64(*f);
        }
        Konst::Bool(b) => {
            w.u8(2);
            w.bool(*b);
        }
        Konst::Text(s) => {
            w.u8(3);
            w.str(s.as_str());
        }
        Konst::Missing => w.u8(4),
        Konst::Nothing => w.u8(5),
        Konst::Option(o) => {
            w.u8(6);
            w.uint((*o).into());
        }
        Konst::EmptyList => w.u8(7),
        Konst::EmptyTable => w.u8(8),
        Konst::Dyn(v) => {
            w.u8(9);
            let bytes = crate::cache::value_codec::encode(v)?;
            w.len(bytes.len());
            w.buf.extend_from_slice(&bytes);
        }
    }
    Some(())
}

fn read_konst(r: &mut Reader) -> Option<Konst> {
    read_konst_as(r, &mut |s| Text::constant(s))
}

/// [`read_konst`], each text made by `text`.
fn read_konst_as<'a>(r: &mut Reader<'a>, text: &mut impl FnMut(&'a str) -> Text) -> Option<Konst> {
    Some(match r.u8()? {
        0 => Konst::Int(r.int()?),
        1 => Konst::Num(r.f64()?),
        2 => Konst::Bool(r.bool()?),
        3 => Konst::Text(text(r.str()?)),
        4 => Konst::Missing,
        5 => Konst::Nothing,
        6 => Konst::Option(r.u32()?),
        7 => Konst::EmptyList,
        8 => Konst::EmptyTable,
        9 => {
            let n = r.len()?;
            Konst::Dyn(crate::cache::value_codec::decode(r.bytes(n)?)?)
        }
        _ => return None,
    })
}

fn cmp(c: CmpOp) -> u8 {
    match c {
        CmpOp::Eq => 0,
        CmpOp::Ne => 1,
        CmpOp::Lt => 2,
        CmpOp::Le => 3,
        CmpOp::Gt => 4,
        CmpOp::Ge => 5,
    }
}

fn cmp_of(k: u32) -> Option<CmpOp> {
    Some(match k {
        0 => CmpOp::Eq,
        1 => CmpOp::Ne,
        2 => CmpOp::Lt,
        3 => CmpOp::Le,
        4 => CmpOp::Gt,
        5 => CmpOp::Ge,
        _ => return None,
    })
}

fn binop(w: &mut Writer, op: BinOp) {
    w.u8(match op {
        BinOp::Or => 0,
        BinOp::And => 1,
        BinOp::Eq => 2,
        BinOp::Ne => 3,
        BinOp::Lt => 4,
        BinOp::Le => 5,
        BinOp::Gt => 6,
        BinOp::Ge => 7,
        BinOp::Add => 8,
        BinOp::Sub => 9,
        BinOp::Mul => 10,
        BinOp::Div => 11,
    });
}

fn read_binop(r: &mut Reader) -> Option<BinOp> {
    Some(match r.u8()? {
        0 => BinOp::Or,
        1 => BinOp::And,
        2 => BinOp::Eq,
        3 => BinOp::Ne,
        4 => BinOp::Lt,
        5 => BinOp::Le,
        6 => BinOp::Gt,
        7 => BinOp::Ge,
        8 => BinOp::Add,
        9 => BinOp::Sub,
        10 => BinOp::Mul,
        11 => BinOp::Div,
        _ => return None,
    })
}

fn kfn(w: &mut Writer, f: KFn) {
    let (k, arg) = kfn_code(f);
    w.u8(k);
    w.uint(arg.into());
}

/// The number of kernel function `f` and its argument, as kept
/// ([`kfn_of`] gives it back): also how machine code names it to the
/// kernel (`tvm::tnative`).
pub(crate) fn kfn_code(f: KFn) -> (u8, u32) {
    match f {
        KFn::Concat => (0, 0),
        KFn::ListConcat => (1, 0),
        KFn::Keys => (2, 0),
        KFn::Sum(n) => (3, n),
        KFn::ReadFile => (4, 0),
        KFn::First => (5, 0),
        KFn::Last => (6, 0),
        KFn::PartText => (7, 0),
        KFn::PartList => (8, 0),
        KFn::Sort => (9, 0),
        KFn::SortBy(n) => (10, n),
        KFn::Characters => (11, 0),
        KFn::Trim => (12, 0),
        KFn::Lower => (13, 0),
        KFn::Upper => (14, 0),
        KFn::Lines => (15, 0),
        KFn::StartsWith => (16, 0),
        KFn::EndsWith => (17, 0),
        KFn::Contains => (18, 0),
        KFn::Split => (19, 0),
        KFn::Join => (20, 0),
        KFn::TextOf => (21, 0),
        KFn::NumberOf => (22, 0),
        KFn::IntegerOf => (23, 0),
        KFn::IsLetter => (24, 0),
        KFn::IsNumeric => (25, 0),
        KFn::IsMark => (26, 0),
        KFn::Normalize => (27, 0),
        KFn::Decompose => (28, 0),
        KFn::CharacterOf => (29, 0),
        KFn::ListHas => (30, 0),
        KFn::CharacterCode => (31, 0),
        KFn::CharacterCodes => (32, 0),
        KFn::Position => (33, 0),
        KFn::UnsignedText => (34, 0),
        KFn::Hex => (35, 0),
        KFn::BytesOfText => (36, 0),
        KFn::BytesOfList => (37, 0),
        KFn::BytesText => (38, 0),
        KFn::BytesHex => (39, 0),
        KFn::Digest => (40, 0),
        KFn::ByteAt => (41, 0),
        KFn::BytesPart => (42, 0),
        KFn::BytesConcat => (43, 0),
        KFn::BytesStartsWith => (44, 0),
        KFn::BytesEndsWith => (45, 0),
        KFn::BytesContains => (46, 0),
        KFn::BytesPosition => (47, 0),
        KFn::IntAt(k) => (48, k),
        KFn::IntBytes(k) => (49, k),
        KFn::Byte => (50, 0),
        KFn::SetIntAt(k) => (51, k),
        KFn::System(k) => (52, k),
        KFn::OrStop => (53, 0),
        KFn::SetItem => (54, 0),
        KFn::Raw(k) => (55, k),
    }
}

fn read_kfn(r: &mut Reader) -> Option<KFn> {
    let k = r.u8()?;
    let n = r.u32()?;
    kfn_of(k, n)
}

/// The kernel function [`kfn_code`] gives `k` and `n` for.
pub(crate) fn kfn_of(k: u8, n: u32) -> Option<KFn> {
    Some(match k {
        0 => KFn::Concat,
        1 => KFn::ListConcat,
        2 => KFn::Keys,
        3 => KFn::Sum(n),
        4 => KFn::ReadFile,
        5 => KFn::First,
        6 => KFn::Last,
        7 => KFn::PartText,
        8 => KFn::PartList,
        9 => KFn::Sort,
        10 => KFn::SortBy(n),
        11 => KFn::Characters,
        12 => KFn::Trim,
        13 => KFn::Lower,
        14 => KFn::Upper,
        15 => KFn::Lines,
        16 => KFn::StartsWith,
        17 => KFn::EndsWith,
        18 => KFn::Contains,
        19 => KFn::Split,
        20 => KFn::Join,
        21 => KFn::TextOf,
        22 => KFn::NumberOf,
        23 => KFn::IntegerOf,
        24 => KFn::IsLetter,
        25 => KFn::IsNumeric,
        26 => KFn::IsMark,
        27 => KFn::Normalize,
        28 => KFn::Decompose,
        29 => KFn::CharacterOf,
        30 => KFn::ListHas,
        31 => KFn::CharacterCode,
        32 => KFn::CharacterCodes,
        33 => KFn::Position,
        34 => KFn::UnsignedText,
        35 => KFn::Hex,
        36 => KFn::BytesOfText,
        37 => KFn::BytesOfList,
        38 => KFn::BytesText,
        39 => KFn::BytesHex,
        40 => KFn::Digest,
        41 => KFn::ByteAt,
        42 => KFn::BytesPart,
        43 => KFn::BytesConcat,
        44 => KFn::BytesStartsWith,
        45 => KFn::BytesEndsWith,
        46 => KFn::BytesContains,
        47 => KFn::BytesPosition,
        48 => KFn::IntAt(crate::runtime::bytes::IntKind::of_code(n)?.code()),
        49 => KFn::IntBytes(crate::runtime::bytes::IntKind::of_code(n)?.code()),
        50 => KFn::Byte,
        51 => KFn::SetIntAt(crate::runtime::bytes::IntKind::of_code(n)?.code()),
        52 => {
            crate::runtime::system::Op::of_code(n)?;
            KFn::System(n)
        }
        53 => KFn::OrStop,
        54 => KFn::SetItem,
        55 => {
            crate::runtime::raw::Raw::of_code(n)?;
            KFn::Raw(n)
        }
        _ => return None,
    })
}

fn dynop(w: &mut Writer, op: DynOp) {
    let (k, n) = match op {
        DynOp::Field(n) => (0, n),
        DynOp::Index => (1, 0),
        DynOp::Has => (2, 0),
        DynOp::Add => (3, 0),
        DynOp::Arith(b) => {
            w.u8(4);
            binop(w, b);
            return;
        }
        DynOp::Neg => (5, 0),
        DynOp::Cmp(b) => {
            w.u8(6);
            binop(w, b);
            return;
        }
        DynOp::In => (7, 0),
        DynOp::IsText(n) => (8, n),
        DynOp::IsMissing => (9, 0),
        DynOp::Builtin(n) => (10, n),
        DynOp::Record(n) => (11, n),
        DynOp::List => (12, 0),
        DynOp::With(n) => (13, n),
        DynOp::Push(n) => (14, n),
        DynOp::SetEntry(n) => (15, n),
        DynOp::Remove(n) => (16, n),
        DynOp::Input(n) => (17, n),
    };
    w.u8(k);
    w.uint(n.into());
}

fn read_dynop(r: &mut Reader) -> Option<DynOp> {
    let k = r.u8()?;
    match k {
        4 => return Some(DynOp::Arith(read_binop(r)?)),
        6 => return Some(DynOp::Cmp(read_binop(r)?)),
        _ => {}
    }
    let n = r.u32()?;
    Some(match k {
        0 => DynOp::Field(n),
        1 => DynOp::Index,
        2 => DynOp::Has,
        3 => DynOp::Add,
        5 => DynOp::Neg,
        7 => DynOp::In,
        8 => DynOp::IsText(n),
        9 => DynOp::IsMissing,
        10 => DynOp::Builtin(n),
        11 => DynOp::Record(n),
        12 => DynOp::List,
        13 => DynOp::With(n),
        14 => DynOp::Push(n),
        15 => DynOp::SetEntry(n),
        16 => DynOp::Remove(n),
        17 => DynOp::Input(n),
        _ => return None,
    })
}

fn why(w: &mut Writer, y: Why) {
    let (k, n) = match y {
        Why::Value => (0, 0),
        Why::Answer => (1, 0),
        Why::Condition => (2, 0),
        Why::Need(n) => (3, n),
        Why::Input(n) => (4, n),
        Why::Result => (5, 0),
    };
    w.u8(k);
    w.uint(n.into());
}

fn read_why(r: &mut Reader) -> Option<Why> {
    let k = r.u8()?;
    let n = r.u32()?;
    Some(match k {
        0 => Why::Value,
        1 => Why::Answer,
        2 => Why::Condition,
        3 => Why::Need(n),
        4 => Why::Input(n),
        5 => Why::Result,
        _ => return None,
    })
}

/// An instruction: its tag, then its operands in the order they are
/// declared, each a number (yes/no as 0 or 1).
fn inst(w: &mut Writer, i: &Inst) {
    let mut put = |tag: u8, ns: &[u32]| {
        w.u8(tag);
        for &n in ns {
            w.uint(n.into());
        }
    };
    let b = u32::from;
    match *i {
        Inst::Const { dst, k } => put(0, &[dst, k]),
        Inst::Copy { dst, src } => put(1, &[dst, src]),
        Inst::Move { dst, src } => put(2, &[dst, src]),
        Inst::Convert { dst, src, how, mv } => {
            let how = match how {
                Conv::IntToNum => 0,
                Conv::Some => 1,
                Conv::Widen => 2,
            };
            put(3, &[dst, src, how, b(mv)]);
        }
        Inst::Narrow { dst, src, why, mv } => put(4, &[dst, src, why, b(mv)]),
        Inst::ToDyn { dst, src } => put(5, &[dst, src]),
        Inst::FromDyn { dst, src, why: y } => {
            put(6, &[dst, src]);
            why(w, y);
        }
        Inst::Int { op, dst, a, b: bb } => {
            let op = match op {
                IntOp::Add => 0,
                IntOp::Sub => 1,
                IntOp::Mul => 2,
                IntOp::Div => 3,
                IntOp::Rem => 4,
                IntOp::Step => 5,
                IntOp::And => 6,
                IntOp::Or => 7,
                IntOp::Xor => 8,
                IntOp::Shl => 9,
                IntOp::Shr => 10,
                IntOp::Rotl => 11,
                IntOp::Rotr => 12,
                IntOp::WrapAdd => 13,
                IntOp::WrapSub => 14,
                IntOp::WrapMul => 15,
            };
            put(7, &[op, dst, a, bb]);
        }
        Inst::Num { op, dst, a, b: bb } => {
            let op = match op {
                NumOp::Add => 0,
                NumOp::Sub => 1,
                NumOp::Mul => 2,
                NumOp::Div => 3,
            };
            put(8, &[op, dst, a, bb]);
        }
        Inst::Neg { dst, a } => put(9, &[dst, a]),
        Inst::ICmp {
            op,
            exact,
            dst,
            a,
            b: bb,
        } => put(10, &[cmp(op).into(), b(exact), dst, a, bb]),
        Inst::NCmp { op, dst, a, b: bb } => put(11, &[cmp(op).into(), dst, a, bb]),
        Inst::Eq { dst, a, b: bb, ne } => put(12, &[dst, a, bb, b(ne)]),
        Inst::Not { dst, a } => put(13, &[dst, a]),
        Inst::IsMissing { dst, src } => put(14, &[dst, src]),
        Inst::IsOption { dst, src, option } => put(15, &[dst, src, option]),
        Inst::Len { dst, src } => put(16, &[dst, src]),
        Inst::Kernel { f, dst, args } => {
            put(17, &[dst, args]);
            kfn(w, f);
        }
        Inst::Record { dst, rec } => put(18, &[dst, rec]),
        Inst::Field { dst, src, field } => put(19, &[dst, src, field]),
        Inst::Take { dst, src, field } => put(20, &[dst, src, field]),
        Inst::Lift { dst, src, field } => put(LIFT, &[dst, src, field]),
        Inst::Deep { more } => put(DEEP, &[more]),
        Inst::Reserve {
            list,
            lo,
            hi,
            times,
        } => put(RESERVE, &[list, lo, hi, times]),
        Inst::OptionField {
            dst,
            src,
            option,
            field,
            check,
        } => put(21, &[dst, src, option, field, b(check)]),
        Inst::With {
            dst,
            src,
            field,
            val,
            once,
        } => put(22, &[dst, src, field, val, b(once)]),
        Inst::List { dst, items } => put(23, &[dst, items]),
        Inst::Index { dst, list, at } => put(24, &[dst, list, at]),
        Inst::ItemAt { dst, list, at } => put(25, &[dst, list, at]),
        Inst::Push { list, val, once } => put(26, &[list, val, b(once)]),
        Inst::TableGet { dst, table, key } => put(27, &[dst, table, key]),
        Inst::TableHas { dst, table, key } => put(28, &[dst, table, key]),
        Inst::TableSet {
            table,
            key,
            val,
            name,
            once,
        } => put(29, &[table, key, val, name, b(once)]),
        Inst::TableRemove { table, key, once } => put(30, &[table, key, b(once)]),
        Inst::Call { dst, call } => put(31, &[dst, call]),
        Inst::Ask { dst, ask } => put(32, &[dst, ask]),
        Inst::Together { t } => put(33, &[t]),
        Inst::Tick { counter, msg } => put(34, &[counter, msg]),
        Inst::Dyn { op, dst, args } => {
            put(35, &[dst, args]);
            dynop(w, op);
        }
        Inst::Dup { src } => put(36, &[src]),
        Inst::Drop { src } => put(37, &[src]),
        Inst::DropField { src, field } => put(38, &[src, field]),
    }
}

fn read_inst(r: &mut Reader) -> Option<Inst> {
    let tag = r.u8()?;
    let mut n = || r.u32();
    let flag = |v: u32| match v {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    };
    Some(match tag {
        0 => Inst::Const { dst: n()?, k: n()? },
        1 => Inst::Copy {
            dst: n()?,
            src: n()?,
        },
        2 => Inst::Move {
            dst: n()?,
            src: n()?,
        },
        3 => {
            let (dst, src) = (n()?, n()?);
            let how = match n()? {
                0 => Conv::IntToNum,
                1 => Conv::Some,
                2 => Conv::Widen,
                _ => return None,
            };
            Inst::Convert {
                dst,
                src,
                how,
                mv: flag(n()?)?,
            }
        }
        4 => Inst::Narrow {
            dst: n()?,
            src: n()?,
            why: n()?,
            mv: flag(n()?)?,
        },
        5 => Inst::ToDyn {
            dst: n()?,
            src: n()?,
        },
        6 => {
            let (dst, src) = (n()?, n()?);
            Inst::FromDyn {
                dst,
                src,
                why: read_why(r)?,
            }
        }
        7 => {
            let op = match n()? {
                0 => IntOp::Add,
                1 => IntOp::Sub,
                2 => IntOp::Mul,
                3 => IntOp::Div,
                4 => IntOp::Rem,
                5 => IntOp::Step,
                6 => IntOp::And,
                7 => IntOp::Or,
                8 => IntOp::Xor,
                9 => IntOp::Shl,
                10 => IntOp::Shr,
                11 => IntOp::Rotl,
                12 => IntOp::Rotr,
                13 => IntOp::WrapAdd,
                14 => IntOp::WrapSub,
                15 => IntOp::WrapMul,
                _ => return None,
            };
            Inst::Int {
                op,
                dst: n()?,
                a: n()?,
                b: n()?,
            }
        }
        8 => {
            let op = match n()? {
                0 => NumOp::Add,
                1 => NumOp::Sub,
                2 => NumOp::Mul,
                3 => NumOp::Div,
                _ => return None,
            };
            Inst::Num {
                op,
                dst: n()?,
                a: n()?,
                b: n()?,
            }
        }
        9 => Inst::Neg { dst: n()?, a: n()? },
        10 => {
            let op = cmp_of(n()?)?;
            Inst::ICmp {
                op,
                exact: flag(n()?)?,
                dst: n()?,
                a: n()?,
                b: n()?,
            }
        }
        11 => {
            let op = cmp_of(n()?)?;
            Inst::NCmp {
                op,
                dst: n()?,
                a: n()?,
                b: n()?,
            }
        }
        12 => Inst::Eq {
            dst: n()?,
            a: n()?,
            b: n()?,
            ne: flag(n()?)?,
        },
        13 => Inst::Not { dst: n()?, a: n()? },
        14 => Inst::IsMissing {
            dst: n()?,
            src: n()?,
        },
        15 => Inst::IsOption {
            dst: n()?,
            src: n()?,
            option: n()?,
        },
        16 => Inst::Len {
            dst: n()?,
            src: n()?,
        },
        17 => {
            let (dst, args) = (n()?, n()?);
            Inst::Kernel {
                f: read_kfn(r)?,
                dst,
                args,
            }
        }
        18 => Inst::Record {
            dst: n()?,
            rec: n()?,
        },
        19 => Inst::Field {
            dst: n()?,
            src: n()?,
            field: n()?,
        },
        20 => Inst::Take {
            dst: n()?,
            src: n()?,
            field: n()?,
        },
        21 => Inst::OptionField {
            dst: n()?,
            src: n()?,
            option: n()?,
            field: n()?,
            check: flag(n()?)?,
        },
        22 => Inst::With {
            dst: n()?,
            src: n()?,
            field: n()?,
            val: n()?,
            once: flag(n()?)?,
        },
        23 => Inst::List {
            dst: n()?,
            items: n()?,
        },
        24 => Inst::Index {
            dst: n()?,
            list: n()?,
            at: n()?,
        },
        25 => Inst::ItemAt {
            dst: n()?,
            list: n()?,
            at: n()?,
        },
        26 => Inst::Push {
            list: n()?,
            val: n()?,
            once: flag(n()?)?,
        },
        27 => Inst::TableGet {
            dst: n()?,
            table: n()?,
            key: n()?,
        },
        28 => Inst::TableHas {
            dst: n()?,
            table: n()?,
            key: n()?,
        },
        29 => Inst::TableSet {
            table: n()?,
            key: n()?,
            val: n()?,
            name: n()?,
            once: flag(n()?)?,
        },
        30 => Inst::TableRemove {
            table: n()?,
            key: n()?,
            once: flag(n()?)?,
        },
        31 => Inst::Call {
            dst: n()?,
            call: n()?,
        },
        32 => Inst::Ask {
            dst: n()?,
            ask: n()?,
        },
        33 => Inst::Together { t: n()? },
        34 => Inst::Tick {
            counter: n()?,
            msg: n()?,
        },
        35 => {
            let (dst, args) = (n()?, n()?);
            Inst::Dyn {
                op: read_dynop(r)?,
                dst,
                args,
            }
        }
        36 => Inst::Dup { src: n()? },
        37 => Inst::Drop { src: n()? },
        38 => Inst::DropField {
            src: n()?,
            field: n()?,
        },
        DEEP => Inst::Deep { more: n()? },
        RESERVE => Inst::Reserve {
            list: n()?,
            lo: n()?,
            hi: n()?,
            times: n()?,
        },
        LIFT => Inst::Lift {
            dst: n()?,
            src: n()?,
            field: n()?,
        },
        _ => return None,
    })
}

fn term(w: &mut Writer, t: &Term) {
    let mut put = |tag: u8, ns: &[u32]| {
        w.u8(tag);
        for &n in ns {
            w.uint(n.into());
        }
    };
    match *t {
        Term::Jmp(b) => put(0, &[b]),
        Term::Br { cond, t, f } => put(1, &[cond, t, f]),
        Term::Switch { src, table } => put(2, &[src, table]),
        Term::Ret { src } => put(3, &[src]),
        Term::Yield { src } => put(4, &[src]),
        Term::Stop { src } => put(5, &[src]),
        Term::Fail { msg } => put(6, &[msg]),
        Term::NoMatch { src } => put(7, &[src]),
    }
}

fn read_term(r: &mut Reader) -> Option<Term> {
    let tag = r.u8()?;
    let mut n = || r.u32();
    Some(match tag {
        0 => Term::Jmp(n()?),
        1 => Term::Br {
            cond: n()?,
            t: n()?,
            f: n()?,
        },
        2 => Term::Switch {
            src: n()?,
            table: n()?,
        },
        3 => Term::Ret { src: n()? },
        4 => Term::Yield { src: n()? },
        5 => Term::Stop { src: n()? },
        6 => Term::Fail { msg: n()? },
        7 => Term::NoMatch { src: n()? },
        _ => return None,
    })
}
