//! Compiling the IR of a flow to machine code with Cranelift.
//!
//! The registers stay where the virtual machine keeps them: in the
//! runtime's register stack, one [`Option<Value>`] each. Generated code
//! reads and writes them in place:
//!
//! - **Inline**, for the common case of the instructions that are about
//!   whole numbers, numbers, yes/no and `missing` (values with nothing to
//!   free): it checks each register's tag, does the work, and writes the
//!   result. When a check fails (a value of another kind, an overflow, a
//!   register holding a value that must be freed), it calls the kernel for
//!   that instruction instead, which then does exactly what the virtual
//!   machine does, error messages included.
//! - **Through the kernel** for everything else (texts, lists, records,
//!   built-ins, `run`, `ask`, `stop`): one call of [`prom_rt_step`], the
//!   runtime entry point that runs one instruction as the virtual machine
//!   does (`Runtime::vm_step`) and says which instruction comes next.
//!
//! Control flow is native: each block of the IR is a block of machine code,
//! and jumps and branches are machine jumps.
//!
//! A flow with an instruction the native engine does not compile yet
//! (`together`, whose branches run on other threads) runs on the virtual
//! machine, whole.

use super::super::ir::{Builtin, Fits, Ins, Ir, Op};
use super::super::text_fn::TextFn;
use super::super::vm::{IrCache, Step, fast_count, path, switch_to};
use super::super::{Halt, MAX_DEPTH, MISSING, Runtime, is_text_of};
use super::NativeStats;
use crate::ast::BinOp;
use crate::cache::bytes::{Reader, Writer};
use crate::cache::{build_key, entry_path, hash128, read_entry, write_entry};
use crate::value::Value;
use cranelift_codegen::binemit::Reloc;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block, BlockArg, ExtFuncData, ExternalName, FuncRef, InstBuilder, MemFlagsData,
    Signature, UserExternalName, UserFuncName, Value as V, types,
};
use cranelift_codegen::isa::TargetIsa;
use cranelift_codegen::{Context, RelocTarget};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Switch};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{
    FuncId, Linkage, Module, ModuleReloc, ModuleRelocTarget, default_libcall_names,
};
use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(in crate::runtime) const AVAILABLE: bool = true;

/// A flow compiled to machine code.
pub(crate) type NativeFn = unsafe extern "C" fn(*mut Ctx) -> i64;

/// What generated code and the kernel share while a flow runs natively.
#[repr(C)]
pub(crate) struct Ctx {
    /// The flow's first register: generated code reads it again after every
    /// call of the kernel, which may have moved the register stack.
    regs: *mut Option<Value>,
    /// How deep flows run (`Runtime::depth`), read by the start of a flow
    /// run in place.
    depth: *const usize,
    /// The flow's constants (`Ir::consts`), and `missing`: generated code
    /// holds no address of its own, so it can be kept on disk and linked
    /// into an executable (`prom build`).
    consts: *const Value,
    missing: *const Value,
    rt: *mut c_void,
    ir: *const Ir,
    base: usize,
    /// The value the flow gave, or why it stopped.
    out: Option<Result<Value, Halt>>,
    /// A panic in the kernel, carried over the generated code.
    panic: Option<Box<dyn Any + Send>>,
}

/// The size of a register.
const SLOT: i32 = 32;

/// Where generated code finds the parts of [`Ctx`] it reads.
const AT_DEPTH: i32 = std::mem::offset_of!(Ctx, depth) as i32;
const AT_CONSTS: i32 = std::mem::offset_of!(Ctx, consts) as i32;
const AT_MISSING: i32 = std::mem::offset_of!(Ctx, missing) as i32;

/// Where the parts of a register are, checked once (see [`layout`]).
#[derive(Clone, Copy)]
struct Layout {
    /// The tag (the first byte) of a register with no value...
    none: u8,
    /// ... and of each kind of value with nothing to free.
    int: u8,
    num: u8,
    boolean: u8,
    missing: u8,
    /// The tag of a text, which needs freeing.
    text: u8,
}

impl Layout {
    /// The tags of the values with nothing to free, as bits.
    fn plain_mask(&self) -> i64 {
        [self.int, self.num, self.boolean, self.missing]
            .iter()
            .fold(0i64, |m, t| m | (1i64 << t))
    }
}

/// The layout of a register, if it is the one generated code assumes: a
/// one-byte tag first (`Value` is `repr(u8)`), a whole number or number in
/// the second word, yes/no in the second byte, and no value marked by a tag
/// of its own. `None` (nothing is compiled) otherwise.
fn layout() -> Option<Layout> {
    static LAYOUT: OnceLock<Option<Layout>> = OnceLock::new();
    *LAYOUT.get_or_init(probe)
}

fn probe() -> Option<Layout> {
    use std::mem::{align_of, size_of};
    if size_of::<Option<Value>>() != SLOT as usize
        || size_of::<Value>() != SLOT as usize
        || align_of::<Option<Value>>() < 8
    {
        return None;
    }
    // Only bytes that a value of that kind sets are read.
    fn byte(v: &Option<Value>, at: usize) -> u8 {
        unsafe { *(v as *const Option<Value> as *const u8).add(at) }
    }
    fn word(v: &Option<Value>) -> u64 {
        unsafe { std::ptr::read((v as *const Option<Value> as *const u8).add(8) as *const u64) }
    }
    let n = 0x0123_4567_89ab_cdef_i64;
    let int = Some(Value::Int(n));
    let neg = Some(Value::Int(-7));
    let num = Some(Value::Num(1.5));
    let yes = Some(Value::Bool(true));
    let no = Some(Value::Bool(false));
    let missing = Some(Value::Missing);
    let l = Layout {
        none: byte(&None, 0),
        int: byte(&int, 0),
        num: byte(&num, 0),
        boolean: byte(&yes, 0),
        missing: byte(&missing, 0),
        text: byte(&Some(Value::from("a")), 0),
    };
    let ok = word(&int) == n as u64
        && word(&neg) == -7i64 as u64
        && byte(&neg, 0) == l.int
        && word(&num) == 1.5f64.to_bits()
        && byte(&no, 0) == l.boolean
        && byte(&yes, 1) == 1
        && byte(&no, 1) == 0;
    let others = [
        Some(Value::Choice("a".into())),
        Some(Value::list(vec![])),
        Some(Value::record(Default::default())),
        Some(Value::table(Default::default())),
    ]
    .iter()
    .map(|v| byte(v, 0))
    .collect::<Vec<_>>();
    let mut tags = vec![l.none, l.int, l.num, l.boolean, l.missing, l.text];
    tags.extend(others);
    let distinct = tags
        .iter()
        .all(|t| tags.iter().filter(|u| *u == t).count() == 1);
    // The tags of values are bits of a mask (`Layout::plain_mask`).
    (ok && distinct && tags[1..].iter().all(|t| *t < 64)).then_some(l)
}

// ----- statistics -----

static NATIVE_FLOWS: AtomicUsize = AtomicUsize::new(0);
static INLINE_INS: AtomicUsize = AtomicUsize::new(0);
static KERNEL_INS: AtomicUsize = AtomicUsize::new(0);
static CACHED_FLOWS: AtomicUsize = AtomicUsize::new(0);
static COMPILE_NS: AtomicU64 = AtomicU64::new(0);
static VM_FLOWS: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());

fn fell_back(why: &str) {
    let mut m = VM_FLOWS.lock().unwrap_or_else(|e| e.into_inner());
    *m.entry(why.to_string()).or_default() += 1;
}

/// Counts what the typed native engine did (spec/typed.md §6.2.1) with the
/// native engine's: flows compiled (or found), from the cache, left to the
/// engines that interpret (and why), instructions inline and through the
/// kernel, and the time it took.
pub(in crate::runtime) fn note_typed(
    native: usize,
    cached: usize,
    interpreted: usize,
    why: &[String],
    inline: usize,
    kernel: usize,
    took: Duration,
) {
    NATIVE_FLOWS.fetch_add(native, Ordering::Relaxed);
    CACHED_FLOWS.fetch_add(cached, Ordering::Relaxed);
    INLINE_INS.fetch_add(inline, Ordering::Relaxed);
    KERNEL_INS.fetch_add(kernel, Ordering::Relaxed);
    COMPILE_NS.fetch_add(took.as_nanos() as u64, Ordering::Relaxed);
    let mut m = VM_FLOWS.lock().unwrap_or_else(|e| e.into_inner());
    if interpreted > 0 {
        *m.entry("not typed".to_string()).or_default() += interpreted;
    }
    for w in why {
        *m.entry(w.clone()).or_default() += 1;
    }
}

