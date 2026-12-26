//! The dynamic virtual machine (`PROM_ENGINE=vm-dyn`, kept for one release;
//! the typed engines run on it the flows they cannot run typed): runs the
//! dynamic IR of a flow ([`super::ir`]). The engines are picked by [`Engine`].
//!
//! The frames of all running flows are windows of one stack of registers.
//! `run` lowers a flow the first time any run of the project needs it and
//! keeps the IR in the project ([`IrCache`]).
//!
//! The instructions that need the runtime (running a flow, asking, running
//! `together`) call the *runtime entry points* below (`vm_enter`, `vm_run`,
//! `vm_ask`, `vm_together`, and the built-ins in `vm_builtin`): the set a
//! native backend would call too (see `spec/ir.md`).

use super::ir::{AskAbout, Builtin, Fits, From, Ins, Ir, Op, Reg};
use super::text_fn::TextFn;
use super::*;
use std::sync::atomic::{AtomicU8, Ordering};

/// Which engine runs flows (spec/typed.md §6.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    /// The typed virtual machine (`PROM_ENGINE=vm`, spec/typed.md §6.6):
    /// runs the typed IR (TIR) of each flow; a flow it cannot run typed
    /// runs on the dynamic virtual machine ([`super::tvm`]). The default
    /// where the native engine is not built in (WebAssembly, or without
    /// the `native` feature).
    Vm,
    /// The typed IR of each flow compiled to native code with Cranelift
    /// (`PROM_ENGINE=native`, spec/typed.md §6.2.1): a flow that is not
    /// compiled runs on the typed virtual machine (or, as there, on the
    /// dynamic virtual machine). The default where it is built in; where
    /// it is not, the typed virtual machine runs every flow.
    Native,
    /// The dynamic IR and its virtual machine (`PROM_ENGINE=vm-dyn`,
    /// spec/ir.md), the default before the typed engines; kept for one
    /// release. The typed engines still run on it the flows they cannot run
    /// typed (W0280, spec/typed.md §6.6).
    VmDyn,
    /// The dynamic IR compiled to native code with Cranelift, each flow
    /// when it first runs ([`super::native`]; `PROM_ENGINE=native-dyn`,
    /// spec/ir.md §9); a flow that cannot be compiled runs on the dynamic
    /// virtual machine, as does every flow where the native engine is not
    /// built in. Kept for one release, with [`Engine::VmDyn`].
    NativeDyn,
}

static ENGINE: AtomicU8 = AtomicU8::new(0);

impl Engine {
    /// The engine new runtimes use: the one set by [`Engine::set_default`],
    /// else the one the environment variable `PROM_ENGINE` names (see
    /// [`Engine::named`]), else [`Engine::standard`].
    pub fn default_engine() -> Engine {
        match ENGINE.load(Ordering::Relaxed) {
            1 => Engine::Vm,
            2 => Engine::Native,
            3 => Engine::VmDyn,
            4 => Engine::NativeDyn,
            _ => {
                let e = std::env::var("PROM_ENGINE")
                    .ok()
                    .and_then(|e| Engine::named(&e))
                    .unwrap_or_else(Engine::standard);
                Engine::set_default(e);
                e
            }
        }
    }

    /// The engine used when none is named: typed native code where the
    /// native engine is built in, else the typed virtual machine.
    pub fn standard() -> Engine {
        match Engine::native_available() {
            true => Engine::Native,
            false => Engine::Vm,
        }
    }

    /// The engine called `name`: `vm`, `native`, `vm-dyn` or `native-dyn`
    /// ([`Engine::NAMES`]). `typed` and `typed-native`, the names of the
    /// typed engines before they became the default, still name `vm` and
    /// `native`. `tree`, the tree interpreter removed after prom 0.17,
    /// names none ([`Engine::removed_in_env`]).
    pub fn named(name: &str) -> Option<Engine> {
        match name {
            "vm" | "typed" => Some(Engine::Vm),
            "native" | "typed-native" => Some(Engine::Native),
            "vm-dyn" => Some(Engine::VmDyn),
            "native-dyn" => Some(Engine::NativeDyn),
            _ => None,
        }
    }

    /// The names of the engines, as [`Engine::named`] takes them and as
    /// messages list them.
    pub const NAMES: &'static str = "native, vm, vm-dyn or native-dyn";

    /// What to say when the environment still asks for the tree
    /// interpreter, removed after prom 0.17 (PROM-154): `PROM_ENGINE=tree`
    /// or `PROM_INTERP=tree`. A command refuses to run then, rather than
    /// run on another engine than the one asked for. `None` otherwise.
    pub fn removed_in_env() -> Option<String> {
        ["PROM_ENGINE", "PROM_INTERP"].into_iter().find_map(|var| {
            (std::env::var(var).as_deref() == Ok("tree")).then(|| {
                format!(
                    "{var}=tree is no longer taken: the tree interpreter was removed after prom 0.17; PROM_ENGINE names {}",
                    Engine::NAMES
                )
            })
        })
    }

    /// The name [`Engine::named`] takes for this engine.
    pub fn name(self) -> &'static str {
        match self {
            Engine::Vm => "vm",
            Engine::Native => "native",
            Engine::VmDyn => "vm-dyn",
            Engine::NativeDyn => "native-dyn",
        }
    }

    /// Whether the engine runs the typed IR (`vm` and `native`).
    pub fn is_typed(self) -> bool {
        matches!(self, Engine::Vm | Engine::Native)
    }

    /// Whether the engine compiles to native code (`native` and
    /// `native-dyn`).
    pub fn is_native(self) -> bool {
        matches!(self, Engine::Native | Engine::NativeDyn)
    }

    /// Sets the engine new runtimes of this process use.
    pub fn set_default(e: Engine) {
        let n = match e {
            Engine::Vm => 1,
            Engine::Native => 2,
            Engine::VmDyn => 3,
            Engine::NativeDyn => 4,
        };
        ENGINE.store(n, Ordering::Relaxed);
    }

    /// Whether this build of prom has the native engine.
    pub fn native_available() -> bool {
        native::AVAILABLE
    }
}

/// The IR of the flows of a project, lowered the first time a run needs
/// them, and shared by every run of the project. Each flow named by a `run`
/// gets a number when the flow that runs it is lowered, so that a runtime
/// finds its IR by that number.
#[derive(Default)]
pub(crate) struct IrCache(Mutex<IrTable>, pub(super) native::Jit);

#[derive(Default)]
struct IrTable {
    ids: HashMap<(usize, usize), u32>,
    irs: Vec<Option<Arc<Ir>>>,
}

impl IrCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, IrTable> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The number of declaration `decl` of module `m` (a flow).
    pub(super) fn id(&self, m: usize, decl: usize) -> u32 {
        let mut t = self.lock();
        if let Some(&id) = t.ids.get(&(m, decl)) {
            return id;
        }
        t.irs.push(None);
        let id = (t.irs.len() - 1) as u32;
        t.ids.insert((m, decl), id);
        id
    }

    pub(super) fn get(&self, id: u32) -> Option<Arc<Ir>> {
        self.lock().irs.get(id as usize).cloned().flatten()
    }

    /// Keeps `ir` for flow `id`, unless another run kept one first: the one
    /// kept is given back.
    pub(super) fn put(&self, id: u32, ir: Arc<Ir>) -> Arc<Ir> {
        let mut t = self.lock();
        let slot = &mut t.irs[id as usize];
        slot.get_or_insert(ir).clone()
    }
}

/// A flow the loop of the virtual machine is running another one in
/// ([`Runtime::exec_loop`]): where to come back to.
pub(super) struct Frame {
    ir: *const Ir,
    base: usize,
    /// The instruction after the `run`, and the register its value goes to.
    pc: usize,
    dst: Reg,
    /// Where the values given start: the stack is cut back there.
    scratch: usize,
}

// SAFETY: `ir` is a shared reference to an IR (which is `Sync`: runs on
// other threads read it too) that outlives the frame; see `exec_loop`.
unsafe impl Send for Frame {}

/// What running one instruction gives ([`Runtime::vm_step`]).
#[cfg_attr(not(prom_native), allow(dead_code))]
pub(super) enum Step {
    /// The next instruction to run.
    At(usize),
    /// The flow returned this value.
    Ret(Value),
}

/// The value of an operand, lent.
#[inline(always)]
fn read<'s>(
    stack: &'s [Option<Value>],
    base: usize,
    ir: &'s Ir,
    op: Op,
) -> Result<&'s Value, Halt> {
    Ok(match op {
        Op::Tmp(r) | Op::Reg(r) => stack[base + r as usize].as_ref().unwrap_or(&MISSING),
        Op::Var(r, label) | Op::Move(r, label) => stack[base + r as usize]
            .as_ref()
            .unwrap_or(&ir.consts[label as usize]),
        Op::Const(c) => &ir.consts[c as usize],
        Op::Path(p) => return path(stack, base, ir, p),
    })
}