pub(in crate::runtime) fn stats() -> NativeStats {
    let vm = VM_FLOWS.lock().unwrap_or_else(|e| e.into_inner());
    NativeStats {
        native_flows: NATIVE_FLOWS.load(Ordering::Relaxed),
        cached_flows: CACHED_FLOWS.load(Ordering::Relaxed),
        vm_flows: vm.iter().map(|(k, v)| (k.clone(), *v)).collect(),
        inline_instructions: INLINE_INS.load(Ordering::Relaxed),
        kernel_instructions: KERNEL_INS.load(Ordering::Relaxed),
        compile_time: Duration::from_nanos(COMPILE_NS.load(Ordering::Relaxed)),
    }
}

// ----- the runtime kernel, as generated code calls it -----

/// Runtime entry point for generated code: runs instruction `pc` of the
/// flow as the virtual machine does ([`Runtime::vm_step`]). Gives the next
/// instruction; or `-2` when the flow returned and `-1` when it failed (the
/// value or the failure in [`Ctx::out`]).
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn prom_rt_step(ctx: *mut Ctx, pc: i64) -> i64 {
    // SAFETY: generated code passes the context `run` made, whose runtime
    // and IR outlive the call; nothing else uses them meanwhile.
    let c = unsafe { &mut *ctx };
    let rt = unsafe { &mut *(c.rt as *mut Runtime) };
    let ir = unsafe { &*c.ir };
    let base = c.base;
    let r = catch_unwind(AssertUnwindSafe(|| rt.vm_step(ir, base, pc as usize)));
    // SAFETY: the frame is still on the stack.
    c.regs = unsafe { rt.stack.as_mut_ptr().add(base) };
    match r {
        Ok(Ok(Step::At(next))) => next as i64,
        Ok(Ok(Step::Ret(v))) => {
            c.out = Some(Ok(v));
            -2
        }
        Ok(Err(h)) => {
            c.out = Some(Err(h));
            -1
        }
        Err(p) => {
            c.panic = Some(p);
            -1
        }
    }
}

/// Runtime entry point for generated code: register `reg` of the frame
/// has no value any more (what it held is freed).
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn prom_rt_clear(ctx: *mut Ctx, reg: i64) {
    // SAFETY: as for `prom_rt_step`.
    let c = unsafe { &mut *ctx };
    let rt = unsafe { &mut *(c.rt as *mut Runtime) };
    let old = rt.stack[c.base + reg as usize].take();
    // Freeing a value runs no code of the program, but may panic.
    if let Err(p) = catch_unwind(AssertUnwindSafe(|| drop(old))) {
        c.panic = Some(p);
    }
}

/// Kernel helper for generated code: the value at path `p` of the running
/// flow, lent; null when reading it fails (generated code then runs the
/// instruction in the kernel, which fails as the virtual machine does).
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn prom_rt_path(ctx: *mut Ctx, p: i64) -> *const Value {
    // SAFETY: as for `prom_rt_step`; the value is read before anything
    // changes the frame.
    let c = unsafe { &*ctx };
    let rt = unsafe { &*(c.rt as *const Runtime) };
    let ir = unsafe { &*c.ir };
    let base = c.base;
    match catch_unwind(AssertUnwindSafe(|| {
        path(&rt.stack, base, ir, p as u32)
            .ok()
            .map(|v| v as *const Value)
    })) {
        Ok(Some(v)) => v,
        _ => std::ptr::null(),
    }
}

/// Kernel helper for generated code: whether `v` is text `text` of the
/// running flow (`a is "text"`, as the language compares: text, an answer,
/// or a choice with fields of that option); 1 or 0.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn prom_rt_is_text(ctx: *mut Ctx, v: *const Value, text: i64) -> i64 {
    // SAFETY: `v` is a value generated code lent (a register, a constant
    // or a field), alive for the call; the context is as for
    // `prom_rt_step`.
    let (c, v) = unsafe { (&*ctx, &*v) };
    let ir = unsafe { &*c.ir };
    catch_unwind(AssertUnwindSafe(|| {
        i64::from(is_text_of(v, &ir.texts[text as usize]))
    }))
    .unwrap_or(-1)
}

/// Kernel helper for generated code: the instruction a `when` on written
/// texts (`Switch`) on `v` goes to.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn prom_rt_switch(ctx: *mut Ctx, v: *const Value, table: i64) -> i64 {
    // SAFETY: as for `prom_rt_is_text`.
    let (c, v) = unsafe { (&*ctx, &*v) };
    let ir = unsafe { &*c.ir };
    catch_unwind(AssertUnwindSafe(|| {
        i64::from(switch_to(&ir.switches[table as usize], v))
    }))
    .unwrap_or(-1)
}

/// Kernel helper for generated code: `count(v)` (`length` when `length`
/// is 1) when it cannot fail; -1 otherwise (the kernel then runs it).
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn prom_rt_count(v: *const Value, length: i64) -> i64 {
    // SAFETY: as for `prom_rt_is_text`.
    let v = unsafe { &*v };
    let f = if length == 1 {
        Builtin::Text(TextFn::Length, 0)
    } else {
        Builtin::Count
    };
    fast_count(v, f).unwrap_or(-1)
}

/// Runs the compiled flow `f` (whose IR is `ir`) on the frame at `base`.
pub(in crate::runtime) fn run(
    rt: &mut Runtime,
    ir: &Ir,
    base: usize,
    f: NativeFn,
) -> Result<Value, Halt> {
    let regs = unsafe { rt.stack.as_mut_ptr().add(base) };
    let depth: *const usize = &rt.depth;
    let rt: *mut Runtime = rt;
    let mut ctx = Ctx {
        regs,
        depth,
        consts: ir.consts.as_ptr(),
        missing: &MISSING,
        rt: rt.cast(),
        ir,
        base,
        out: None,
        panic: None,
    };
    // SAFETY: `f` was compiled from `ir`; its frame (`ir.regs` registers
    // from `base`) is on the stack.
    let r = unsafe { f(&mut ctx) };
    if let Some(p) = ctx.panic.take() {
        std::panic::resume_unwind(p);
    }
    match ctx.out.take() {
        Some(out) => out,
        None => Err(Halt::Error(format!(
            "the native code of a flow ended without a result ({r})"
        ))),
    }
}

// ----- compiling -----

/// The kernel functions generated code calls, by number: a relocation of
/// compiled code names one by its number, so that code kept on disk
/// (`.prom-cache/native/`) or written to an object file (`prom build`) is
/// linked to the kernel of the process that runs it.
pub(crate) const KERNEL: [&str; 6] = [
    "prom_rt_step",
    "prom_rt_clear",
    "prom_rt_path",
    "prom_rt_is_text",
    "prom_rt_switch",
    "prom_rt_count",
];

/// The signature of each function of [`KERNEL`], in that order.
pub(crate) fn kernel_signatures(isa: &dyn TargetIsa) -> [Signature; 6] {
    let (ptr, int) = (isa.pointer_type(), types::I64);
    let sig = |params: &[types::Type], ret: Option<types::Type>| {
        let mut s = Signature::new(isa.default_call_conv());
        s.params.extend(params.iter().map(|&t| AbiParam::new(t)));
        s.returns.extend(ret.map(AbiParam::new));
        s
    };
    [
        sig(&[ptr, int], Some(int)),
        sig(&[ptr, int], None),
        sig(&[ptr, int], Some(ptr)),
        sig(&[ptr, ptr, int], Some(int)),
        sig(&[ptr, ptr, int], Some(int)),
        sig(&[ptr, int], Some(int)),
    ]
}

/// The signature of a compiled flow ([`NativeFn`]): `(ctx) -> status`.
pub(crate) fn flow_signature(isa: &dyn TargetIsa) -> Signature {
    let mut s = Signature::new(isa.default_call_conv());
    s.params.push(AbiParam::new(isa.pointer_type()));
    s.returns.push(AbiParam::new(types::I64));
    s
}