/// The value of an operand, owned: a temporary's or a variable read for
/// the last time is taken, any other value copied.
#[inline(always)]
fn own(stack: &mut [Option<Value>], base: usize, ir: &Ir, op: Op) -> Result<Value, Halt> {
    Ok(match op {
        Op::Tmp(r) => stack[base + r as usize].take().unwrap_or(Value::Missing),
        Op::Move(r, c) => match stack[base + r as usize].take() {
            Some(v) => v,
            None => ir.consts[c as usize].clone(),
        },
        op => read(stack, base, ir, op)?.clone(),
    })
}

/// Takes the value of a temporary read once, or of a variable read for the
/// last time (`None` for other operands, and for a register with none).
#[inline(always)]
fn take(stack: &mut [Option<Value>], base: usize, op: Op) -> Option<Value> {
    match op {
        Op::Tmp(r) | Op::Move(r, _) => stack[base + r as usize].take(),
        _ => None,
    }
}

/// A variable and fields read from it.
pub(super) fn path<'s>(
    stack: &'s [Option<Value>],
    base: usize,
    ir: &'s Ir,
    p: u32,
) -> Result<&'s Value, Halt> {
    let info = &ir.paths[p as usize];
    path_from(stack[base + info.slot as usize].as_ref(), ir, info)
}

/// [`path`] on the frame at `regs` (see [`frame_at`]).
#[inline]
fn path_in(regs: *const Option<Value>, ir: &Ir, p: u32) -> Result<&Value, Halt> {
    let info = &ir.paths[p as usize];
    debug_assert!(info.slot < ir.regs);
    // SAFETY: a register of the frame (see `frame_at`); the value is lent
    // for as long as the instruction that reads it.
    path_from(
        unsafe { (*regs.add(info.slot as usize)).as_ref() },
        ir,
        info,
    )
}

/// The fields of `p` read from `start`, the value of its variable.
#[inline]
fn path_from<'s>(
    start: Option<&'s Value>,
    ir: &'s Ir,
    p: &'s super::ir::PathInfo,
) -> Result<&'s Value, Halt> {
    let Some(mut v) = start else {
        return match p.unset {
            Ok(c) => Ok(&ir.consts[c as usize]),
            Err(m) => Err(Halt::Error(ir.texts[m as usize].to_string())),
        };
    };
    for (name, hint) in p.names.iter() {
        v = match v {
            Value::Record(r) => r.get_hinted(name, hint).unwrap_or(&MISSING),
            other => return Err(no_field(other, name)),
        };
    }
    Ok(v)
}

/// Why field `name` of `v`, which is not a record, cannot be read.
#[cold]
#[inline(never)]
fn no_field(v: &Value, name: &str) -> Halt {
    match v {
        Value::Missing => Halt::Error(says::field_of_missing(name)),
        other => Halt::Error(says::no_field(other.kind(), name)),
    }
}

/// The first register of the frame at `base`. The frame of a flow has
/// `ir.regs` registers on the stack, and the IR names no other, so the
/// virtual machine reaches them from here without checking bounds.
#[inline(always)]
fn frame_at(stack: &mut [Option<Value>], base: usize, ir: &Ir) -> *mut Option<Value> {
    assert!(
        base + ir.regs as usize <= stack.len(),
        "the frame is on the stack"
    );
    // SAFETY: in bounds, just checked.
    unsafe { stack.as_mut_ptr().add(base) }
}

/// Makes a frame of `regs` registers with no value at the top of `stack`.
#[inline]
fn push_frame(stack: &mut Vec<Option<Value>>, regs: usize) {
    let at = stack.len();
    stack.reserve(regs);
    // SAFETY: there is room for `regs` more registers; each is written
    // before the length covers it.
    unsafe {
        let p = stack.as_mut_ptr().add(at);
        for i in 0..regs {
            p.add(i).write(None);
        }
        stack.set_len(at + regs);
    }
}

/// [`own`] on the frame at `regs` (see [`frame_at`]).
#[inline(always)]
fn own_in(regs: *mut Option<Value>, ir: &Ir, op: Op) -> Result<Value, Halt> {
    // SAFETY: a register of the frame.
    let reg = |r: u32| unsafe {
        debug_assert!(r < ir.regs);
        &mut *regs.add(r as usize)
    };
    Ok(match op {
        Op::Tmp(r) => reg(r).take().unwrap_or(Value::Missing),
        Op::Move(r, c) => match reg(r).take() {
            Some(v) => v,
            None => ir.consts[c as usize].clone(),
        },
        op => read_in(regs, ir, op)?.clone(),
    })
}

/// The register has no value: the one it had is dropped only when that
/// needs it.
#[inline(always)]
fn clear(slot: &mut Option<Value>) {
    if plain(slot) {
        // SAFETY: the old value frees nothing when it goes.
        unsafe { std::ptr::write(slot, None) }
    } else {
        *slot = None;
    }
}

/// `*slot = v`, dropping the value it had only when that needs it.
#[inline(always)]
fn put_opt(slot: &mut Option<Value>, v: Option<Value>) {
    if plain(slot) {
        // SAFETY: the old value frees nothing when it goes.
        unsafe { std::ptr::write(slot, v) }
    } else {
        *slot = v;
    }
}

/// [`read`] on the frame at `regs` (see [`frame_at`]).
#[inline(always)]
fn read_in(regs: *const Option<Value>, ir: &Ir, op: Op) -> Result<&Value, Halt> {
    // SAFETY: a register of the frame; the value is lent for as long as
    // the instruction that reads it.
    let reg = |r: u32| unsafe {
        debug_assert!(r < ir.regs);
        (*regs.add(r as usize)).as_ref()
    };
    Ok(match op {
        Op::Tmp(r) | Op::Reg(r) => reg(r).unwrap_or(&MISSING),
        Op::Var(r, label) | Op::Move(r, label) => match reg(r) {
            Some(v) => v,
            None => &ir.consts[label as usize],
        },
        Op::Const(c) => &ir.consts[c as usize],
        Op::Path(p) => return path_at(regs, ir, p),
    })
}

/// [`path_in`], the commonest case first, in place: one field of a record,
/// found where it was found last time.
#[inline(always)]
fn path_at(regs: *const Option<Value>, ir: &Ir, p: u32) -> Result<&Value, Halt> {
    let info = &ir.paths[p as usize];
    debug_assert!(info.slot < ir.regs);
    // SAFETY: a register of the frame (see `frame_at`).
    if let (Some(Value::Record(r)), [(name, hint)]) =
        (unsafe { &*regs.add(info.slot as usize) }, &*info.names)
        && let Some((n, v)) = r
            .as_slice()
            .get(hint.load(std::sync::atomic::Ordering::Relaxed) as usize)
        && crate::value::Name::ptr_eq(n, name)
    {
        return Ok(v);
    }
    path_in(regs, ir, p)
}

/// The text `v` is matched as by `when` and `is one of` on written texts
/// (see [`is_text`]).
#[inline]
fn text_key(v: &Value) -> Option<&Text> {
    match v {
        Value::Text(t) | Value::Choice(t) => Some(t),
        Value::Record(r) => match r.kind() {
            Some(Value::Text(t) | Value::Choice(t)) => Some(t),
            _ => None,
        },
        _ => None,
    }
}

/// Where a [`Ins::Switch`] on `v` goes.
#[inline]
pub(super) fn switch_to(s: &super::ir::SwitchInfo, v: &Value) -> u32 {
    match text_key(v) {
        None => s.default,
        Some(k) if s.map.is_empty() => s
            .small
            .iter()
            .find(|(t, _)| t.same(k))
            .map_or(s.default, |(_, l)| *l),
        // A short text: in the table of words (where every short text of
        // the switch is), probed from its place until an empty one.
        Some(k) if let Some(w) = k.words() => {
            let len = s.words.len();
            if len == 0 {
                return s.default;
            }
            let mut at = super::ir::word_slot(w, len);
            loop {
                let (kw, l) = s.words[at];
                if l == 0 {
                    return s.default;
                }
                if kw == w {
                    return l - 1;
                }
                at = (at + 1) & (len - 1);
            }
        }
        Some(k) => s.map.get(k.as_str()).copied().unwrap_or(s.default),
    }
}

/// `count(v)` or `length(v)` when it cannot fail.
#[inline(always)]
pub(super) fn fast_count(v: &Value, f: Builtin) -> Option<i64> {
    match (f, v) {
        (Builtin::Count, Value::List(items)) => Some(items.len() as i64),
        (Builtin::Count, Value::Table(t)) => Some(t.len() as i64),
        (_, Value::Text(t)) => Some(t.char_len() as i64),
        _ => None,
    }
}

/// Lets go of a value taken from a temporary, calling its drop only when
/// it has one.
#[inline(always)]
fn discard(v: Option<Value>) {
    if plain(&v) {
        std::mem::forget(v);
    } else {
        drop(v);
    }
}

/// Whether a register's value frees nothing when it goes (see
/// [`Value::is_plain`]).
#[inline(always)]
fn plain(v: &Option<Value>) -> bool {
    match v {
        None => true,
        Some(v) => v.is_plain(),
    }
}

/// Lets go of the registers from `from` on: those that hold a value to
/// free free it, and the stack is cut back there.
#[inline]
fn drop_frame(stack: &mut Vec<Option<Value>>, from: usize) {
    for r in &mut stack[from..] {
        if !plain(r) {
            drop(r.take());
        }
    }
    // SAFETY: what is left above `from` frees nothing when it goes (see
    // `plain`), so it can be forgotten.
    unsafe { stack.set_len(from.min(stack.len())) };
}

/// `*slot = Some(v)`, dropping the value it had only when that needs it.
/// The old value is only looked at, not moved out: the new one is written
/// straight over it.
#[inline(always)]
fn put(slot: &mut Option<Value>, v: Value) {
    if plain(slot) {
        // SAFETY: the old value frees nothing when it goes (see `plain`),
        // so it can be written over.
        unsafe { std::ptr::write(slot, Some(v)) }
    } else {
        *slot = Some(v);
    }
}

fn condition(v: &Value) -> Result<bool, Halt> {
    match v {
        Value::Bool(b) => Ok(*b),
        other => Err(Halt::Error(says::not_yes_no(other.kind()))),
    }
}

/// Whether `v` has the shape of an input as it is: a value that does is
/// kept as it is (what `conform` would give).
#[inline]
fn fits_as_is(fits: Fits, key: Option<u64>, v: &Value) -> bool {
    match (fits, v) {
        (Fits::Text, Value::Text(_))
        | (Fits::Int, Value::Int(_))
        | (Fits::Bool, Value::Bool(_)) => true,
        (_, v) => key.is_some_and(|k| v.has_shape(k)),
    }
}

fn too_deep(levels: usize) -> Halt {
    Halt::Error(says::too_deep(levels))
}

fn checked(r: Option<i64>) -> Result<Value, Halt> {
    r.map(Value::Int).ok_or_else(too_large)
}