/// The kinds of relocation compiled code may hold, by number (in the
/// cache): those Cranelift uses to call a function on the hosts the native
/// engine runs on.
const RELOCS: [Reloc; 11] = [
    Reloc::Abs4,
    Reloc::Abs8,
    Reloc::X86PCRel4,
    Reloc::X86CallPCRel4,
    Reloc::X86CallPLTRel4,
    Reloc::X86GOTPCRel4,
    Reloc::Arm64Call,
    Reloc::Aarch64AdrGotPage21,
    Reloc::Aarch64Ld64GotLo12Nc,
    Reloc::Aarch64AdrPrelPgHi21,
    Reloc::Aarch64AddAbsLo12Nc,
];

/// The machine code of one flow ([`generate`]). It holds no address: the
/// registers, the constants and `missing` are found through the context,
/// and the kernel through relocations, so the code can be kept on disk and
/// linked into another process or an executable.
pub(crate) struct Machine {
    pub align: u64,
    pub bytes: Vec<u8>,
    /// Where the code names a kernel function: the offset, the kind of
    /// relocation, the function's number in [`KERNEL`] and the addend.
    pub relocs: Vec<(u32, Reloc, u8, i64)>,
    /// How many instructions were compiled inline, and through the kernel.
    pub inline: usize,
    pub kernel: usize,
}

impl Machine {
    /// The relocations for a module whose kernel functions are `kernel`.
    pub(crate) fn module_relocs(&self, kernel: &[FuncId; 6]) -> Vec<ModuleReloc> {
        self.relocs
            .iter()
            .map(|&(offset, kind, f, addend)| ModuleReloc {
                offset,
                kind,
                name: ModuleRelocTarget::user(0, kernel[f as usize].as_u32()),
                addend,
            })
            .collect()
    }

    /// As kept in an entry of the cache.
    fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.uint(self.align);
        w.uint(self.inline as u64);
        w.uint(self.kernel as u64);
        w.len(self.relocs.len());
        for &(offset, kind, f, addend) in &self.relocs {
            let kind = RELOCS.iter().position(|k| *k == kind).unwrap_or(usize::MAX);
            w.uint(u64::from(offset));
            w.uint(kind as u64);
            w.u8(f);
            w.int(addend);
        }
        w.len(self.bytes.len());
        w.buf.extend_from_slice(&self.bytes);
        w.buf
    }

    /// An entry of the cache, if it makes sense: each relocation of a known
    /// kind, naming a kernel function, inside the code.
    fn decode(bytes: &[u8]) -> Option<Machine> {
        let mut r = Reader::new(bytes);
        let align = r.uint()?;
        let inline = r.uint()? as usize;
        let kernel = r.uint()? as usize;
        let n = r.uint()? as usize;
        let mut relocs = Vec::with_capacity(n.min(bytes.len()));
        for _ in 0..n {
            let offset = u32::try_from(r.uint()?).ok()?;
            let kind = *RELOCS.get(usize::try_from(r.uint()?).ok()?)?;
            let f = r.u8()?;
            let addend = r.int()?;
            if usize::from(f) >= KERNEL.len() {
                return None;
            }
            relocs.push((offset, kind, f, addend));
        }
        let len = usize::try_from(r.uint()?).ok()?;
        let code = r.bytes(len)?.to_vec();
        let fits = relocs.iter().all(|&(offset, kind, ..)| {
            let size = if kind == Reloc::Abs8 { 8 } else { 4 };
            (offset as usize).saturating_add(size) <= code.len()
        });
        (r.at_end() && fits && align.is_power_of_two() && align <= 4096).then_some(Machine {
            align,
            bytes: code,
            relocs,
            inline,
            kernel,
        })
    }
}

/// Why flow `ir` cannot be compiled, if it cannot.
fn not_compiled(ir: &Ir) -> Option<&'static str> {
    if layout().is_none() {
        return Some("the layout of values is not the expected one");
    }
    if ir.code.iter().any(|i| matches!(i, Ins::Together { .. })) {
        return Some("together");
    }
    None
}

/// Compiles flow `ir` to machine code for `isa`. An error says why the
/// flow runs on the virtual machine instead.
pub(crate) fn generate(
    isa: &dyn TargetIsa,
    cx: &mut Context,
    fctx: &mut FunctionBuilderContext,
    ir: &Ir,
) -> Result<Machine, String> {
    if let Some(why) = not_compiled(ir) {
        return Err(why.into());
    }
    let lay = layout().expect("checked above");
    cx.clear();
    cx.func.signature = flow_signature(isa);
    cx.func.name = UserFuncName::user(1, 0);
    let (inline, kernel) = {
        let mut b = FunctionBuilder::new(&mut cx.func, fctx);
        let mut refs = vec![];
        for (i, sig) in kernel_signatures(isa).into_iter().enumerate() {
            let signature = b.import_signature(sig);
            let name = b
                .func
                .declare_imported_user_function(UserExternalName::new(0, i as u32));
            refs.push(b.import_function(ExtFuncData {
                name: ExternalName::user(name),
                signature,
                colocated: false,
                patchable: false,
            }));
        }
        let helpers = Helpers {
            path: refs[2],
            is_text: refs[3],
            switch: refs[4],
            count: refs[5],
        };
        let mut g = Gen::new(&mut b, ir, lay, refs[0], refs[1], helpers);
        g.flow();
        let counts = (g.inline, g.kernel);
        b.seal_all_blocks();
        b.finalize(isa.frontend_config());
        counts
    };
    let (bytes, align, raw) = {
        let code = cx
            .compile(isa, &mut ControlPlane::default())
            .map_err(|e| format!("cranelift: {:?}", e.inner))?;
        (
            code.code_buffer().to_vec(),
            code.buffer.min_alignment,
            code.buffer.relocs().to_vec(),
        )
    };
    let mut relocs = vec![];
    for r in raw {
        let f = match &r.target {
            RelocTarget::ExternalName(ExternalName::User(u)) => {
                Some(cx.func.params.user_named_funcs()[*u].index)
            }
            _ => None,
        };
        match f {
            Some(f) if (f as usize) < KERNEL.len() && RELOCS.contains(&r.kind) => {
                relocs.push((r.offset, r.kind, f as u8, r.addend))
            }
            _ => return Err(format!("a relocation of kind {:?}", r.kind)),
        }
    }
    cx.clear();
    Ok(Machine {
        align: u64::from(align),
        bytes,
        relocs,
        inline,
        kernel,
    })
}

/// What the machine code of `ir` is made from, hashed: the instructions,
/// the registers, the constants (whole numbers, numbers and yes/no are
/// written into the code; of the others, only their kind is looked at),
/// the labels each switch jumps to and the inputs of flows run in place.
/// Two flows with the same fingerprint compile to the same code (with the
/// same build of prom: see [`native_key`]).
pub(crate) fn fingerprint(ir: &Ir) -> u128 {
    use std::fmt::Write;
    let mut s = String::new();
    let _ = write!(
        s,
        "regs {} vars {}\ncode {:?}\nconsts",
        ir.regs, ir.vars, ir.code
    );
    for c in &ir.consts {
        let _ = match c {
            Value::Int(n) => write!(s, " i{n}"),
            Value::Num(x) => write!(s, " n{:016x}", x.to_bits()),
            Value::Bool(b) => write!(s, " b{}", u8::from(*b)),
            Value::Missing => write!(s, " m"),
            Value::Text(_) => write!(s, " t"),
            Value::Choice(_) => write!(s, " c"),
            Value::List(_) => write!(s, " l"),
            Value::Record(_) => write!(s, " r"),
            Value::Table(_) => write!(s, " T"),
        };
    }
    let _ = write!(s, "\ntexts {}\nswitches", ir.texts.len());
    for sw in &ir.switches {
        let mut labels: Vec<u32> = sw.small.iter().map(|(_, l)| *l).collect();
        let mut more: Vec<u32> = sw.map.values().copied().collect();
        more.sort_unstable();
        labels.extend(more);
        let _ = write!(s, " {:?}/{}", labels, sw.default);
    }
    s.push_str("\ninlines");
    for i in &ir.inlines {
        let inputs: Vec<(u32, Fits)> = i.inputs.iter().map(|x| (x.0, x.4)).collect();
        let _ = write!(s, " {inputs:?}");
    }
    hash128(&[s.as_bytes()])
}