impl<'p, 'a> Runtime<'p, 'a> {
    /// The IR of flow `id` (declaration `decl` of module `m`), lent for
    /// as long as the project: the project's cache keeps it, and never lets
    /// it go.
    pub(super) fn ir_of(&mut self, id: u32, m: usize, decl: usize) -> &'p Ir {
        if let Some(Some(ir)) = self.irs.get(id as usize) {
            return ir;
        }
        let cache = &self.p.shapes.ir;
        let ir = match cache.get(id) {
            Some(ir) => ir,
            None => {
                let Decl::Flow(flow) = &self.p.modules[m].ast.decls[decl] else {
                    unreachable!("a flow's number names a flow")
                };
                cache.put(id, Arc::new(self.lower(m, decl, flow)))
            }
        };
        // SAFETY: the cache of the project (borrowed for `'p`) holds the
        // `Arc` until the project is dropped, and never replaces or drops
        // an IR it keeps (`IrCache::put`), so the IR stays where it is.
        let ir: &'p Ir = unsafe { &*Arc::as_ptr(&ir) };
        if self.irs.len() <= id as usize {
            self.irs.resize(id as usize + 1, None);
        }
        self.irs[id as usize] = Some(ir);
        ir
    }

    /// The IR of every flow of the project (of the modules it lowers,
    /// [`crate::project::Project::lowers`]), lowered now (for `prom build`).
    #[cfg_attr(not(prom_native), allow(dead_code))]
    pub(super) fn all_irs(&mut self) -> Vec<&'p Ir> {
        let p = self.p;
        let mut out = vec![];
        for (m, module) in p.modules.iter().enumerate() {
            if !p.lowers(m) {
                continue;
            }
            for (decl, d) in module.ast.decls.iter().enumerate() {
                if matches!(d, Decl::Flow(_)) {
                    let id = p.shapes.ir.id(m, decl);
                    out.push(self.ir_of(id, m, decl));
                }
            }
        }
        out
    }

    /// Runtime entry point: runs `flow` with `inputs` (one for each input
    /// it declares, in order).
    pub(super) fn vm_run(
        &mut self,
        m: usize,
        flow: &'p FlowDecl,
        inputs: Vec<Option<Value>>,
    ) -> Result<Value, Halt> {
        let decl = self.p.modules[m]
            .ast
            .decls
            .iter()
            .position(|d| matches!(d, Decl::Flow(f) if std::ptr::eq(f, flow)))
            .expect("the flow is declared in its module");
        let id = self.p.shapes.ir.id(m, decl);
        let ir = self.ir_of(id, m, decl);
        self.vm_enter(ir, flow, inputs)
    }

    /// Runtime entry point: makes a frame for `flow` (whose IR is `ir`),
    /// gives the inputs their declared shape, and runs it.
    pub(super) fn vm_enter(
        &mut self,
        ir: &Ir,
        flow: &FlowDecl,
        mut inputs: Vec<Option<Value>>,
    ) -> Result<Value, Halt> {
        let nb = self.stack.len();
        self.stack.resize(nb + ir.regs as usize, None);
        if ir.distinct_inputs {
            for (v, &slot) in inputs.drain(..).zip(ir.inputs.iter()) {
                self.stack[nb + slot as usize] = v;
            }
            self.give_back(inputs);
            let out = self.vm_start(ir, nb);
            self.stack.truncate(nb);
            return out;
        }
        // Two inputs of one name: the inputs are checked as given, and the
        // last one is kept.
        if self.depth >= self.max_depth() {
            self.stack.truncate(nb);
            self.give_back(inputs);
            return Err(too_deep(self.max_depth()));
        }
        for (i, v) in flow.inputs.iter().zip(&inputs) {
            if v.is_none() {
                let e = format!("flow `{}` needs input `{}`", flow.name.name, i.name.name);
                self.stack.truncate(nb);
                self.give_back(inputs);
                return Err(Halt::Error(e));
            }
        }
        let mut failed = None;
        for ((i, v), ((schema, key), &slot)) in flow
            .inputs
            .iter()
            .zip(inputs.drain(..))
            .zip(ir.schemas.iter().zip(ir.inputs.iter()))
        {
            let v = v.unwrap_or(Value::Missing);
            let v = match key.is_some_and(|k| v.has_shape(k)) {
                true => Ok(v),
                false => schema.conform(&v),
            };
            match v {
                Ok(typed) => {
                    if let Some(k) = key {
                        typed.set_shape(*k);
                    }
                    self.stack[nb + slot as usize] = Some(typed);
                }
                Err(e) => {
                    failed = Some(Halt::Error(format!("input `{}`: {e}", i.name.name)));
                    break;
                }
            }
        }
        self.give_back(inputs);
        let out = match failed {
            Some(h) => Err(h),
            None => {
                self.depth += 1;
                let out = self.run_ir(ir, nb);
                self.depth -= 1;
                out
            }
        };
        self.stack.truncate(nb);
        out
    }

    /// Runs `flow` on the frame at `nb`, its inputs in their registers
    /// (`None` for one not given): checks that each is there, gives each
    /// its declared shape, and runs the flow. The caller drops the frame.
    fn vm_start(&mut self, ir: &Ir, nb: usize) -> Result<Value, Halt> {
        self.vm_check(ir, nb)?;
        self.depth += 1;
        let out = self.run_ir(ir, nb);
        self.depth -= 1;
        out
    }

    /// The checks [`Runtime::vm_start`] makes before it runs a flow: not
    /// too deep, every input there, and each of its declared shape.
    /// The common case first: every input there and of its type as it is,
    /// found from the IR alone.
    #[inline]
    fn vm_check(&mut self, ir: &Ir, nb: usize) -> Result<(), Halt> {
        if self.depth < self.max_depth() {
            let regs = frame_at(&mut self.stack, nb, ir);
            let fit = ir
                .inputs
                .iter()
                .zip(ir.fits.iter().zip(ir.schemas.iter()))
                .all(|(&slot, (&fits, (_, key)))| {
                    // SAFETY: an input's register is in the frame.
                    unsafe { &*regs.add(slot as usize) }
                        .as_ref()
                        .is_some_and(|v| fits_as_is(fits, *key, v))
                });
            if fit {
                return Ok(());
            }
        }
        self.vm_check_all(ir, nb)
    }

    /// [`Runtime::vm_check`], each check in turn, for when one may fail or
    /// an input must be given its type.
    #[cold]
    #[inline(never)]
    fn vm_check_all(&mut self, ir: &Ir, nb: usize) -> Result<(), Halt> {
        let p = self.p;
        let Decl::Flow(flow) = &p.modules[ir.module].ast.decls[ir.decl] else {
            unreachable!("the IR of a flow")
        };
        if self.depth >= self.max_depth() {
            return Err(too_deep(self.max_depth()));
        }
        for (i, &slot) in flow.inputs.iter().zip(ir.inputs.iter()) {
            if self.stack[nb + slot as usize].is_none() {
                return Err(Halt::Error(format!(
                    "flow `{}` needs input `{}`",
                    flow.name.name, i.name.name
                )));
            }
        }
        for (k, i) in flow.inputs.iter().enumerate() {
            let at = nb + ir.inputs[k] as usize;
            let (schema, key) = &ir.schemas[k];
            let Some(v) = &self.stack[at] else {
                continue;
            };
            if fits_as_is(ir.fits[k], *key, v) {
                continue;
            }
            match schema.conform(v) {
                Ok(typed) => {
                    if let Some(k) = key {
                        typed.set_shape(*k);
                    }
                    self.stack[at] = Some(typed);
                }
                Err(e) => return Err(Halt::Error(format!("input `{}`: {e}", i.name.name))),
            }
        }
        Ok(())
    }

    /// Runs a whole flow on the frame at `base`: natively when the engine
    /// is [`Engine::NativeDyn`] and the flow could be compiled, else on the
    /// virtual machine.
    #[inline]
    fn run_ir(&mut self, ir: &Ir, base: usize) -> Result<Value, Halt> {
        if self.engine == Engine::NativeDyn
            && let Some(code) = native::code(&self.p.shapes.ir, ir, self.p.shapes.code_cache())
        {
            return native::run(self, ir, base, code);
        }
        self.exec(ir, base, 0)
    }

    /// Runs the IR of a flow from instruction `pc`, on the frame at `base`,
    /// until it returns or fails.
    fn exec(&mut self, ir: &Ir, base: usize, pc: usize) -> Result<Value, Halt> {
        match self.exec_at::<false>(ir, base, pc)? {
            Step::Ret(v) => Ok(v),
            Step::At(_) => unreachable!("the virtual machine runs until the flow returns"),
        }
    }

    /// Runtime entry point for native code: runs the one instruction at
    /// `pc`, as the virtual machine does, and says where to go next.
    #[cfg_attr(not(prom_native), allow(dead_code))]
    pub(super) fn vm_step(&mut self, ir: &Ir, base: usize, pc: usize) -> Result<Step, Halt> {
        self.exec_at::<true>(ir, base, pc)
    }

    /// Runs the IR of a flow from instruction `pc`, on the frame at `base`:
    /// until it returns or fails, or (`ONE`) only that instruction. The
    /// instructions that jump, and the simplest ones, are here; the others
    /// are in [`Runtime::step`], so that this loop stays small.
    #[inline]
    fn exec_at<const ONE: bool>(&mut self, ir: &Ir, base: usize, pc: usize) -> Result<Step, Halt> {
        if ONE {
            return self.exec_loop::<true>(ir, base, pc, 0);
        }
        let entry = self.frames.len();
        let out = self.exec_loop::<false>(ir, base, pc, entry);
        if out.is_err() && self.frames.len() > entry {
            // A flow run in this loop failed: the frames of the flows it
            // was running in go.
            drop_frame(&mut self.stack, self.frames[entry].scratch);
            self.depth -= self.frames.len() - entry;
            self.frames.truncate(entry);
        }
        out
    }

    /// The loop of [`Runtime::exec_at`]. A `run` of a flow that runs on
    /// the virtual machine does not call it again: the flow's frame is made
    /// above, the place to come back to is kept in `self.frames` (those
    /// above `entry` are this loop's), and the loop goes on in the flow;
    /// its `finish` comes back.
    #[inline]
    fn exec_loop<const ONE: bool>(
        &mut self,
        ir: &Ir,
        base: usize,
        mut pc: usize,
        entry: usize,
    ) -> Result<Step, Halt> {
        // SAFETY: an IR outlives every run of it: the caller's is lent for
        // this call, and those of the flows it runs are kept by the
        // project's cache (`ir_of`) for as long as the project.
        let mut ir: &Ir = unsafe { &*(ir as *const Ir) };
        let mut base = base;
        // The frame's registers. The IR names only registers of its frame
        // (`Ir::regs` of them, made by whoever runs the flow), so they are
        // reached without a check of bounds; the address is found again
        // after anything that may move the stack (`sync!`).
        let mut regs: *mut Option<Value> = frame_at(&mut self.stack, base, ir);
        macro_rules! sync {
            () => {
                regs = frame_at(&mut self.stack, base, ir)
            };
        }
        macro_rules! reg {
            ($r:expr) => {{
                let r = $r as usize;
                debug_assert!(r < ir.regs as usize);
                // SAFETY: see `regs`.
                unsafe { &mut *regs.add(r) }
            }};
        }
        // The value of an operand, lent.
        macro_rules! rd {
            ($op:expr) => {
                read_in(regs, ir, $op)?
            };
        }
        // Lets go of a temporary read once, or of a variable read for the
        // last time, once the instruction has looked at it in place.
        macro_rules! done {
            ($op:expr) => {
                if let Op::Tmp(r) | Op::Move(r, _) = $op {
                    clear(reg!(r));
                }
            };
        }
        // The value of an operand, owned.
        macro_rules! own {
            ($op:expr) => {
                match $op {
                    Op::Tmp(r) => (*reg!(r)).take().unwrap_or(Value::Missing),
                    Op::Move(r, c) => match (*reg!(r)).take() {
                        Some(v) => v,
                        None => ir.consts[c as usize].clone(),
                    },
                    op => rd!(op).clone(),
                }
            };
        }
        macro_rules! set {
            ($dst:expr, $v:expr) => {{
                let v = $v;
                put(reg!($dst), v);
            }};
        }
        loop {
            let ins = &ir.code[pc];
            pc += 1;
            match *ins {
                Ins::Mov { dst, a } => set!(dst, own!(a)),
                Ins::Clear { dst } => clear(reg!(dst)),
                Ins::ClearRange { from, to } => {
                    for r in from..to {
                        let r = reg!(r);
                        clear(r);
                    }
                }
                Ins::Copy { dst, src } => {
                    let v = (*reg!(src)).clone();
                    match v {
                        Some(v) => put(reg!(dst), v),
                        None => clear(reg!(dst)),
                    }
                }
                Ins::AddInt { dst, a, b } => {
                    let ints = match (rd!(a), rd!(b)) {
                        (Value::Int(x), Value::Int(y)) => Some(x.checked_add(*y)),
                        _ => None,
                    };
                    let v = match ints {
                        Some(sum) => checked(sum)?,
                        None => {
                            let v = self.vm_add(ir, base, a, b)?;
                            sync!();
                            v
                        }
                    };
                    set!(dst, v);
                }
                Ins::SubInt { dst, a, b } | Ins::MulInt { dst, a, b } => {
                    let sub = matches!(ins, Ins::SubInt { .. });
                    let v = match (rd!(a), rd!(b)) {
                        (Value::Int(x), Value::Int(y)) if sub => checked(x.checked_sub(*y))?,
                        (Value::Int(x), Value::Int(y)) => checked(x.checked_mul(*y))?,
                        (x, y) => binary(if sub { BinOp::Sub } else { BinOp::Mul }, x, y)?,
                    };
                    done!(a);
                    done!(b);
                    set!(dst, v);
                }
                Ins::NeedInt { a, what } => {
                    int_ref(&ir.texts[what as usize], rd!(a))?;
                }
                Ins::Jmp { to } => pc = to as usize,
                Ins::Br { a, t, f } => {
                    let c = condition(rd!(a))?;
                    done!(a);
                    pc = if c { t } else { f } as usize;
                }
                Ins::BrCmp { op, a, b, t, f } => {
                    let c = compare(op, rd!(a), rd!(b))?;
                    done!(a);
                    done!(b);
                    pc = if c { t } else { f } as usize;
                }
                Ins::BrCmpInt { op, a, b, t, f } => {
                    let (x, y) = (rd!(a), rd!(b));
                    let c = match (x, y) {
                        // As `compare` does: by value, as numbers.
                        (Value::Int(x), Value::Int(y)) => {
                            let (x, y) = (*x as f64, *y as f64);
                            match op {
                                BinOp::Eq => x == y,
                                BinOp::Ne => x != y,
                                BinOp::Lt => x < y,
                                BinOp::Le => x <= y,
                                BinOp::Gt => x > y,
                                _ => x >= y,
                            }
                        }
                        (x, y) => compare(op, x, y)?,
                    };
                    done!(a);
                    done!(b);
                    pc = if c { t } else { f } as usize;
                }
                Ins::BrText { a, text, eq, t, f } => {
                    let c = is_text_of(rd!(a), &ir.texts[text as usize]) == eq;
                    done!(a);
                    pc = if c { t } else { f } as usize;
                }
                Ins::BrEq { a, b, t, f } => {
                    let c = rd!(a) == rd!(b);
                    done!(a);
                    done!(b);
                    pc = if c { t } else { f } as usize;
                }
                Ins::BrIn { a, b, t, f } => {
                    let v = rd!(a);
                    let found = match rd!(b) {
                        Value::List(list) if !matches!(v, Value::List(_)) => list.contains(v),
                        other => other == v,
                    };
                    done!(a);
                    done!(b);
                    pc = if found { t } else { f } as usize;
                }
                Ins::BrMissing { a, t, f } => {
                    let c = matches!(rd!(a), Value::Missing);
                    done!(a);
                    pc = if c { t } else { f } as usize;
                }
                Ins::BrSet { slot, t, f } => {
                    let c = (*reg!(slot)).is_some();
                    pc = if c { t } else { f } as usize;
                }
                Ins::Switch { a, table } => {
                    let to = switch_to(&ir.switches[table as usize], rd!(a));
                    done!(a);
                    pc = to as usize;
                }
                Ins::IterNext {
                    list,
                    at,
                    item,
                    exit,
                } => {
                    let i = match *reg!(at) {
                        Some(Value::Int(i)) => i as usize,
                        _ => usize::MAX,
                    };
                    let next = match &*reg!(list) {
                        Some(Value::List(items)) => items.get(i).cloned(),
                        _ => None,
                    };
                    match next {
                        Some(v) => {
                            set!(item, v);
                            set!(at, Value::Int(i as i64 + 1));
                        }
                        None => pc = exit as usize,
                    }
                }
                Ins::RangeNext {
                    cur,
                    end,
                    item,
                    exit,
                } => match (&*reg!(cur), &*reg!(end)) {
                    (Some(Value::Int(c)), Some(Value::Int(e))) if c <= e => {
                        let (c, e) = (*c, *e);
                        set!(item, Value::Int(c));
                        // The counter holds a whole number: nothing to free.
                        let counter = reg!(cur);
                        if c == e {
                            clear(counter);
                        } else {
                            put(counter, Value::Int(c + 1));
                        }
                    }
                    _ => pc = exit as usize,
                },
                Ins::Tick {
                    counter,
                    limit,
                    msg,
                } => {
                    let rounds = match *reg!(counter) {
                        Some(Value::Int(n)) => n as u64,
                        _ => 0,
                    };
                    if rounds >= limit {
                        return Err(Halt::Error(ir.texts[msg as usize].to_string()));
                    }
                    set!(counter, Value::Int(rounds as i64 + 1));
                }
                Ins::Ret { a } => {
                    let v = own!(a);
                    if !ONE && self.frames.len() > entry {
                        // Back to the flow that ran this one.
                        let f = self.frames.pop().expect("a frame");
                        drop_frame(&mut self.stack, f.scratch);
                        self.depth -= 1;
                        // SAFETY: see above.
                        ir = unsafe { &*f.ir };
                        base = f.base;
                        pc = f.pc;
                        sync!();
                        set!(f.dst, v);
                        continue;
                    }
                    return Ok(Step::Ret(v));
                }
                // The commonest built-ins on a value that is lent, when they
                // cannot fail, here; the others in `vm_builtin`.
                Ins::Call {
                    f: f @ (Builtin::Count | Builtin::Text(TextFn::Length, _)),
                    dst,
                    args:
                        [
                            a
                            @ (Op::Var(..) | Op::Move(..) | Op::Path(_) | Op::Reg(_) | Op::Tmp(_)),
                            b,
                            c,
                        ],
                } => {
                    let v = match fast_count(rd!(a), f) {
                        Some(n) => {
                            done!(a);
                            Value::Int(n)
                        }
                        None => {
                            let v = self.vm_builtin(ir, base, f, [a, b, c])?;
                            sync!();
                            v
                        }
                    };
                    set!(dst, v);
                }
                Ins::Call {
                    f: Builtin::Text(TextFn::StartsWith, _),
                    dst,
                    args:
                        [
                            a @ (Op::Var(..) | Op::Move(..) | Op::Path(_)),
                            b @ (Op::Var(..) | Op::Move(..) | Op::Const(_)),
                            _,
                        ],
                } if matches!((rd!(a), rd!(b)), (Value::Text(_), Value::Text(_))) => {
                    let yes = match (rd!(a), rd!(b)) {
                        (Value::Text(x), Value::Text(y)) => x.starts_with(y.as_str()),
                        _ => false,
                    };
                    set!(dst, Value::Bool(yes));
                }
                Ins::Call {
                    f: f @ (Builtin::Div | Builtin::Rem),
                    dst,
                    args:
                        [
                            a @ (Op::Var(..) | Op::Move(..) | Op::Const(_) | Op::Tmp(_)),
                            b @ (Op::Var(..) | Op::Move(..) | Op::Const(_) | Op::Tmp(_)),
                            _,
                        ],
                } if matches!((rd!(a), rd!(b)), (Value::Int(_), Value::Int(y)) if *y > 0) => {
                    // A positive divisor: rounding down, nothing can fail.
                    let (Value::Int(x), Value::Int(y)) = (rd!(a), rd!(b)) else {
                        unreachable!()
                    };
                    let (x, y) = (*x, *y);
                    let v = if matches!(f, Builtin::Div) {
                        x.div_euclid(y)
                    } else {
                        x.rem_euclid(y)
                    };
                    // Temporaries are read once (whole numbers: nothing to
                    // free).
                    for op in [a, b] {
                        if let Op::Tmp(r) = op {
                            (*reg!(r)) = None;
                        }
                    }
                    set!(dst, Value::Int(v));
                }
                // `part(t, i, j)` of a text lent, by whole numbers.
                Ins::Call {
                    f: Builtin::Part,
                    dst,
                    args:
                        [
                            a
                            @ (Op::Var(..) | Op::Move(..) | Op::Path(_) | Op::Reg(_) | Op::Tmp(_)),
                            b @ (Op::Var(..) | Op::Move(..) | Op::Const(_) | Op::Tmp(_)),
                            c @ (Op::Var(..) | Op::Move(..) | Op::Const(_) | Op::Tmp(_)),
                        ],
                } => {
                    // Only the text can fail to be read (a path): read
                    // first, as `vm_builtin` would.
                    let part = match (rd!(a), rd!(b), rd!(c)) {
                        (Value::Text(t), Value::Int(from), Value::Int(to)) => {
                            let (skip, take) = part_range(*from, *to);
                            Some(Value::Text(t.chars_range(skip, skip.saturating_add(take))))
                        }
                        _ => None,
                    };
                    let v = match part {
                        Some(v) => {
                            done!(a);
                            done!(b);
                            done!(c);
                            v
                        }
                        None => {
                            let v = self.vm_builtin(ir, base, Builtin::Part, [a, b, c])?;
                            sync!();
                            v
                        }
                    };
                    set!(dst, v);
                }
                // `is_letter(c)`, `is_numeric(c)`, `is_mark(c)` of a text lent.
                Ins::Call {
                    f: Builtin::Text(t @ (TextFn::IsLetter | TextFn::IsNumeric | TextFn::IsMark), _),
                    dst,
                    args:
                        [
                            a
                            @ (Op::Var(..) | Op::Move(..) | Op::Path(_) | Op::Reg(_) | Op::Tmp(_)),
                            b,
                            c,
                        ],
                } => {
                    let v = match rd!(a) {
                        Value::Text(x) => {
                            let yes = char_test(t, x);
                            done!(a);
                            Value::Bool(yes)
                        }
                        _ => {
                            let f = match ins {
                                Ins::Call { f, .. } => *f,
                                _ => unreachable!(),
                            };
                            let v = self.vm_builtin(ir, base, f, [a, b, c])?;
                            sync!();
                            v
                        }
                    };
                    set!(dst, v);
                }
                Ins::Call { f, dst, args } => {
                    let v = {
                        let v = self.vm_builtin(ir, base, f, args)?;
                        sync!();
                        v
                    };
                    set!(dst, v);
                }
                Ins::Run { dst, call } if ONE => {
                    let v = {
                        let v = self.vm_call(ir, base, call)?;
                        sync!();
                        v
                    };
                    set!(dst, v);
                }
                Ins::Run { dst, call } => {
                    if let Some((callee, nb, scratch)) = self.vm_push(ir, base, call, dst)? {
                        self.frames.push(Frame {
                            ir: ir as *const Ir,
                            base,
                            pc,
                            dst,
                            scratch,
                        });
                        ir = callee;
                        base = nb;
                        pc = 0;
                    }
                    sync!();
                }
                Ins::Record { dst, rec } => {
                    let v = {
                        let v = self.vm_record(ir, base, rec)?;
                        sync!();
                        v
                    };
                    set!(dst, v);
                }
                // A flow run in place whose inputs are all there, each of
                // its type as it is: nothing to check further.
                Ins::Inputs { info }
                    if self.depth < self.max_depth()
                        && ir.inlines[info as usize]
                            .fast
                            .iter()
                            .all(|(reg, key, fits)| {
                                (*reg!(*reg))
                                    .as_ref()
                                    .is_some_and(|v| fits_as_is(*fits, *key, v))
                            }) => {}
                // `list[i]` of a list lent, `i` a whole number in range.
                Ins::Index {
                    dst,
                    a: a @ (Op::Var(..) | Op::Move(..) | Op::Path(_) | Op::Reg(_) | Op::Tmp(_)),
                    b: b @ (Op::Var(..) | Op::Move(..) | Op::Const(_) | Op::Tmp(_)),
                } => {
                    // Only the list can fail to be read (a path): read
                    // first, as `step` would.
                    let item = match (rd!(a), rd!(b)) {
                        (Value::List(items), Value::Int(i))
                            if *i >= 1 && *i as u64 <= items.len() as u64 =>
                        {
                            Some(items[(*i - 1) as usize].clone())
                        }
                        _ => None,
                    };
                    match item {
                        Some(v) => {
                            done!(a);
                            done!(b);
                            set!(dst, v);
                        }
                        None => {
                            self.step(ir, base, ins)?;
                            sync!();
                        }
                    }
                }
                ref other => {
                    self.step(ir, base, other)?;
                    sync!();
                }
            }
            if ONE {
                return Ok(Step::At(pc));
            }
        }
    }

    /// Runs one instruction that does not jump (see [`Runtime::exec`]).
    #[inline(never)]
    fn step(&mut self, ir: &Ir, base: usize, ins: &Ins) -> Result<(), Halt> {
        // The value of an operand, lent.
        macro_rules! rd {
            ($op:expr) => {
                read(&self.stack, base, ir, $op)?
            };
        }
        // Takes the value of a temporary read once (`None` for the others).
        macro_rules! tk {
            ($op:expr) => {
                match $op {
                    Op::Tmp(r) | Op::Move(r, _) => self.stack[base + r as usize].take(),
                    _ => None,
                }
            };
        }
        // A look at an operand, from what `tk!` took or lent.
        macro_rules! look {
            ($taken:expr, $op:expr) => {
                match &$taken {
                    Some(v) => v,
                    None => rd!($op),
                }
            };
        }
        // The value of an operand, owned.
        macro_rules! own {
            ($op:expr) => {
                match $op {
                    Op::Tmp(r) => self.stack[base + r as usize]
                        .take()
                        .unwrap_or(Value::Missing),
                    Op::Move(r, c) => match self.stack[base + r as usize].take() {
                        Some(v) => v,
                        None => ir.consts[c as usize].clone(),
                    },
                    op => rd!(op).clone(),
                }
            };
        }
        macro_rules! set {
            ($dst:expr, $v:expr) => {{
                let v = $v;
                put(&mut self.stack[base + $dst as usize], v);
            }};
        }
        match *ins {
            Ins::Inputs { info } => self.vm_inputs(ir, base, info)?,
            Ins::Drop { a } => {
                let t = tk!(a);
                if t.is_none() {
                    rd!(a);
                }
            }
            Ins::Fail { msg } => return Err(Halt::Error(ir.texts[msg as usize].to_string())),
            Ins::Field { dst, a, name } => {
                let ta = tk!(a);
                let name = &ir.names[name as usize];
                let v = match look!(ta, a) {
                    Value::Record(r) => r.get_name(name).cloned().unwrap_or(Value::Missing),
                    Value::Missing => {
                        return Err(Halt::Error(says::field_of_missing(name)));
                    }
                    other => {
                        return Err(Halt::Error(says::no_field(other.kind(), name)));
                    }
                };
                set!(dst, v);
            }
            Ins::Index { dst, a, b } => {
                let (ta, tb) = (tk!(a), tk!(b));
                let v = {
                    let base_v = look!(ta, a);
                    let i = look!(tb, b);
                    match base_v {
                        Value::Table(t) => {
                            let key = text_ref("table[...]", i)?;
                            t.get(key.as_str()).cloned().unwrap_or(Value::Missing)
                        }
                        base_v => item(base_v, i)?,
                    }
                };
                set!(dst, v);
            }
            Ins::Has { dst, a, b } => {
                let (ta, tb) = (tk!(a), tk!(b));
                let v = {
                    let t = look!(ta, a);
                    let key = text_ref("has", look!(tb, b))?;
                    match t {
                        Value::Table(t) => Value::Bool(t.contains_key(key.as_str())),
                        other => {
                            return Err(Halt::Error(says::works_on(
                                "has",
                                "a table",
                                other.kind(),
                            )));
                        }
                    }
                };
                set!(dst, v);
            }
            Ins::Neg { dst, a } => {
                let ta = tk!(a);
                let v = match look!(ta, a) {
                    // The least integer has no opposite: too large, as `-`
                    // of two integers says.
                    Value::Int(n) => checked(n.checked_neg())?,
                    Value::Num(n) => Value::Num(-n),
                    other => {
                        return Err(Halt::Error(says::works_on("-", "a number", other.kind())));
                    }
                };
                set!(dst, v);
            }
            Ins::IsText { dst, a, text, eq } => {
                let ta = tk!(a);
                let v = is_text_of(look!(ta, a), &ir.texts[text as usize]) == eq;
                set!(dst, Value::Bool(v));
            }
            Ins::Bin { op, dst, a, b } => {
                let (ta, tb) = (tk!(a), tk!(b));
                let v = binary(op, look!(ta, a), look!(tb, b))?;
                set!(dst, v);
            }
            Ins::Add { dst, a, b } => {
                let v = self.vm_add(ir, base, a, b)?;
                set!(dst, v);
            }
            Ins::Append { slot, a } => {
                let more = own!(a);
                let at = base + slot as usize;
                let current = self.stack[at].replace(Value::Missing);
                let current = current.unwrap_or(Value::Missing);
                self.stack[at] = Some(add(current, &more)?);
            }
            Ins::CallN { f, name, dst, args } => {
                let ops = &ir.lists[args as usize];
                let taken: Vec<Option<Value>> = ops.iter().map(|&op| tk!(op)).collect();
                let mut values = Vec::with_capacity(ops.len());
                for (t, &op) in taken.iter().zip(ops.iter()) {
                    values.push(look!(t, op));
                }
                let v = text_builtin(&ir.texts[name as usize], f, &values)?;
                set!(dst, v);
            }
            Ins::NeedText { a, what } => {
                text_ref(&ir.texts[what as usize], rd!(a))?;
            }
            Ins::List { dst, items } => {
                let ops = &ir.lists[items as usize];
                let mut out = Vec::with_capacity(ops.len());
                for &op in ops.iter() {
                    out.push(own!(op));
                }
                set!(dst, Value::list(out));
            }
            Ins::NeedRecord { a } => {
                if !matches!(rd!(a), Value::Record(_)) {
                    return Err(Halt::Error("`with` needs a record".into()));
                }
            }
            Ins::UpdateStart { dst, a } => {
                let v = own!(a);
                if !matches!(v, Value::Record(_)) {
                    return Err(Halt::Error("`with` needs a record".into()));
                }
                set!(dst, v);
            }
            Ins::UpdateField { dst, upd, a } => {
                let v = own!(a);
                let u = &ir.updates[upd as usize];
                if let Some(Value::Record(r)) = &mut self.stack[base + dst as usize] {
                    // A record known to have its type's shape keeps it when
                    // the value fits the field.
                    let keep = u.keep.as_ref().and_then(|(key, field)| {
                        (r.has_shape(*key) && Schema::fits_field(field.as_ref(), &v))
                            .then_some(*key)
                    });
                    // Copies the fields first if another name shares them.
                    r.insert(u.name.clone(), v);
                    if let Some(key) = keep {
                        r.set_shape(key);
                    }
                }
            }
            Ins::Push { list, name, a } => {
                let v = own!(a);
                match list.and_then(|s| self.stack[base + s as usize].as_mut()) {
                    // Copies the items first if another name shares them.
                    Some(Value::List(items)) => Arc::make_mut(items).push(v),
                    _ => {
                        return Err(Halt::Error(format!(
                            "`{}` is not a list",
                            ir.texts[name as usize]
                        )));
                    }
                }
            }
            Ins::SetEntry {
                table,
                name,
                key,
                a,
            } => {
                let key = text_arg("set ...[...] to", own!(key))?;
                let v = own!(a);
                let name = &ir.texts[name as usize];
                if matches!(v, Value::Missing) {
                    return Err(Halt::Error(says::missing_in_table(name, &key)));
                }
                match table.and_then(|s| self.stack[base + s as usize].as_mut()) {
                    // Copies the entries first if another name shares them.
                    Some(Value::Table(t)) => {
                        Arc::make_mut(t).insert(key.compact(), v);
                    }
                    _ => return Err(Halt::Error(format!("`{name}` is not a table"))),
                }
            }
            Ins::Remove { table, name, key } => {
                let key = text_arg("remove ... from", own!(key))?;
                match table.and_then(|s| self.stack[base + s as usize].as_mut()) {
                    Some(Value::Table(t)) => {
                        // Nothing to copy when the key is not there.
                        if t.contains_key(key.as_str()) {
                            Arc::make_mut(t).remove(key.as_str());
                        }
                    }
                    _ => {
                        return Err(Halt::Error(format!(
                            "`{}` is not a table",
                            ir.texts[name as usize]
                        )));
                    }
                }
            }
            Ins::Ask { dst, ask } => {
                let v = self.vm_ask(ir, base, ask)?;
                set!(dst, v);
            }
            Ins::Together { t } => self.vm_together(ir, base, t)?,
            Ins::NoMatch { a } => {
                let subject = rd!(a);
                return Err(Halt::Error(says::no_when(subject)));
            }
            Ins::IterStart { list, at, a } => {
                let v = own!(a);
                if !matches!(v, Value::List(_)) {
                    return Err(Halt::Error(says::works_on("for each", "a list", v.kind())));
                }
                set!(list, v);
                set!(at, Value::Int(0));
            }
            Ins::Stop { a } => {
                let msg = rd!(a);
                return Err(Halt::Stop(msg.to_string()));
            }
            _ => unreachable!("not an instruction for `step`"),
        }
        Ok(())
    }

    /// `a + b`: two integers are added; otherwise `a` is taken (when it is a
    /// temporary) or copied, and `b` joined to it or added.
    fn vm_add(&mut self, ir: &Ir, base: usize, a: Op, b: Op) -> Result<Value, Halt> {
        let left = own(&mut self.stack, base, ir, a)?;
        let tb = take(&mut self.stack, base, b);
        let right = match &tb {
            Some(v) => v,
            None => read(&self.stack, base, ir, b)?,
        };
        if let (Value::Int(x), Value::Int(y)) = (&left, right) {
            return checked(x.checked_add(*y));
        }
        add(left, right)
    }

    /// `{ ... }`: a record.
    #[inline(never)]
    fn vm_record(&mut self, ir: &Ir, base: usize, rec: u32) -> Result<Value, Halt> {
        let rec = &ir.records[rec as usize];
        let regs = frame_at(&mut self.stack, base, ir);
        if rec.direct {
            let mut out = Record::with_capacity(rec.layout.len());
            // Reading these values cannot fail and each is used once:
            // they go straight to their fields.
            for (k, from) in rec.layout.iter() {
                let v = match from {
                    Some(i) => own_in(regs, ir, rec.values[*i])?,
                    None => rec.kind.clone().unwrap_or(Value::Missing),
                };
                out.push_last(k.clone(), v);
            }
            return Ok(Value::Record(out));
        }
        if !rec.place.is_empty() {
            // Each value, as it is worked out, straight to its field.
            let mut b = Record::builder(rec.layout.len());
            for (&op, &j) in rec.values.iter().zip(rec.place.iter()) {
                let v = own_in(regs, ir, op)?;
                match j {
                    super::ir::NO_FIELD => discard(Some(v)),
                    j => b.put_at(j as usize, rec.layout[j as usize].0.clone(), v),
                }
            }
            for (j, (k, from)) in rec.layout.iter().enumerate() {
                if from.is_none() {
                    b.put_at(j, k.clone(), rec.kind.clone().unwrap_or(Value::Missing));
                }
            }
            return Ok(Value::Record(b.finish()));
        }
        let mut out = Record::with_capacity(rec.layout.len());
        let mut given = self.spare();
        for &op in rec.values.iter() {
            match own_in(regs, ir, op) {
                Ok(v) => given.push(Some(v)),
                Err(h) => {
                    self.give_back(given);
                    return Err(h);
                }
            }
        }
        for (k, from) in rec.layout.iter() {
            let v = match from {
                Some(i) => given[*i].take(),
                None => rec.kind.clone(),
            };
            out.push_last(k.clone(), v.unwrap_or(Value::Missing));
        }
        self.give_back(given);
        Ok(Value::Record(out))
    }

    /// Runtime entry point: the built-ins with a fixed number of values.
    #[inline(never)]
    fn vm_builtin(
        &mut self,
        ir: &Ir,
        base: usize,
        f: Builtin,
        args: [Op; 3],
    ) -> Result<Value, Halt> {
        let p = self.p;
        let [a, b, c] = args;
        let take = |stack: &mut Vec<Option<Value>>, op: Op| take(stack, base, op);
        // Only the values the built-in takes.
        let arity = match f {
            Builtin::Part => 3,
            Builtin::Item | Builtin::Div | Builtin::Rem | Builtin::Text(..) => 2,
            _ => 1,
        };
        let ta = take(&mut self.stack, a);
        let tb = if arity >= 2 {
            take(&mut self.stack, b)
        } else {
            None
        };
        let tc = if arity == 3 {
            take(&mut self.stack, c)
        } else {
            None
        };
        let stack = &self.stack[..];
        fn look<'s>(
            t: &'s Option<Value>,
            stack: &'s [Option<Value>],
            base: usize,
            ir: &'s Ir,
            op: Op,
        ) -> Result<&'s Value, Halt> {
            match t {
                Some(v) => Ok(v),
                None => read(stack, base, ir, op),
            }
        }
        let look = |t, op| look(t, stack, base, ir, op);
        match f {
            Builtin::Count => match look(&ta, a)? {
                Value::List(items) => Ok(Value::Int(items.len() as i64)),
                Value::Text(s) => Ok(Value::Int(s.char_len() as i64)),
                Value::Table(t) => Ok(Value::Int(t.len() as i64)),
                other => Err(Halt::Error(says::works_on(
                    "count",
                    "a list, text or a table",
                    other.kind(),
                ))),
            },
            // The keys in Unicode code point order.
            Builtin::Keys => match look(&ta, a)? {
                Value::Table(t) => Ok(Value::list(
                    t.keys().map(|k| Value::Text(k.clone())).collect(),
                )),
                other => Err(Halt::Error(says::works_on("keys", "a table", other.kind()))),
            },
            Builtin::Sum(field) => {
                let v = look(&ta, a)?;
                let Value::List(items) = v else {
                    return Err(Halt::Error(says::works_on("sum", "a list", v.kind())));
                };
                let field = &*ir.texts[field as usize];
                let mut total = Value::Int(0);
                for it in items.iter() {
                    let v = match it {
                        Value::Record(r) => r.get(field).unwrap_or(&MISSING),
                        other => other,
                    };
                    total = arith(BinOp::Add, &total, v)?;
                }
                Ok(total)
            }
            Builtin::ReadFile => {
                let path = text_ref("read_file", look(&ta, a)?)?;
                read_project_file(p, path).map(Value::text)
            }
            Builtin::First | Builtin::Last => {
                let name = if matches!(f, Builtin::First) {
                    "first"
                } else {
                    "last"
                };
                match look(&ta, a)? {
                    Value::List(items) => {
                        let pick = if name == "first" {
                            items.first()
                        } else {
                            items.last()
                        };
                        pick.cloned()
                            .ok_or_else(|| Halt::Error(says::empty_list(name)))
                    }
                    other => Err(Halt::Error(says::works_on(name, "a list", other.kind()))),
                }
            }
            Builtin::Part => {
                let v = look(&ta, a)?;
                let from = int_ref("part", look(&tb, b)?)?;
                let to = int_ref("part", look(&tc, c)?)?;
                let (skip, take) = part_range(from, to);
                match v {
                    Value::List(items) => Ok(Value::list(
                        items.iter().skip(skip).take(take).cloned().collect(),
                    )),
                    Value::Text(t) => {
                        Ok(Value::Text(t.chars_range(skip, skip.saturating_add(take))))
                    }
                    other => Err(not_part(other)),
                }
            }
            Builtin::Item => {
                let list = look(&ta, a)?;
                item(list, look(&tb, b)?)
            }
            Builtin::Sort(field) => {
                let v = look(&ta, a)?;
                let Value::List(items) = v else {
                    return Err(Halt::Error(says::works_on("sort", "a list", v.kind())));
                };
                sort(items, field.map(|f| &*ir.texts[f as usize])).map(Value::list)
            }
            Builtin::Div | Builtin::Rem => {
                let name = if matches!(f, Builtin::Div) {
                    "div"
                } else {
                    "rem"
                };
                let x = int_ref(name, look(&ta, a)?)?;
                let y = int_ref(name, look(&tb, b)?)?;
                div_rem(name, x, y)
            }
            Builtin::Text(tf, name) => {
                let x = look(&ta, a)?;
                let y = look(&tb, b)?;
                text_builtin(&ir.texts[name as usize], tf, &[x, y])
            }
        }
    }

    /// Runtime entry point: the start of a flow run in place (the IR's
    /// `Inputs`), with the checks [`Runtime::vm_start`] makes.
    fn vm_inputs(&mut self, ir: &Ir, base: usize, info: u32) -> Result<(), Halt> {
        if self.depth >= self.max_depth() {
            return Err(too_deep(self.max_depth()));
        }
        let info = &ir.inlines[info as usize];
        for (reg, name, ..) in info.inputs.iter() {
            if self.stack[base + *reg as usize].is_none() {
                return Err(Halt::Error(format!(
                    "flow `{}` needs input `{name}`",
                    info.flow
                )));
            }
        }
        for (reg, name, schema, key, fits) in info.inputs.iter() {
            let at = base + *reg as usize;
            let Some(v) = &self.stack[at] else {
                continue;
            };
            if fits_as_is(*fits, *key, v) {
                continue;
            }
            match schema.conform(v) {
                Ok(typed) => {
                    if let Some(k) = key {
                        typed.set_shape(*k);
                    }
                    self.stack[at] = Some(typed);
                }
                Err(e) => return Err(Halt::Error(format!("input `{name}`: {e}"))),
            }
        }
        Ok(())
    }

    /// Runtime entry point: `run` (the IR's `Run`): works out the values
    /// given, finds the inputs of the flow run, and runs it. The values are
    /// kept above the frame, then moved into the new frame above them.
    #[inline(never)]
    fn vm_call(&mut self, ir: &Ir, base: usize, call: u32) -> Result<Value, Halt> {
        let c = &ir.calls[call as usize];
        let scratch = self.stack.len();
        for &op in c.args.iter() {
            match own(&mut self.stack, base, ir, op) {
                Ok(v) => self.stack.push(Some(v)),
                Err(h) => {
                    self.stack.truncate(scratch);
                    return Err(h);
                }
            }
        }
        let p = self.p;
        let Decl::Flow(flow) = &p.modules[c.module].ast.decls[c.decl] else {
            unreachable!("a call names a flow")
        };
        let callee = self.ir_of(c.id, c.module, c.decl);
        // Inputs not given explicitly are passed by name.
        let take = |stack: &mut Vec<Option<Value>>, from: From| match from {
            From::Arg(k) => stack[scratch + k].take(),
            From::Name(slot) => slot.and_then(|s| stack[base + s as usize].clone()),
        };
        let out = if callee.distinct_inputs {
            let nb = self.stack.len();
            self.stack.resize(nb + callee.regs as usize, None);
            for (&from, &slot) in c.inputs.iter().zip(callee.inputs.iter()) {
                self.stack[nb + slot as usize] = take(&mut self.stack, from);
            }
            self.vm_start(callee, nb)
        } else {
            let mut inputs = self.spare();
            for &from in c.inputs.iter() {
                inputs.push(take(&mut self.stack, from));
            }
            self.vm_enter(callee, flow, inputs)
        };
        self.stack.truncate(scratch);
        out
    }

    /// `run` in the loop of the virtual machine: makes the frame of the
    /// flow run and makes the checks of [`Runtime::vm_start`], when the
    /// flow is to run in the loop: gives its IR, its frame and where the
    /// values given start (the frame goes once it is back there). A flow
    /// that does not (it runs natively, or has two inputs of one name) is
    /// run here, and its value set in `dst`.
    #[inline(never)]
    fn vm_push(
        &mut self,
        ir: &Ir,
        base: usize,
        call: u32,
        dst: Reg,
    ) -> Result<Option<(&'p Ir, usize, usize)>, Halt> {
        let c = &ir.calls[call as usize];
        let callee = self.ir_of(c.id, c.module, c.decl);
        if !callee.distinct_inputs
            || self.engine == Engine::NativeDyn
                && native::code(&self.p.shapes.ir, callee, self.p.shapes.code_cache()).is_some()
        {
            let v = self.vm_call(ir, base, call)?;
            put(&mut self.stack[base + dst as usize], v);
            return Ok(None);
        }
        // The frame first; then the values given, in written order, each
        // straight into the register of its input.
        let nb = self.stack.len();
        push_frame(&mut self.stack, callee.regs as usize);
        // Both frames from one pointer to the stack: a second `&mut` of it
        // would invalidate the first (Stacked Borrows).
        let new = frame_at(&mut self.stack, nb, callee);
        assert!(base + ir.regs as usize <= nb, "the caller's frame is below");
        // SAFETY: the caller's frame, in bounds below the callee's.
        let regs = unsafe { new.sub(nb - base) };
        for (&op, input) in c.args.iter().zip(c.arg_input.iter()) {
            match own_in(regs, ir, op) {
                // SAFETY: an input's register is in the new frame.
                Ok(v) => match input {
                    Some(i) => put(
                        unsafe { &mut *new.add(callee.inputs[*i as usize] as usize) },
                        v,
                    ),
                    None => discard(Some(v)),
                },
                Err(h) => {
                    drop_frame(&mut self.stack, nb);
                    return Err(h);
                }
            }
        }
        for (from, &slot) in c.inputs.iter().zip(callee.inputs.iter()) {
            // Inputs not given explicitly are passed by name.
            if let From::Name(Some(s)) = *from {
                // SAFETY: registers of the two frames (the new one above).
                unsafe {
                    let v = (*regs.add(s as usize)).clone();
                    put_opt(&mut *new.add(slot as usize), v);
                }
            }
        }
        if let Err(h) = self.vm_check(callee, nb) {
            drop_frame(&mut self.stack, nb);
            return Err(h);
        }
        self.depth += 1;
        Ok(Some((callee, nb, nb)))
    }

    /// Runtime entry point: `ask`.
    fn vm_ask(&mut self, ir: &Ir, base: usize, ask: u32) -> Result<Value, Halt> {
        let a = &ir.asks[ask as usize];
        let values: Vec<(String, Value)> = match &a.about {
            AskAbout::Given(list) => {
                let mut out = Vec::with_capacity(list.len());
                for (name, op) in list.iter() {
                    out.push((name.clone(), own(&mut self.stack, base, ir, *op)?));
                }
                out
            }
            AskAbout::Inputs(inputs) => inputs
                .iter()
                .map(|(name, slot)| {
                    let v = slot.and_then(|s| self.stack[base + s as usize].clone());
                    (name.clone(), v.unwrap_or(Value::Missing))
                })
                .collect(),
        };
        let Decl::Flow(flow) = &self.p.modules[ir.module].ast.decls[ir.decl] else {
            unreachable!("the IR of a flow")
        };
        let q = Question {
            m: ir.module,
            flow: &flow.name.name,
            name: &a.name,
            prompt: &a.prompt,
            answer: &a.answer,
            using: a.using.as_deref(),
            with: &a.with,
            fallback: a.fallback,
        };
        self.ask_with(&q, values)
    }

    /// One branch of `together`, on the frame at `base`: its value.
    fn vm_branch(&mut self, ir: &Ir, base: usize, start: u32) -> Result<Value, Halt> {
        self.exec(ir, base, start as usize)
    }

    /// Runtime entry point: `together`. Each branch runs on its own thread
    /// with a copy of the frame (values are shared, never changed), unless
    /// [`Runtime::in_order`], and waits for all. Branches read the values
    /// from before the block and each makes one new value; `prom check`
    /// makes sure no branch reads another's. The results, the path and the
    /// trace are merged in the order the branches are written, and when
    /// several fail, the first one written decides, so a run never depends
    /// on which branch happened to finish first. When one fails, the
    /// questions the others asked are still recorded (when
    /// [`Runtime::record`] is set), in written order, marked `failed_block`.
    #[cfg(not(target_arch = "wasm32"))]
    fn vm_together(&mut self, ir: &Ir, base: usize, t: u32) -> Result<(), Halt> {
        if self.in_order {
            return self.vm_together_in_order(ir, base, t);
        }
        let branches = &ir.togethers[t as usize];
        type Done = (Result<Value, Halt>, Vec<TraceEntry>, Vec<StepKey>);
        let (p, ai, depth, record, engine) =
            (self.p, self.ai, self.depth, self.record, self.engine);
        let irs = &self.irs;
        let frame = &self.stack[base..base + ir.regs as usize];
        let results: Vec<Done> = std::thread::scope(|scope| {
            let handles: Vec<_> = branches
                .iter()
                .map(|&(_, start)| {
                    let builder = std::thread::Builder::new().stack_size(STACK_BYTES);
                    builder.spawn_scoped(scope, move || {
                        let mut rt = Runtime {
                            p,
                            ai,
                            path: vec![],
                            trace: vec![],
                            depth,
                            spare: vec![],
                            in_order: false,
                            record,
                            engine,
                            trusted: false,
                            keep_given: false,
                            irs: irs.clone(),
                            stack: frame.to_vec(),
                            frames: vec![],
                            tvm: super::tvm::Stack::default(),
                        };
                        let done = rt.vm_branch(ir, 0, start);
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
        for ((r, trace, path), &(slot, _)) in results.into_iter().zip(branches.iter()) {
            if let Ok(value) = r {
                self.stack[base + slot as usize] = Some(value);
            }
            self.trace.extend(trace);
            self.path.extend(path);
        }
        Ok(())
    }

    #[cfg(target_arch = "wasm32")]
    fn vm_together(&mut self, ir: &Ir, base: usize, t: u32) -> Result<(), Halt> {
        self.vm_together_in_order(ir, base, t)
    }

    fn vm_together_in_order(&mut self, ir: &Ir, base: usize, t: u32) -> Result<(), Halt> {
        let branches = &ir.togethers[t as usize];
        let mut done: Vec<(Reg, Value)> = Vec::with_capacity(branches.len());
        let mark = self.trace.len();
        for &(slot, start) in branches.iter() {
            match self.vm_branch(ir, base, start) {
                Ok(v) => done.push((slot, v)),
                Err(halt) => {
                    for t in &mut self.trace[mark..] {
                        t.failed_block = self.record;
                    }
                    return Err(halt);
                }
            }
        }
        for (slot, value) in done {
            self.stack[base + slot as usize] = Some(value);
        }
        Ok(())
    }
}