/// What else the machine code depends on, in the key of each entry of the
/// cache: the version of prom and the sources and build it comes from
/// (`build.rs`), the target and the settings of the code generator, and
/// the layout of values.
fn native_key(isa: &dyn TargetIsa) -> String {
    let isa_flags: Vec<String> = isa.isa_flags().iter().map(|f| f.to_string()).collect();
    let lay = layout().map(|l| {
        [l.none, l.int, l.num, l.boolean, l.missing, l.text]
            .map(|t| t.to_string())
            .join(",")
    });
    format!(
        "{} native {} {} {} {} layout {}",
        build_key(),
        env!("PROM_NATIVE_BUILD"),
        isa.triple(),
        isa.flags().to_string().replace('\n', " "),
        isa_flags.join(" "),
        lay.unwrap_or_default()
    )
}

/// The project root whose `.prom-cache/native/` keeps compiled code, if
/// the cache is on (see [`super::set_native_cache`]).
static CACHE_ROOT: Mutex<Option<PathBuf>> = Mutex::new(None);

pub(in crate::runtime) fn set_cache(root: Option<PathBuf>) {
    *CACHE_ROOT.lock().unwrap_or_else(|e| e.into_inner()) = root;
}

pub(in crate::runtime) fn cache_root() -> Option<PathBuf> {
    CACHE_ROOT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The machine code of the flows of a program built with `prom build`, by
/// fingerprint: when set, flows are never compiled in the process.
static AHEAD: OnceLock<HashMap<u128, NativeFn>> = OnceLock::new();

pub(in crate::runtime) fn set_ahead_of_time(code: HashMap<u128, NativeFn>) {
    let _ = AHEAD.set(code);
}

/// The compiled code of a project's flows (in [`IrCache`]): freed with it.
#[derive(Default)]
pub(crate) struct Jit(Mutex<Option<State>>);

struct State {
    module: JITModule,
    cx: Context,
    fctx: FunctionBuilderContext,
    /// Of a compiled flow: `(ctx) -> status`.
    sig: Signature,
    /// The functions of [`KERNEL`], in that order.
    kernel: [FuncId; 6],
    /// [`native_key`].
    key: String,
}

/// The kernel helpers generated code calls besides `prom_rt_step` and
/// `prom_rt_clear`.
#[derive(Clone, Copy)]
struct Helpers<F> {
    path: F,
    is_text: F,
    switch: F,
    count: F,
}

// SAFETY: the module is only used under the lock; the code it holds is
// read-only once finalized.
unsafe impl Send for State {}

impl Drop for Jit {
    fn drop(&mut self) {
        let state = self.0.get_mut().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(s) = state {
            // SAFETY: the IR that points at this code belongs to the same
            // project, and no runtime of it is running.
            unsafe { s.module.free_memory() };
        }
    }
}

impl State {
    fn new() -> Result<State, String> {
        let verify = if cfg!(debug_assertions) {
            "true"
        } else {
            "false"
        };
        let mut b = JITBuilder::with_flags(
            &[("opt_level", "none"), ("enable_verifier", verify)],
            default_libcall_names(),
        )
        .map_err(|e| e.to_string())?;
        let addresses: [*const u8; 6] = [
            prom_rt_step as *const u8,
            prom_rt_clear as *const u8,
            prom_rt_path as *const u8,
            prom_rt_is_text as *const u8,
            prom_rt_switch as *const u8,
            prom_rt_count as *const u8,
        ];
        for (name, at) in KERNEL.iter().zip(addresses) {
            b.symbol(*name, at);
        }
        let mut module = JITModule::new(b);
        let sigs = kernel_signatures(module.isa());
        let mut kernel = vec![];
        for (name, sig) in KERNEL.iter().zip(&sigs) {
            kernel.push(
                module
                    .declare_function(name, Linkage::Import, sig)
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(State {
            cx: module.make_context(),
            sig: flow_signature(module.isa()),
            key: native_key(module.isa()),
            module,
            fctx: FunctionBuilderContext::new(),
            kernel: kernel.try_into().expect("one for each kernel function"),
        })
    }
}

/// The compiled code of flow `ir`, compiled the first time (or found in
/// the cache, or in the program `prom build` made); `None` when it runs on
/// the virtual machine. `root` is where the project keeps the code of its
/// flows whatever [`set_cache`] says (`Shapes::keep_code_in`).
pub(in crate::runtime) fn code(cache: &IrCache, ir: &Ir, root: Option<&Path>) -> Option<NativeFn> {
    if let Some(f) = ir.native.get() {
        return *f;
    }
    if let Some(ahead) = AHEAD.get() {
        return *ir.native.get_or_init(|| {
            let f = match not_compiled(ir) {
                Some(why) => Err(why),
                None => ahead
                    .get(&fingerprint(ir))
                    .copied()
                    .ok_or("not in the program prom build made"),
            };
            match f {
                Ok(f) => {
                    NATIVE_FLOWS.fetch_add(1, Ordering::Relaxed);
                    Some(f)
                }
                Err(why) => {
                    fell_back(why);
                    None
                }
            }
        });
    }
    *ir.native.get_or_init(|| {
        let started = Instant::now();
        let f = cache.1.compile(ir, root);
        COMPILE_NS.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        match f {
            Ok(f) => {
                NATIVE_FLOWS.fetch_add(1, Ordering::Relaxed);
                Some(f)
            }
            Err(why) => {
                fell_back(&why);
                None
            }
        }
    })
}

impl Jit {
    fn compile(&self, ir: &Ir, root: Option<&Path>) -> Result<NativeFn, String> {
        if let Some(why) = not_compiled(ir) {
            return Err(why.into());
        }
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(State::new()?);
        }
        let st = guard.as_mut().expect("made above");
        // The cache: an entry is found by the key and the fingerprint, and
        // used only when both match and its checksum is right.
        let root = root.map(Path::to_path_buf).or_else(cache_root);
        let entry = root.map(|root| {
            let fp = format!("{:032x}", fingerprint(ir));
            (entry_path(&root, "native", &st.key, &fp), fp)
        });
        let cached = entry
            .as_ref()
            .and_then(|(path, fp)| read_entry(path, &st.key, fp))
            .and_then(|payload| Machine::decode(&payload));
        let machine = match cached {
            Some(m) => {
                CACHED_FLOWS.fetch_add(1, Ordering::Relaxed);
                m
            }
            None => {
                let m = generate(st.module.isa(), &mut st.cx, &mut st.fctx, ir)?;
                if let Some((path, fp)) = &entry {
                    write_entry(path, &st.key, fp, &m.encode());
                }
                m
            }
        };
        let id = st
            .module
            .declare_anonymous_function(&st.sig)
            .map_err(|e| e.to_string())?;
        st.module
            .define_function_bytes(
                id,
                machine.align,
                &machine.bytes,
                &machine.module_relocs(&st.kernel),
            )
            .map_err(|e| e.to_string())?;
        st.module
            .finalize_definitions()
            .map_err(|e| e.to_string())?;
        INLINE_INS.fetch_add(machine.inline, Ordering::Relaxed);
        KERNEL_INS.fetch_add(machine.kernel, Ordering::Relaxed);
        let ptr = st.module.get_finalized_function(id);
        // SAFETY: the function was compiled with the signature of `NativeFn`.
        Ok(unsafe { std::mem::transmute::<*const u8, NativeFn>(ptr) })
    }
}

/// An operand that may hold a whole number: one written in the program, or
/// a register (`take`: a temporary the instruction takes).
#[derive(Clone, Copy)]
enum IntSrc {
    Imm(i64),
    Reg(u32, bool),
    /// A field read from a variable (`Op::Path`).
    Path(u32),
}

/// Builds the function of one flow.
struct Gen<'g, 'b> {
    b: &'g mut FunctionBuilder<'b>,
    ir: &'g Ir,
    lay: Layout,
    step: FuncRef,
    clear: FuncRef,
    helpers: Helpers<FuncRef>,
    ctx: V,
    /// The block of each instruction that starts one.
    blocks: Vec<Option<Block>>,
    /// Returns its parameter: `-2` returned, `-1` failed.
    exit: Block,
    inline: usize,
    kernel: usize,
}

/// Memory generated code touches: registers and the context, always
/// aligned and valid.
fn mem() -> MemFlagsData {
    MemFlagsData::trusted()
}

impl<'g, 'b> Gen<'g, 'b> {
    fn new(
        b: &'g mut FunctionBuilder<'b>,
        ir: &'g Ir,
        lay: Layout,
        step: FuncRef,
        clear: FuncRef,
        helpers: Helpers<FuncRef>,
    ) -> Self {
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let ctx = b.block_params(entry)[0];
        let exit = b.create_block();
        b.append_block_param(exit, types::I64);
        Gen {
            b,
            ir,
            lay,
            step,
            clear,
            helpers,
            ctx,
            blocks: vec![],
            exit,
            inline: 0,
            kernel: 0,
        }
    }

    /// The labels instruction `ins` may jump to (not counting the next
    /// instruction).
    fn targets(&self, ins: &Ins) -> Vec<u32> {
        match *ins {
            Ins::Jmp { to } => vec![to],
            Ins::Br { t, f, .. }
            | Ins::BrCmp { t, f, .. }
            | Ins::BrCmpInt { t, f, .. }
            | Ins::BrText { t, f, .. }
            | Ins::BrEq { t, f, .. }
            | Ins::BrIn { t, f, .. }
            | Ins::BrMissing { t, f, .. }
            | Ins::BrSet { t, f, .. } => vec![t, f],
            Ins::Switch { table, .. } => {
                let s = &self.ir.switches[table as usize];
                let mut all: Vec<u32> = s.small.iter().map(|(_, l)| *l).collect();
                all.extend(s.map.values().copied());
                all.push(s.default);
                all.sort_unstable();
                all.dedup();
                all
            }
            Ins::IterNext { exit, .. } | Ins::RangeNext { exit, .. } => vec![exit],
            _ => vec![],
        }
    }

    /// Whether instruction `ins` may go on to the next one.
    fn falls_through(ins: &Ins) -> bool {
        !matches!(
            ins,
            Ins::Jmp { .. }
                | Ins::Br { .. }
                | Ins::BrCmp { .. }
                | Ins::BrCmpInt { .. }
                | Ins::BrText { .. }
                | Ins::BrEq { .. }
                | Ins::BrIn { .. }
                | Ins::BrMissing { .. }
                | Ins::BrSet { .. }
                | Ins::Switch { .. }
                | Ins::Ret { .. }
                | Ins::Fail { .. }
                | Ins::NoMatch { .. }
                | Ins::Stop { .. }
        )
    }

    /// The instructions that may come after instruction `pc`.
    fn successors(&self, pc: usize) -> Vec<u32> {
        let ins = &self.ir.code[pc];
        let mut s = self.targets(ins);
        if Self::falls_through(ins) {
            s.push(pc as u32 + 1);
        }
        s.sort_unstable();
        s.dedup();
        s
    }

    fn flow(&mut self) {
        let n = self.ir.code.len();
        // A block starts at the first instruction, at every label, and
        // after every instruction that jumps.
        let mut leader = vec![false; n + 1];
        leader[0] = true;
        for (pc, ins) in self.ir.code.iter().enumerate() {
            let targets = self.targets(ins);
            if !targets.is_empty() || !Self::falls_through(ins) {
                leader[pc + 1] = true;
            }
            for t in targets {
                leader[t as usize] = true;
            }
        }
        self.blocks = leader
            .iter()
            .take(n)
            .map(|&l| l.then(|| self.b.create_block()))
            .collect();
        let first = self.block(0);
        self.b.ins().jump(first, &[]);
        let mut open = false;
        for pc in 0..n {
            match self.blocks[pc] {
                Some(bl) => {
                    if open {
                        self.b.ins().jump(bl, &[]);
                    }
                    self.b.switch_to_block(bl);
                }
                None if !open => {
                    // Code no jump reaches.
                    let bl = self.b.create_block();
                    self.b.switch_to_block(bl);
                }
                None => {}
            }
            open = self.ins(pc);
        }
        if open {
            self.b
                .ins()
                .trap(cranelift_codegen::ir::TrapCode::unwrap_user(1));
        }
        let exit = self.exit;
        self.b.switch_to_block(exit);
        let r = self.b.block_params(exit)[0];
        self.b.ins().return_(&[r]);
    }

    fn block(&self, pc: u32) -> Block {
        self.blocks[pc as usize].expect("a jump goes to the start of a block")
    }

    // ----- registers -----

    fn regs(&mut self) -> V {
        let ptr = self.b.func.dfg.value_type(self.ctx);
        self.b.ins().load(ptr, mem(), self.ctx, 0)
    }

    fn slot(&mut self, r: u32) -> V {
        let regs = self.regs();
        self.b
            .ins()
            .iadd_imm_s(regs, i64::from(r) * i64::from(SLOT))
    }

    fn tag(&mut self, addr: V) -> V {
        self.b.ins().uload8(types::I32, mem(), addr, 0)
    }

    fn tag_is(&mut self, tag: V, t: u8) -> V {
        self.b.ins().icmp_imm_s(IntCC::Equal, tag, i64::from(t))
    }

    /// Whether a register with this tag holds a value with nothing to free
    /// (a whole number, a number, yes/no or `missing`).
    fn plain_value(&mut self, tag: V) -> V {
        let mask = self.b.ins().iconst(types::I64, self.lay.plain_mask());
        let t = self.b.ins().uextend(types::I64, tag);
        let small = self.b.ins().icmp_imm_u(IntCC::UnsignedLessThan, t, 64);
        let shift = self.b.ins().band_imm_u(t, 63);
        let bit = self.b.ins().ushr(mask, shift);
        let bit = self.b.ins().band_imm_u(bit, 1);
        let set = self.b.ins().icmp_imm_u(IntCC::NotEqual, bit, 0);
        self.b.ins().band(small, set)
    }

    /// Whether a register with this tag holds nothing to free: no value,
    /// or a plain one.
    fn plain(&mut self, tag: V) -> V {
        let value = self.plain_value(tag);
        let none = self.tag_is(tag, self.lay.none);
        self.b.ins().bor(value, none)
    }

    /// Goes on when `cond` holds, else to `slow`.
    fn guard(&mut self, cond: V, slow: Block) {
        let ok = self.b.create_block();
        self.b.ins().brif(cond, ok, &[], slow, &[]);
        self.b.switch_to_block(ok);
    }

    fn put_tag(&mut self, addr: V, t: u8) {
        let t = self.b.ins().iconst(types::I8, i64::from(t));
        self.b.ins().store(mem(), t, addr, 0);
    }

    fn put_int(&mut self, addr: V, n: V) {
        self.put_tag(addr, self.lay.int);
        self.b.ins().store(mem(), n, addr, 8);
    }

    fn put_bool(&mut self, addr: V, yes: V) {
        self.put_tag(addr, self.lay.boolean);
        self.b.ins().store(mem(), yes, addr, 1);
    }

    /// Copies a whole register that holds nothing to free.
    fn copy_slot(&mut self, from: V, to: V) {
        for at in [0, 8, 16, 24] {
            let w = self.b.ins().load(types::I64, mem(), from, at);
            self.b.ins().store(mem(), w, to, at);
        }
    }

    /// Where operand `op` may give a whole number from.
    fn int_src(&self, op: Op) -> Option<IntSrc> {
        match op {
            Op::Const(c) => match self.ir.consts[c as usize] {
                Value::Int(n) => Some(IntSrc::Imm(n)),
                _ => None,
            },
            Op::Tmp(r) => Some(IntSrc::Reg(r, true)),
            Op::Reg(r) | Op::Var(r, _) | Op::Move(r, _) => Some(IntSrc::Reg(r, false)),
            Op::Path(p) => Some(IntSrc::Path(p)),
        }
    }

    /// The address of the value operand `op` reads, lent; to `slow` when
    /// reading a field fails. `None` for a temporary (its value must be
    /// taken and freed: the kernel does that).
    fn value_of(&mut self, op: Op, slow: Block) -> Option<V> {
        Some(match op {
            Op::Tmp(_) => return None,
            Op::Const(c) => self.const_addr(c),
            // A register with no value reads as the constant (a variable)
            // or `missing` (a temporary).
            Op::Var(r, _) | Op::Move(r, _) | Op::Reg(r) => {
                let other = match op {
                    Op::Var(_, c) | Op::Move(_, c) => self.const_addr(c),
                    _ => {
                        let ptr = self.b.func.dfg.value_type(self.ctx);
                        self.b.ins().load(ptr, mem(), self.ctx, AT_MISSING)
                    }
                };
                let s = self.slot(r);
                let t = self.tag(s);
                let none = self.tag_is(t, self.lay.none);
                self.b.ins().select(none, other, s)
            }
            Op::Path(p) => self.path(p, slow),
        })
    }

    /// The address of constant `c` of the flow.
    fn const_addr(&mut self, c: u32) -> V {
        let ptr = self.b.func.dfg.value_type(self.ctx);
        let consts = self.b.ins().load(ptr, mem(), self.ctx, AT_CONSTS);
        self.b
            .ins()
            .iadd_imm_s(consts, i64::from(c) * i64::from(SLOT))
    }

    /// The address of the value at path `p`, or to `slow`.
    fn path(&mut self, p: u32, slow: Block) -> V {
        let p = self.b.ins().iconst(types::I64, i64::from(p));
        let call = self.b.ins().call(self.helpers.path, &[self.ctx, p]);
        let v = self.b.inst_results(call)[0];
        let ok = self.b.ins().icmp_imm_u(IntCC::NotEqual, v, 0);
        self.guard(ok, slow);
        v
    }

    /// The whole number of `src`, or to `slow`.
    fn int(&mut self, src: IntSrc, slow: Block) -> V {
        match src {
            IntSrc::Imm(n) => self.b.ins().iconst(types::I64, n),
            IntSrc::Reg(r, _) => {
                let a = self.slot(r);
                let t = self.tag(a);
                let is = self.tag_is(t, self.lay.int);
                self.guard(is, slow);
                self.b.ins().load(types::I64, mem(), a, 8)
            }
            IntSrc::Path(p) => {
                let a = self.path(p, slow);
                let t = self.tag(a);
                let is = self.tag_is(t, self.lay.int);
                self.guard(is, slow);
                self.b.ins().load(types::I64, mem(), a, 8)
            }
        }
    }

    /// Takes the value of each temporary in `srcs` (nothing to free: the
    /// fast path only runs on plain values).
    fn take(&mut self, srcs: &[IntSrc]) {
        for s in srcs {
            if let IntSrc::Reg(r, true) = *s {
                let a = self.slot(r);
                self.put_tag(a, self.lay.none);
            }
        }
    }

    /// Goes on when `dst` holds nothing to free, else to `slow`.
    fn writable(&mut self, dst: u32, slow: Block) -> V {
        let a = self.slot(dst);
        let t = self.tag(a);
        let ok = self.plain(t);
        self.guard(ok, slow);
        a
    }

    /// The register `op` reads, for the operands that are one.
    fn reg_of(op: Op) -> Option<(u32, bool)> {
        match op {
            Op::Tmp(r) => Some((r, true)),
            Op::Reg(r) | Op::Var(r, _) | Op::Move(r, _) => Some((r, false)),
            _ => None,
        }
    }

    // ----- the kernel -----

    /// Runs instruction `pc` in the kernel: the status, or the next
    /// instruction.
    fn call_step(&mut self, pc: usize) -> V {
        let pc = self.b.ins().iconst(types::I64, pc as i64);
        let call = self.b.ins().call(self.step, &[self.ctx, pc]);
        self.b.inst_results(call)[0]
    }

    /// Goes to the instruction `r` names, one of `succs`, or leaves with
    /// `r` when it is a status.
    fn dispatch(&mut self, r: V, succs: &[u32]) {
        let exit = self.exit;
        match succs {
            [] => {
                self.b.ins().jump(exit, &[BlockArg::Value(r)]);
            }
            [only] => {
                let to = self.block(*only);
                let ok = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, r, 0);
                self.b.ins().brif(ok, to, &[], exit, &[BlockArg::Value(r)]);
            }
            _ => {
                let bad = self.b.create_block();
                let mut sw = Switch::new();
                for s in succs {
                    sw.set_entry(u128::from(*s), self.block(*s));
                }
                sw.emit(self.b, r, bad);
                self.b.switch_to_block(bad);
                self.b.ins().jump(exit, &[BlockArg::Value(r)]);
            }
        }
    }

    /// Instruction `pc` through the kernel only. Whether the block is still
    /// open.
    fn through_kernel(&mut self, pc: usize) -> bool {
        self.kernel += 1;
        let ins = self.ir.code[pc];
        let r = self.call_step(pc);
        if Self::falls_through(&ins) && self.targets(&ins).is_empty() {
            let (cont, fresh) = self.next(pc);
            let ok = self
                .b
                .ins()
                .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, r, 0);
            let exit = self.exit;
            self.b
                .ins()
                .brif(ok, cont, &[], exit, &[BlockArg::Value(r)]);
            return self.resume(cont, fresh);
        }
        let succs = self.successors(pc);
        self.dispatch(r, &succs);
        false
    }

    /// The block for what comes after instruction `pc`, which does not
    /// jump: the next instruction's, or a new one (`true`).
    fn next(&mut self, pc: usize) -> (Block, bool) {
        match self.blocks.get(pc + 1).copied().flatten() {
            Some(b) => (b, false),
            None => (self.b.create_block(), true),
        }
    }

    /// Goes on in `cont` when it is a new block. Whether the block is open.
    fn resume(&mut self, cont: Block, fresh: bool) -> bool {
        if fresh {
            self.b.switch_to_block(cont);
        }
        fresh
    }

    /// Instruction `pc`, which does not jump: `fast` does the common case
    /// (branching to `slow` when it does not apply), the kernel the rest.
    fn inline(&mut self, pc: usize, fast: impl FnOnce(&mut Self, Block)) -> bool {
        self.inline += 1;
        let slow = self.b.create_block();
        let (cont, fresh) = self.next(pc);
        fast(self, slow);
        self.b.ins().jump(cont, &[]);
        self.b.switch_to_block(slow);
        let r = self.call_step(pc);
        let ok = self
            .b
            .ins()
            .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, r, 0);
        let exit = self.exit;
        self.b
            .ins()
            .brif(ok, cont, &[], exit, &[BlockArg::Value(r)]);
        self.resume(cont, fresh)
    }

    /// Instruction `pc`, which jumps: `fast` does the common case and ends
    /// the block itself (branching to `slow` when it does not apply).
    fn inline_branch(&mut self, pc: usize, fast: impl FnOnce(&mut Self, Block)) -> bool {
        self.inline += 1;
        let slow = self.b.create_block();
        fast(self, slow);
        self.b.switch_to_block(slow);
        let r = self.call_step(pc);
        let succs = self.successors(pc);
        self.dispatch(r, &succs);
        false
    }

    /// Branches to `t` or `f` on `cond`.
    fn branch(&mut self, cond: V, t: u32, f: u32) {
        let (t, f) = (self.block(t), self.block(f));
        self.b.ins().brif(cond, t, &[], f, &[]);
    }

    fn compare_ints(&mut self, op: BinOp, x: V, y: V) -> V {
        // As the language compares numbers: as floating point.
        let x = self.b.ins().fcvt_from_sint(types::F64, x);
        let y = self.b.ins().fcvt_from_sint(types::F64, y);
        let cc = match op {
            BinOp::Eq => FloatCC::Equal,
            BinOp::Ne => FloatCC::NotEqual,
            BinOp::Lt => FloatCC::LessThan,
            BinOp::Le => FloatCC::LessThanOrEqual,
            BinOp::Gt => FloatCC::GreaterThan,
            _ => FloatCC::GreaterThanOrEqual,
        };
        self.b.ins().fcmp(cc, x, y)
    }

    // ----- instructions -----

    /// Compiles instruction `pc`. Whether the block is still open.
    fn ins(&mut self, pc: usize) -> bool {
        let lay = self.lay;
        match self.ir.code[pc] {
            Ins::Jmp { to } => {
                self.inline += 1;
                let to = self.block(to);
                self.b.ins().jump(to, &[]);
                false
            }
            Ins::Mov { dst, a } => match a {
                Op::Const(c) => {
                    let v = self.ir.consts[c as usize].clone();
                    match v {
                        Value::Int(_) | Value::Num(_) | Value::Bool(_) | Value::Missing => self
                            .inline(pc, |g, slow| {
                                let d = g.writable(dst, slow);
                                match v {
                                    Value::Int(n) => {
                                        let n = g.b.ins().iconst(types::I64, n);
                                        g.put_int(d, n);
                                    }
                                    Value::Num(x) => {
                                        g.put_tag(d, lay.num);
                                        let x = g.b.ins().iconst(types::I64, x.to_bits() as i64);
                                        g.b.ins().store(mem(), x, d, 8);
                                    }
                                    Value::Bool(yes) => {
                                        let yes = g.b.ins().iconst(types::I8, i64::from(yes));
                                        g.put_bool(d, yes);
                                    }
                                    _ => g.put_tag(d, lay.missing),
                                }
                            }),
                        _ => self.through_kernel(pc),
                    }
                }
                Op::Tmp(r) | Op::Reg(r) | Op::Var(r, _) | Op::Move(r, _) => {
                    let tmp = matches!(a, Op::Tmp(_));
                    let take = tmp && r != dst;
                    self.inline(pc, |g, slow| {
                        let s = g.slot(r);
                        let t = g.tag(s);
                        // A temporary's value is moved, whatever it is;
                        // others are copied, so only plain values.
                        let ok = if tmp {
                            g.b.ins()
                                .icmp_imm_u(IntCC::NotEqual, t, i64::from(lay.none))
                        } else {
                            g.plain_value(t)
                        };
                        g.guard(ok, slow);
                        let d = g.writable(dst, slow);
                        g.copy_slot(s, d);
                        if take {
                            g.put_tag(s, lay.none);
                        }
                    })
                }
                // A field that holds a plain value: copied.
                Op::Path(p) => self.inline(pc, |g, slow| {
                    let s = g.path(p, slow);
                    let t = g.tag(s);
                    let ok = g.plain_value(t);
                    g.guard(ok, slow);
                    let d = g.writable(dst, slow);
                    g.copy_slot(s, d);
                }),
            },
            Ins::Clear { dst } => self.inline(pc, |g, slow| {
                let d = g.writable(dst, slow);
                g.put_tag(d, lay.none);
            }),
            Ins::ClearRange { from, to } => {
                // A loop over the registers: those holding a plain value
                // are cleared here, the others by the kernel (which frees
                // what they hold).
                self.inline += 1;
                let (head, body, slow, step, done) = (
                    self.b.create_block(),
                    self.b.create_block(),
                    self.b.create_block(),
                    self.b.create_block(),
                    self.b.create_block(),
                );
                self.b.append_block_param(head, types::I64);
                let first = self.b.ins().iconst(types::I64, i64::from(from));
                self.b.ins().jump(head, &[BlockArg::Value(first)]);
                self.b.switch_to_block(head);
                let r = self.b.block_params(head)[0];
                let more = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::SignedLessThan, r, i64::from(to));
                self.b.ins().brif(more, body, &[], done, &[]);
                self.b.switch_to_block(body);
                let regs = self.regs();
                let off = self.b.ins().imul_imm_s(r, i64::from(SLOT));
                let s = self.b.ins().iadd(regs, off);
                let t = self.tag(s);
                let plain = self.plain(t);
                let fast = self.b.create_block();
                self.b.ins().brif(plain, fast, &[], slow, &[]);
                self.b.switch_to_block(fast);
                self.put_tag(s, lay.none);
                self.b.ins().jump(step, &[]);
                self.b.switch_to_block(slow);
                self.b.ins().call(self.clear, &[self.ctx, r]);
                self.b.ins().jump(step, &[]);
                self.b.switch_to_block(step);
                let next = self.b.ins().iadd_imm_s(r, 1);
                self.b.ins().jump(head, &[BlockArg::Value(next)]);
                self.b.switch_to_block(done);
                true
            }
            Ins::Inputs { info } => {
                let inputs = &self.ir.inlines[info as usize].inputs;
                let tags: Option<Vec<(u32, u8)>> = inputs
                    .iter()
                    .map(|(reg, _, _, _, fits)| match fits {
                        Fits::Int => Some((*reg, lay.int)),
                        Fits::Bool => Some((*reg, lay.boolean)),
                        Fits::Text => Some((*reg, lay.text)),
                        Fits::Other => None,
                    })
                    .collect();
                match tags {
                    // Each input is there and fits as it is: nothing to do
                    // but check how deep flows run.
                    Some(tags) => self.inline(pc, |g, slow| {
                        let ptr = g.b.func.dfg.value_type(g.ctx);
                        let at = g.b.ins().load(ptr, mem(), g.ctx, AT_DEPTH);
                        let depth = g.b.ins().load(types::I64, mem(), at, 0);
                        let ok =
                            g.b.ins()
                                .icmp_imm_u(IntCC::UnsignedLessThan, depth, MAX_DEPTH as i64);
                        g.guard(ok, slow);
                        for (reg, tag) in tags {
                            let s = g.slot(reg);
                            let t = g.tag(s);
                            let fits = g.tag_is(t, tag);
                            g.guard(fits, slow);
                        }
                    }),
                    None => self.through_kernel(pc),
                }
            }
            Ins::Copy { dst, src } => self.inline(pc, |g, slow| {
                let s = g.slot(src);
                let t = g.tag(s);
                let ok = g.plain(t);
                g.guard(ok, slow);
                let d = g.writable(dst, slow);
                g.copy_slot(s, d);
            }),
            Ins::NeedInt { a, .. } => match self.int_src(a) {
                Some(IntSrc::Imm(_)) => {
                    self.inline += 1;
                    true
                }
                Some(src) => self.inline(pc, |g, slow| {
                    g.int(src, slow);
                }),
                None => self.through_kernel(pc),
            },
            Ins::AddInt { dst, a, b }
            | Ins::SubInt { dst, a, b }
            | Ins::MulInt { dst, a, b }
            | Ins::Add { dst, a, b } => {
                let ins = self.ir.code[pc];
                let op = match ins {
                    Ins::SubInt { .. } => BinOp::Sub,
                    Ins::MulInt { .. } => BinOp::Mul,
                    _ => BinOp::Add,
                };
                // `AddInt` reads its values; the others take temporaries.
                let takes = !matches!(ins, Ins::AddInt { .. });
                self.arith(pc, op, dst, a, b, takes)
            }
            Ins::Bin { op, dst, a, b } => match op {
                BinOp::Sub | BinOp::Mul => self.arith(pc, op, dst, a, b, true),
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    match (self.int_src(a), self.int_src(b)) {
                        (Some(sa), Some(sb)) => self.inline(pc, |g, slow| {
                            let x = g.int(sa, slow);
                            let y = g.int(sb, slow);
                            let d = g.writable(dst, slow);
                            let c = g.compare_ints(op, x, y);
                            g.take(&[sa, sb]);
                            g.put_bool(d, c);
                        }),
                        _ => self.through_kernel(pc),
                    }
                }
                _ => self.through_kernel(pc),
            },
            Ins::Call {
                f: f @ (Builtin::Div | Builtin::Rem),
                dst,
                args: [a, b, _],
            } => match (self.int_src(a), self.int_src(b)) {
                (Some(sa), Some(sb)) if !matches!(sb, IntSrc::Imm(y) if y <= 0) => {
                    self.inline(pc, |g, slow| {
                        let x = g.int(sa, slow);
                        let y = g.int(sb, slow);
                        if let IntSrc::Reg(..) = sb {
                            let pos = g.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, y, 0);
                            g.guard(pos, slow);
                        }
                        let d = g.writable(dst, slow);
                        // A positive divisor: rounding down.
                        let q = g.b.ins().sdiv(x, y);
                        let r = g.b.ins().srem(x, y);
                        let neg = g.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
                        let v = if matches!(f, Builtin::Div) {
                            let q1 = g.b.ins().iadd_imm_s(q, -1);
                            g.b.ins().select(neg, q1, q)
                        } else {
                            let r1 = g.b.ins().iadd(r, y);
                            g.b.ins().select(neg, r1, r)
                        };
                        g.take(&[sa, sb]);
                        g.put_int(d, v);
                    })
                }
                _ => self.through_kernel(pc),
            },
            Ins::Br { a, t, f } => match a {
                Op::Const(c) => match self.ir.consts[c as usize] {
                    Value::Bool(yes) => {
                        self.inline += 1;
                        let to = self.block(if yes { t } else { f });
                        self.b.ins().jump(to, &[]);
                        false
                    }
                    _ => self.through_kernel(pc),
                },
                op => match Self::reg_of(op) {
                    Some((r, take)) => self.inline_branch(pc, |g, slow| {
                        let s = g.slot(r);
                        let tg = g.tag(s);
                        let is = g.tag_is(tg, lay.boolean);
                        g.guard(is, slow);
                        let v = g.b.ins().uload8(types::I32, mem(), s, 1);
                        if take {
                            g.put_tag(s, lay.none);
                        }
                        g.branch(v, t, f);
                    }),
                    None => self.through_kernel(pc),
                },
            },
            Ins::BrCmp { op, a, b, t, f } | Ins::BrCmpInt { op, a, b, t, f } => {
                match (self.int_src(a), self.int_src(b)) {
                    (Some(sa), Some(sb)) => self.inline_branch(pc, |g, slow| {
                        let x = g.int(sa, slow);
                        let y = g.int(sb, slow);
                        let c = g.compare_ints(op, x, y);
                        g.take(&[sa, sb]);
                        g.branch(c, t, f);
                    }),
                    _ => self.through_kernel(pc),
                }
            }
            Ins::BrSet { slot, t, f } => {
                self.inline += 1;
                let s = self.slot(slot);
                let tg = self.tag(s);
                let set = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::NotEqual, tg, i64::from(lay.none));
                self.branch(set, t, f);
                false
            }
            Ins::BrMissing { a, t, f } => match Self::reg_of(a) {
                Some((r, take)) => self.inline_branch(pc, |g, slow| {
                    let s = g.slot(r);
                    let tg = g.tag(s);
                    let ok = g.plain_value(tg);
                    g.guard(ok, slow);
                    let missing = g.tag_is(tg, lay.missing);
                    if take {
                        g.put_tag(s, lay.none);
                    }
                    g.branch(missing, t, f);
                }),
                None => self.through_kernel(pc),
            },
            Ins::RangeNext {
                cur,
                end,
                item,
                exit,
            } => self.inline_branch(pc, |g, slow| {
                let c = g.int(IntSrc::Reg(cur, false), slow);
                let e = g.int(IntSrc::Reg(end, false), slow);
                let d = g.writable(item, slow);
                let past = g.b.ins().icmp(IntCC::SignedGreaterThan, c, e);
                let body = g.b.create_block();
                let out = g.block(exit);
                g.b.ins().brif(past, out, &[], body, &[]);
                g.b.switch_to_block(body);
                g.put_int(d, c);
                // `cur` has no value once the last number is given.
                let at = g.slot(cur);
                let next = g.b.ins().iadd_imm_s(c, 1);
                g.b.ins().store(mem(), next, at, 8);
                let last = g.b.ins().icmp(IntCC::Equal, c, e);
                let none = g.b.ins().iconst(types::I8, i64::from(lay.none));
                let int = g.b.ins().iconst(types::I8, i64::from(lay.int));
                let tag = g.b.ins().select(last, none, int);
                g.b.ins().store(mem(), tag, at, 0);
                let to = g.block(pc as u32 + 1);
                g.b.ins().jump(to, &[]);
            }),
            Ins::Tick { counter, limit, .. } => self.inline(pc, |g, slow| {
                let s = g.slot(counter);
                let tg = g.tag(s);
                let int = g.tag_is(tg, lay.int);
                let none = g.tag_is(tg, lay.none);
                let ok = g.b.ins().bor(int, none);
                g.guard(ok, slow);
                let n = g.b.ins().load(types::I64, mem(), s, 8);
                let zero = g.b.ins().iconst(types::I64, 0);
                let n = g.b.ins().select(int, n, zero);
                let limit = g.b.ins().iconst(types::I64, limit as i64);
                let under = g.b.ins().icmp(IntCC::UnsignedLessThan, n, limit);
                g.guard(under, slow);
                let n1 = g.b.ins().iadd_imm_s(n, 1);
                g.put_int(s, n1);
            }),
            // `a is "text"`: compared by the kernel's helper, without
            // running the instruction there.
            Ins::BrText { a, text, eq, t, f } if !matches!(a, Op::Tmp(_)) => {
                self.inline_branch(pc, |g, slow| {
                    let v = g.value_of(a, slow).expect("not a temporary");
                    let yes = g.is_text(v, text, slow);
                    let c = if eq {
                        yes
                    } else {
                        g.b.ins().bxor_imm_u(yes, 1)
                    };
                    g.branch(c, t, f);
                })
            }
            Ins::IsText { dst, a, text, eq } if !matches!(a, Op::Tmp(_)) => {
                self.inline(pc, |g, slow| {
                    let v = g.value_of(a, slow).expect("not a temporary");
                    let yes = g.is_text(v, text, slow);
                    let d = g.writable(dst, slow);
                    let c = if eq {
                        yes
                    } else {
                        g.b.ins().bxor_imm_u(yes, 1)
                    };
                    let c = g.b.ins().ireduce(types::I8, c);
                    g.put_bool(d, c);
                })
            }
            Ins::Switch { a, table } if !matches!(a, Op::Tmp(_)) => {
                let succs = self.successors(pc);
                self.inline_branch(pc, |g, slow| {
                    let v = g.value_of(a, slow).expect("not a temporary");
                    let table = g.b.ins().iconst(types::I64, i64::from(table));
                    let call = g.b.ins().call(g.helpers.switch, &[g.ctx, v, table]);
                    let to = g.b.inst_results(call)[0];
                    let ok = g.b.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, to, 0);
                    g.guard(ok, slow);
                    g.dispatch(to, &succs);
                })
            }
            Ins::Call {
                f: f @ (Builtin::Count | Builtin::Text(TextFn::Length, _)),
                dst,
                args: [a, ..],
            } if !matches!(a, Op::Tmp(_)) => self.inline(pc, |g, slow| {
                let v = g.value_of(a, slow).expect("not a temporary");
                let length =
                    g.b.ins()
                        .iconst(types::I64, i64::from(matches!(f, Builtin::Text(..))));
                let call = g.b.ins().call(g.helpers.count, &[v, length]);
                let n = g.b.inst_results(call)[0];
                let ok = g.b.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, n, 0);
                g.guard(ok, slow);
                let d = g.writable(dst, slow);
                g.put_int(d, n);
            }),
            _ => self.through_kernel(pc),
        }
    }

    /// Whether the value at `v` is text `text` of the flow (1 or 0), or to
    /// `slow`.
    fn is_text(&mut self, v: V, text: u32, slow: Block) -> V {
        let text = self.b.ins().iconst(types::I64, i64::from(text));
        let call = self
            .b
            .ins()
            .call(self.helpers.is_text, &[self.ctx, v, text]);
        let yes = self.b.inst_results(call)[0];
        let ok = self
            .b
            .ins()
            .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, yes, 0);
        self.guard(ok, slow);
        yes
    }

    /// `a + b`, `a - b`, `a * b` on two whole numbers, checked for overflow.
    fn arith(&mut self, pc: usize, op: BinOp, dst: u32, a: Op, b: Op, takes: bool) -> bool {
        let (Some(sa), Some(sb)) = (self.int_src(a), self.int_src(b)) else {
            return self.through_kernel(pc);
        };
        self.inline(pc, |g, slow| {
            let x = g.int(sa, slow);
            let y = g.int(sb, slow);
            let d = g.writable(dst, slow);
            let (v, overflow) = match op {
                BinOp::Sub => g.b.ins().ssub_overflow(x, y),
                BinOp::Mul => g.b.ins().smul_overflow(x, y),
                _ => g.b.ins().sadd_overflow(x, y),
            };
            let fits = g.b.ins().icmp_imm_s(IntCC::Equal, overflow, 0);
            g.guard(fits, slow);
            if takes {
                g.take(&[sa, sb]);
            }
            g.put_int(d, v);
        })
    }
}
