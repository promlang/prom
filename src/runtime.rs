//! The interpreter: runs flows, asks the AI only at `ask`, and records the
//! path (which questions ran, in order).
//!
//! It assumes the project passed `prom check`; problems that check rules out
//! are reported as plain errors here rather than diagnosed again.

use crate::ast::*;
use crate::project::{Model, Project, name_key};
use crate::value::{BuildAddress, FieldSchema, OptionSchema, Payload, Record, Schema, Text, Value};
use std::collections::HashMap;
use std::path::{Component, Path};
use std::sync::{Arc, Mutex, Weak};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// `value!(rt, fr, e, held)`: a look at the value of `e`, lent where it can
/// be (see [`lend`]), otherwise worked out into `held`, a variable declared
/// before it and kept as long as the look.
macro_rules! value {
    ($rt:expr, $fr:expr, $e:expr, $held:ident) => {
        match lend($fr, $e) {
            Some(v) => v,
            None => {
                $held = $rt.eval($fr, $e)?;
                &$held
            }
        }
    };
}

mod code;
mod ir;
mod native;
pub(crate) mod says;
pub mod tir;
mod tvm;
mod vm;
use code::{About, AskCode, Branch, Call, Code, Ex, From, RunCode, Slot, St, TextFn};
#[cfg(prom_native)]
pub use native::PROM_RT_ABI;
pub use native::{
    NativeObject, NativeStats, native_object, native_stats, set_native_cache, use_native_code,
    use_typed_native_code,
};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use tvm::KeptAhead;
pub use tvm::compile_in_background;
pub use tvm::count_blocks;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use tvm::kept_program_there;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use tvm::linked::{
    Built as LinkedBuilt, Linking, build as build_linked, pad_for as pad_linked,
};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use tvm::{GivenTyped, TakenTyped};
pub use vm::Engine;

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
    /// Set by the [`Ai`] that answers when the answer was taken from the
    /// answer cache (`--reuse-answers`) instead of asked again.
    pub from_cache: std::cell::Cell<bool>,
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
    /// The answer was taken from the answer cache (`--reuse-answers`), not
    /// asked again.
    pub from_cache: bool,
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

/// The values of a running flow: a slot for each variable, input and loop
/// item (see [`code`]), `None` while it has no value. The branches of
/// `together` read the frame from before the block in place (never copied,
/// never changed).
struct Frame<'c, 'p> {
    code: &'c Code<'p>,
    slots: Vec<Option<Value>>,
}

/// The shape of a record type or of a choice with fields, kept in
/// [`Shapes`].
/// The fields of each record type and the options of each choice with
/// fields met in the inputs of flows, by the address of the declaration, so
/// that every input of a type shares one shape, in every run of a project,
/// and a value checked for one flow is known to fit all of them (see
/// [`crate::value::Payload`]). Kept in the [`Project`], whose declarations
/// never move or change.
///
/// It also keeps the IR of the flows of the project, lowered the first time
/// a run needs one ([`vm::IrCache`]).
///
/// And where the record types and choices are declared, by name: for each
/// module that declares one, the first declaration of that name there
/// ([`Runtime::type_decl`]), so finding a type does not look through every
/// declaration of the project.
///
/// And the types the checker worked out ([`crate::types::Types`]), which
/// lowering uses ([`Runtime::checked_types`]).
#[derive(Default)]
pub struct Shapes {
    shapes: std::sync::RwLock<HashMap<usize, Shape>>,
    ir: vm::IrCache,
    types: std::sync::OnceLock<HashMap<String, Vec<(usize, usize)>>>,
    checked: std::sync::OnceLock<crate::types::Types>,
    /// How `checked` is worked out when nothing set it, for a project read
    /// by the front end written in prom: by the prom checker
    /// (`crate::selfhost`, spec/typed.md §6.56); else [`default_types`].
    type_with: std::sync::OnceLock<fn(&Project) -> crate::types::Types>,
    /// What the prom checker gave of the types lowering takes, not read
    /// yet: read by `type_with` when a flow is first lowered.
    typing: Mutex<Option<Value>>,
    /// The machine code of the flows of `typed` (`PROM_ENGINE=native`).
    /// Before `typed`, so that it goes first: a thread compiling it reads
    /// `typed` until it is stopped.
    #[cfg(prom_native)]
    typed_native: std::sync::OnceLock<Box<tvm::Native>>,
    /// The machine code of `typed`, read from the cache and loaded while
    /// `typed` is made, when its types are known before ([`Runtime::prepare`],
    /// spec/typed.md §6.12): taken by the first that makes `typed_native`.
    #[cfg(prom_native)]
    code_ahead: Mutex<Option<std::thread::JoinHandle<Option<tvm::LoadedPack>>>>,
    /// The flows ready for the typed engine (`PROM_ENGINE=vm`).
    typed: std::sync::OnceLock<Box<tvm::Program>>,
    /// Where the native engines (`native`, `native-dyn`) keep the code
    /// of this project's flows whatever [`set_native_cache`] says: the
    /// built-in selfhost programs keep theirs in the user's cache
    /// (`crate::selfhost`), the same for every project they check.
    code_cache: std::sync::OnceLock<std::path::PathBuf>,
    /// Where the typed program of this project (its type table and the
    /// TIR of its flows) is kept between processes, and the key of its
    /// entry ([`Shapes::keep_program_in`]): the selfhost programs keep
    /// theirs in the user's cache.
    program_cache: std::sync::OnceLock<(std::path::PathBuf, String)>,
    /// The typed program read from there, checked: `None` when there is
    /// none (no cache, a miss). Read once, when the typed engines first
    /// need the program's types ([`Runtime::program_types`]).
    kept: std::sync::OnceLock<Option<tvm::KeptProgram>>,
    /// That program, being read since before the project was made
    /// ([`Shapes::read_program_ahead`]): taken by `kept`.
    #[cfg(not(target_arch = "wasm32"))]
    kept_ahead: Mutex<Option<tvm::KeptAhead>>,
    /// What writing the typed program to `program_cache` needs besides the
    /// program, when it was made here rather than read
    /// ([`Runtime::keep_program`]).
    to_keep: Mutex<Option<tvm::ToKeep>>,
    /// The program of this project linked into prom, when it is (the
    /// selfhost programs', [`Shapes::link`], spec/typed.md §6.50).
    linked: std::sync::OnceLock<Linked>,
}

/// A project's program linked into prom (spec/typed.md §6.50; in the
/// WebAssembly playground too, without machine code, §6.63): the bytes
/// of its typed program (`tvm::linked`), of what its machine code needs
/// and where that code is (`native` only), and the project with every
/// tree, for a run that leaves the typed engines.
pub(crate) struct Linked {
    pub program: &'static [u8],
    #[cfg_attr(not(prom_native), allow(dead_code))]
    pub native: &'static [u8],
    /// The first byte of the machine code linked into prom, if any.
    #[cfg_attr(not(prom_native), allow(dead_code))]
    pub code: Option<&'static u8>,
    pub whole: fn() -> &'static Project,
    /// The program read (and its code put in place) on a thread of its
    /// own while the project is made.
    #[cfg(not(target_arch = "wasm32"))]
    pub ahead: tvm::linked::Ahead,
    /// The code put in place by `ahead`, until the engine takes it.
    #[cfg(prom_native)]
    pub native_read: Mutex<Option<Box<tvm::Native>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Linked {
    /// The program of `program`, its machine code (`native`, `code`) and
    /// the project with every tree (`whole`): starts reading the program.
    pub fn new(
        program: &'static [u8],
        native: &'static [u8],
        code: Option<&'static u8>,
        whole: fn() -> &'static Project,
    ) -> Linked {
        Linked {
            program,
            native,
            code,
            whole,
            ahead: tvm::linked::Ahead::start(program, native, code),
            #[cfg(prom_native)]
            native_read: Mutex::new(None),
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl Linked {
    /// The program of `program`, without machine code, and the project
    /// with every tree (`whole`): read when it is first needed, there
    /// being no thread to read it on meanwhile (spec/typed.md §6.63).
    pub fn new(program: &'static [u8], whole: fn() -> &'static Project) -> Linked {
        Linked {
            program,
            native: &[],
            code: None,
            whole,
        }
    }
}

/// The types lowering takes for a project nothing said how to type
/// ([`Runtime::checked_types`]): the prom checker's (spec/typed.md §6.60).
/// In the browser playground every project the playground runs is typed by
/// the check that loads it (`selfhost::load_memory`); one that was not
/// (with errors, never run) gets none, as there (§6.59).
fn default_types(p: &Project) -> crate::types::Types {
    #[cfg(not(target_arch = "wasm32"))]
    return crate::selfhost::types_of_project(p);
    #[cfg(target_arch = "wasm32")]
    return crate::selfhost::types_again(p);
}

impl Shapes {
    /// Forgets the types kept, when the trees of the project are replaced
    /// (`crate::selfhost::load_cached`): they are found by the addresses of
    /// the old trees.
    pub(crate) fn clear_types(&mut self) {
        self.checked.take();
        #[cfg(prom_native)]
        {
            self.typed_native.take();
            let ahead = self
                .code_ahead
                .get_mut()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(Ok(Some(code))) = ahead.map(std::thread::JoinHandle::join) {
                code.free();
            }
        }
        self.typed.take();
        self.kept.take();
        self.to_keep
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    /// Keeps `types` as the types lowering takes ([`Runtime::checked_types`]),
    /// unless they are kept already.
    pub(crate) fn set_checked(&self, types: crate::types::Types) {
        let _ = self.checked.set(types);
    }

    /// Keeps what the prom checker gave of the types lowering takes, for
    /// `type_with` to read when a flow is first lowered (spec/typed.md
    /// §6.56).
    pub(crate) fn give_typing(&self, typing: Value) {
        *self.typing.lock().unwrap_or_else(|e| e.into_inner()) = Some(typing);
    }

    /// A copy of what [`Shapes::give_typing`] kept, left there: what `prom
    /// build` carries into the executable (spec/typed.md §6.58).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn typing_now(&self) -> Option<Value> {
        self.typing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Takes what [`Shapes::give_typing`] kept.
    pub(crate) fn take_typing(&self) -> Option<Value> {
        self.typing.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Works out the types lowering takes with `with`, when nothing set
    /// them ([`Shapes::set_checked`]), rather than with [`default_types`].
    pub(crate) fn type_with(&self, with: fn(&Project) -> crate::types::Types) {
        let _ = self.type_with.set(with);
    }

    /// What dropping the project would wait for before the process ends:
    /// the native engine's thread that compiles flows meanwhile, stopped.
    /// For a command that ends the process without dropping the project
    /// (spec/typed.md §6.36).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn stop_workers(&self) {
        #[cfg(prom_native)]
        if let Some(native) = self.typed_native.get() {
            native.stop_worker();
        }
    }

    /// What a process that keeps the code of this project apart
    /// ([`Shapes::keep_code_in`]) waits for before it ends: the native
    /// engine's thread that compiles flows meanwhile, finished, so that
    /// the code of the whole program is written for the next process
    /// (spec/typed.md §6.49). Nothing when no flow is being compiled.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn finish_workers(&self) {
        #[cfg(prom_native)]
        if let Some(native) = self.typed_native.get() {
            native.finish_worker();
        }
    }

    /// Keep the native code of this project's flows under `root` (in
    /// `.prom-cache/native/` there), whatever [`set_native_cache`] says.
    /// Set before the first run; a later call changes nothing.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn keep_code_in(&self, root: std::path::PathBuf) {
        let _ = self.code_cache.set(root);
    }

    /// Keep the typed program of this project (its type table and the TIR
    /// of its flows, spec/typed.md §6.10) under `root` (in
    /// `.prom-cache/typed/` there), its entry found by `key`, which must
    /// name everything the program is made from: the build of prom and the
    /// project's sources. Set before the first run; a later call changes
    /// nothing.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn keep_program_in(&self, root: std::path::PathBuf, key: String) {
        let _ = self.program_cache.set((root, key));
    }

    /// The typed program read ahead for this project ([`tvm::KeptAhead`]):
    /// used when the project keeps its program where and with the key it
    /// was read for, and read again otherwise.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn read_program_ahead(&self, ahead: tvm::KeptAhead) {
        *self.kept_ahead.lock().unwrap_or_else(|e| e.into_inner()) = Some(ahead);
    }

    /// Runs this project on the program `linked` into prom, not one made
    /// from its trees (spec/typed.md §6.50): the selfhost programs'. Set
    /// before the first run; a later call changes nothing.
    pub(crate) fn link(&self, linked: Linked) {
        let _ = self.linked.set(linked);
    }

    /// The program of this project linked into prom, if it is.
    pub(crate) fn linked(&self) -> Option<&Linked> {
        self.linked.get()
    }

    /// Where the code of this project's flows is kept, if it is kept apart
    /// ([`Shapes::keep_code_in`]).
    pub(crate) fn code_cache(&self) -> Option<&std::path::Path> {
        self.code_cache.get().map(std::path::PathBuf::as_path)
    }

    fn get(&self, at: usize) -> Option<Shape> {
        let shapes = self.shapes.read().unwrap_or_else(|e| e.into_inner());
        shapes.get(&at).map(|s| match s {
            Shape::Record(f, id) => Shape::Record(f.clone(), *id),
            Shape::Variant(o, id) => Shape::Variant(o.clone(), *id),
        })
    }

    fn insert(&self, at: usize, shape: Shape) {
        let mut shapes = self.shapes.write().unwrap_or_else(|e| e.into_inner());
        shapes.entry(at).or_insert(shape);
    }
}

enum Shape {
    Record(Arc<Vec<FieldSchema>>, u64),
    Variant(Arc<Vec<OptionSchema>>, u64),
}

/// A record or a choice with fields whose shape is being built, so that
/// where it is met again inside itself the shape points back to it.
enum Above {
    Record(Weak<Vec<FieldSchema>>, u64),
    Variant(Weak<Vec<OptionSchema>>, u64),
}

/// How deep flows may call each other (or themselves) before the run stops.
#[cfg(not(target_arch = "wasm32"))]
const MAX_DEPTH: usize = 1000;
/// In a browser, WebAssembly shares the JavaScript engine's stack (about
/// 1 MB in Chrome), and the host cannot make it larger. Measured in Chrome
/// with the playground build, the virtual machine reaches about 1300 levels
/// before the stack runs out, the tree interpreter about 770, so 250 leaves
/// a wide margin for both (`playground/test-depth.sh` checks it).
///
/// `PROM_WASM_MAX_DEPTH`, set when building, replaces the limit: only for
/// that script, which builds a copy with no practical limit to measure how
/// deep a browser really goes.
#[cfg(target_arch = "wasm32")]
const MAX_DEPTH: usize = match option_env!("PROM_WASM_MAX_DEPTH") {
    Some(n) => match usize::from_str_radix(n, 10) {
        Ok(n) => n,
        Err(_) => panic!("PROM_WASM_MAX_DEPTH must be a whole number"),
    },
    None => 250,
};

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
    /// The flows run so far, made ready to run ([`code`]), by the address
    /// of the flow.
    codes: HashMap<usize, Arc<Code<'p>>, BuildAddress>,
    /// Lists for frames and the values given to `run`, to use again.
    spare: Vec<Vec<Option<Value>>>,
    /// Run the branches of `together` one after another, in written order,
    /// instead of at the same time. Same results; used where answers come
    /// from a queue in asking order (the playground), and always on wasm.
    pub in_order: bool,
    /// Keep what each question showed the AI in the trace ([`Asked`]), for
    /// trace files.
    pub record: bool,
    /// Which engine runs the flows: the virtual machine, or the tree
    /// interpreter (see [`Engine::default_engine`]).
    pub engine: Engine,
    /// The values given to [`Runtime::run`] are known to have the types of
    /// the flow's inputs (prom made them: `crate::selfhost` gives the
    /// selfhost programs what they gave before). The typed engines then
    /// make them typed without today's check of outside values first; a
    /// value of another type still fails the run, with another message,
    /// never undefined behaviour. The dynamic engines check as always.
    pub trusted: bool,
    /// The lists and tables given to a run on the typed engines are kept
    /// among the crossings of the project's runs, as those a run gives
    /// back are, so that the next run given the same `Value` finds them
    /// made (spec/typed.md §6.68): `prom lsp` gives every request the
    /// project as it was last checked. Otherwise they are only found
    /// there, not kept.
    pub keep_given: bool,
    /// How deep flows may run each other before the run stops, in the
    /// browser playground: [`MAX_DEPTH`], but for the selfhost programs,
    /// which the playground lets go as deep as `prom` does (spec/typed.md
    /// §6.59). Read by the virtual machines, typed and dynamic, and the tree
    /// interpreter ([`Runtime::max_depth`]).
    #[cfg(target_arch = "wasm32")]
    pub(crate) max_depth: usize,
    /// The IR of the flows run so far, by their number in the project's
    /// cache (see [`vm::IrCache`]).
    irs: Vec<Option<&'p ir::Ir>>,
    /// The registers of the frames of the virtual machine.
    stack: Vec<Option<Value>>,
    /// The flows the loop of the virtual machine is running others in
    /// (see `vm::Frame`).
    frames: Vec<vm::Frame>,
    /// The frames of the typed engine.
    tvm: tvm::Stack,
}

/// One `ask`, as both engines give it to [`Runtime::ask_with`].
struct Question<'q> {
    m: usize,
    flow: &'q str,
    name: &'q str,
    prompt: &'q str,
    answer: &'q TypeRef,
    using: Option<&'q str>,
    with: &'q [QualName],
    fallback: bool,
}

impl<'p, 'a> Runtime<'p, 'a> {
    /// How deep flows may run each other in this run: [`MAX_DEPTH`], or in
    /// the browser playground the run's own limit (`max_depth`).
    #[inline(always)]
    fn max_depth(&self) -> usize {
        #[cfg(target_arch = "wasm32")]
        return self.max_depth;
        #[cfg(not(target_arch = "wasm32"))]
        MAX_DEPTH
    }

    pub fn new(p: &'p Project, ai: &'a dyn Ai) -> Self {
        Runtime {
            p,
            ai,
            path: vec![],
            trace: vec![],
            depth: 0,
            #[cfg(target_arch = "wasm32")]
            max_depth: MAX_DEPTH,
            codes: HashMap::default(),
            spare: vec![],
            in_order: false,
            record: false,
            engine: Engine::default_engine(),
            trusted: false,
            keep_given: false,
            irs: vec![],
            stack: vec![],
            frames: vec![],
            tvm: tvm::Stack::default(),
        }
    }

    /// Makes now what the engine makes when the first flow of the project
    /// runs on it: the checker's types (spec/typed.md §2.6), and for the
    /// typed engines the typed program and, for `native`, its machine
    /// code. Everything is kept by the project, so a run started meanwhile,
    /// on another thread, waits for what is being made and makes nothing
    /// twice. `prom check --selfhost` makes the selfhost program this way
    /// while it loads the project (`crate::selfhost`). When the project
    /// keeps its typed program between processes and it was made here
    /// rather than read, it is then written there
    /// ([`Runtime::keep_program`]), while the runs go on.
    /// For `native`, when the project keeps its typed program between
    /// processes and it is there: starts reading and loading the program's
    /// machine code on a thread of its own, while the run reads the flows
    /// (spec/typed.md §6.25). Nothing otherwise.
    pub fn read_ahead(&self) {
        #[cfg(prom_native)]
        if self.engine == Engine::Native {
            self.read_code_ahead();
        }
    }

    pub fn prepare(&self) {
        match self.engine {
            Engine::Vm => {
                let prog = self.typed_program();
                self.keep_program();
                // The run may start now: what it runs is made meanwhile.
                Runtime::ops_ahead(prog);
            }
            Engine::Native => {
                #[cfg(prom_native)]
                self.read_code_ahead();
                let prog = self.typed_program();
                // Before the machine code is made: a run that ends sooner
                // would leave the writing to a thread of its own, which the
                // process may not wait for.
                self.keep_program();
                #[cfg(prom_native)]
                self.tn_native(prog);
                #[cfg(not(prom_native))]
                let _ = prog;
            }
            _ => {
                self.checked_types();
            }
        }
    }

    // ----- names -----

    pub fn flow(&self, m: usize, name: &str) -> Option<&'p FlowDecl> {
        self.p.modules[m].ast.decls.iter().find_map(|d| match d {
            Decl::Flow(f) if f.name.name == name => Some(f),
            _ => None,
        })
    }

    /// The place of flow `name` among the declarations of module `m`.
    fn flow_at(&self, m: usize, name: &str) -> Option<usize> {
        self.p.modules[m]
            .ast
            .decls
            .iter()
            .position(|d| matches!(d, Decl::Flow(f) if f.name.name == name))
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
                // The first declaration of each file, as `prom check` reads
                // a name declared twice in one file: the one of module `m`,
                // or else the only one in the project.
                let hits = self.types().get(n.name.as_str())?;
                let &(t, d) = match hits.iter().find(|(t, _)| *t == m) {
                    Some(hit) => hit,
                    None if hits.len() == 1 => &hits[0],
                    None => return None,
                };
                Some((t, &self.p.modules[t].ast.decls[d]))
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

    /// The types of the project's expressions and variables, as the
    /// checker works them out: for a project read by the front end written
    /// in prom, the prom checker's, given by its check or worked out by it
    /// again (spec/typed.md §6.56); else the prom checker's, worked out for
    /// it ([`default_types`], §6.60). Worked out when a flow of the project is
    /// first lowered, unless given before, and kept with it.
    pub(crate) fn checked_types(&self) -> &'p crate::types::Types {
        let shapes = &self.p.shapes;
        shapes.checked.get_or_init(|| match shapes.type_with.get() {
            Some(with) => with(self.p),
            None => default_types(self.p),
        })
    }

    /// Whether `e`, quoted text, is an answer: the checker found a value of
    /// a choice without fields wanted there, and the text is spelled like
    /// one of its answers (core.md §4.2). The dynamic engines make it the
    /// answer, as the typed ones do.
    pub(crate) fn quoted_answer(&self, e: &Expr) -> bool {
        let ExprKind::Str(s) = &e.kind else {
            return false;
        };
        let types = self.checked_types();
        types.expr(e).is_some_and(|t| {
            types.variant(t).is_none()
                && matches!(types.get(t), crate::types::Type::Choice { options, .. } if options.iter().any(|o| o == s))
        })
    }

    /// The shape of the record type declared by `r` in module `m`.
    pub(crate) fn record_schema(&self, m: usize, r: &RecordDecl) -> Schema {
        self.record_shape(m, r, &mut vec![], true)
    }

    /// Where each record type and choice is declared ([`Shapes`]).
    fn types(&self) -> &'p HashMap<String, Vec<(usize, usize)>> {
        self.p.shapes.types.get_or_init(|| {
            let mut types: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
            for (t, module) in self.p.modules.iter().enumerate() {
                for (d, decl) in module.ast.decls.iter().enumerate() {
                    let name = match decl {
                        Decl::Record(r) => &r.name.name,
                        Decl::Choice(c) => &c.name.name,
                        _ => continue,
                    };
                    let at = types.entry(name.clone()).or_default();
                    if at.last().is_none_or(|(last, _)| *last != t) {
                        at.push((t, d));
                    }
                }
            }
            types
        })
    }

    pub fn schema(&self, m: usize, t: &TypeRef) -> Schema {
        self.schema_in(m, t, &mut vec![], false)
    }

    /// [`Runtime::schema`], with the shape of each record type (and choice
    /// with fields) the one the project keeps, as the inputs of flows have
    /// it: built once, the same wherever the type is met.
    pub(crate) fn shared_schema(&self, m: usize, t: &TypeRef) -> Schema {
        self.schema_in(m, t, &mut vec![], true)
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

    /// The shape of the record type `r`, declared in module `dm` (see
    /// [`Runtime::schema_in`]).
    fn record_shape(
        &self,
        dm: usize,
        r: &RecordDecl,
        above: &mut Vec<(usize, Above)>,
        shared: bool,
    ) -> Schema {
        let at = r as *const RecordDecl as usize;
        if let Some((_, Above::Record(fields, id))) = above.iter().find(|(a, _)| *a == at) {
            return Schema::Again {
                name: r.name.name.clone(),
                fields: fields.clone(),
                id: *id,
            };
        }
        if shared && let Some(Shape::Record(fields, id)) = self.p.shapes.get(at) {
            return Schema::Record {
                name: r.name.name.clone(),
                fields: fields.clone(),
                id,
            };
        }
        let id = Schema::new_id();
        let fields = Arc::new_cyclic(|me| {
            above.push((at, Above::Record(me.clone(), id)));
            let fields = r
                .fields
                .iter()
                .map(|f| {
                    FieldSchema::new(
                        f.name.name.clone(),
                        self.schema_in(dm, &f.ty, above, shared),
                        f.optional,
                        f.desc.clone(),
                    )
                })
                .collect();
            above.pop();
            fields
        });
        if shared {
            self.p.shapes.insert(at, Shape::Record(fields.clone(), id));
        }
        Schema::Record {
            name: r.name.name.clone(),
            fields,
            id,
        }
    }

    /// The shape of a written type. `above` are the records being built
    /// around it: a record met again inside itself points back to the one
    /// above ([`Schema::Again`]) instead of being built again, forever.
    ///
    /// With `shared`, the shape of each record type (and choice with fields)
    /// is built once and kept in the project's [`Shapes`]: the same fields wherever the
    /// type is met (see [`crate::value::Payload`]).
    fn schema_in(
        &self,
        m: usize,
        t: &TypeRef,
        above: &mut Vec<(usize, Above)>,
        shared: bool,
    ) -> Schema {
        match t {
            TypeRef::YesNo(_) => Schema::Bool,
            TypeRef::List(i, _) => Schema::List(Box::new(self.schema_in(m, i, above, shared))),
            TypeRef::Table(i, _) => Schema::Table(Box::new(self.schema_in(m, i, above, shared))),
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
                    Some((dm, Decl::Record(r))) => self.record_shape(dm, r, above, shared),
                    Some((dm, Decl::Choice(c))) if c.has_fields() => {
                        let at = c as *const ChoiceDecl as usize;
                        if let Some((_, Above::Variant(options, id))) =
                            above.iter().find(|(a, _)| *a == at)
                        {
                            return Schema::AgainVariant {
                                name: c.name.name.clone(),
                                options: options.clone(),
                                id: *id,
                            };
                        }
                        if shared && let Some(Shape::Variant(options, id)) = self.p.shapes.get(at) {
                            return Schema::Variant {
                                name: c.name.name.clone(),
                                options: options.clone(),
                                id,
                            };
                        }
                        let id = Schema::new_id();
                        let options = Arc::new_cyclic(|me| {
                            above.push((at, Above::Variant(me.clone(), id)));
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
                                        .map(|f| {
                                            FieldSchema::new(
                                                f.name.name.clone(),
                                                self.schema_in(dm, &f.ty, above, shared),
                                                f.optional,
                                                f.desc.clone(),
                                            )
                                        })
                                        .collect(),
                                })
                                .collect();
                            above.pop();
                            options
                        });
                        if shared {
                            self.p
                                .shapes
                                .insert(at, Shape::Variant(options.clone(), id));
                        }
                        Schema::Variant {
                            name: c.name.name.clone(),
                            options,
                            id,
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
        self.input_schema_in(m, i, false)
    }

    fn input_schema_in(&self, m: usize, i: &Input, shared: bool) -> Schema {
        let named;
        let t = match &i.ty {
            Some(t) => t,
            None => {
                named = TypeRef::Named(QualName {
                    parts: vec![i.name.clone()],
                    span: i.name.span,
                });
                &named
            }
        };
        self.schema_in(m, t, &mut vec![], shared)
    }

    /// A document given with `with`: its name and its text.
    pub fn document(&self, m: usize, q: &QualName) -> Result<(String, String), Halt> {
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
        given: HashMap<String, Value>,
    ) -> Result<Value, Halt> {
        let inputs: Vec<Option<Value>> = flow
            .inputs
            .iter()
            .map(|i| given.get(&i.name.name).cloned())
            .collect();
        // The run holds what it is given; a value the caller no longer has
        // can go when the run is done with it.
        drop(given);
        // A module the program does not lower is never run: it may have
        // errors (spec/typed.md §6.64).
        if !self.p.lowers(m) {
            return Err(Halt::Error(format!(
                "cannot run `{}`: {} is not used by the file given, and the folder has errors (`prom check .` shows them)",
                flow.name.name, self.p.modules[m].rel
            )));
        }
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

    /// [`Runtime::run`] on this thread, for a caller on a thread with at
    /// least as much stack as `run` gives its own (the selfhost programs',
    /// `selfhost::on_large_stack`): no thread is started.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn run_here(
        &mut self,
        m: usize,
        flow: &'p FlowDecl,
        given: HashMap<String, Value>,
    ) -> Result<Value, Halt> {
        let inputs: Vec<Option<Value>> = flow
            .inputs
            .iter()
            .map(|i| given.get(&i.name.name).cloned())
            .collect();
        drop(given);
        self.run_flow(m, flow, inputs)
    }

    /// [`Runtime::run_here`] of the flow that is declaration `decl` of
    /// module `m`. On the typed engines its declaration is not read: the
    /// inputs are found by the names the program has for them, so a
    /// project whose program is linked into prom need not decode the
    /// module's tree (spec/typed.md §6.53).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn run_here_at(
        &mut self,
        m: usize,
        decl: usize,
        mut given: HashMap<String, Value>,
    ) -> Result<Value, Halt> {
        if matches!(self.engine, Engine::Vm | Engine::Native)
            && let Some(inputs) = self.typed_inputs_at(m, decl, &mut given)
        {
            drop(given);
            return self.typed_run_at(m, decl, None, inputs);
        }
        match self.p.modules[m].ast.decls.get(decl) {
            Some(Decl::Flow(f)) => self.run_here(m, f, given),
            _ => Err(Halt::Error(format!("no flow is declaration {decl}"))),
        }
    }

    /// `flow` made ready to run, the first time it runs.
    fn code(&mut self, m: usize, flow: &'p FlowDecl) -> Arc<Code<'p>> {
        let key = flow as *const FlowDecl as usize;
        if let Some(c) = self.codes.get(&key) {
            return c.clone();
        }
        let c = Arc::new(self.compile(m, flow));
        self.codes.insert(key, c.clone());
        c
    }

    /// An empty list of values, from the ones given back, so that running a
    /// flow allocates nothing for its frame most of the time.
    fn spare(&mut self) -> Vec<Option<Value>> {
        self.spare.pop().unwrap_or_default()
    }

    fn give_back(&mut self, mut v: Vec<Option<Value>>) {
        if self.spare.len() < 64 {
            v.clear();
            self.spare.push(v);
        }
    }

    /// Runs `flow` with `inputs`, one for each input it declares, in order.
    fn run_flow(
        &mut self,
        m: usize,
        flow: &'p FlowDecl,
        mut inputs: Vec<Option<Value>>,
    ) -> Result<Value, Halt> {
        if matches!(self.engine, Engine::Vm | Engine::Native) {
            return self.typed_run(m, flow, inputs);
        }
        self.given_as_values(flow, &mut inputs);
        if self.engine != Engine::Tree {
            return self.vm_run(m, flow, inputs);
        }
        if self.depth >= self.max_depth() {
            return Err(Halt::Error(says::too_deep(self.max_depth())));
        }
        for (i, v) in flow.inputs.iter().zip(&inputs) {
            if v.is_none() {
                return Err(Halt::Error(format!(
                    "flow `{}` needs input `{}`",
                    flow.name.name, i.name.name
                )));
            }
        }
        let code = self.code(m, flow);
        let mut slots = self.spare();
        slots.resize(code.slots, None);
        let mut inputs = inputs;
        // Give inputs their declared shape (e.g. choices read from JSON text).
        for ((i, v), (schema, &slot)) in flow
            .inputs
            .iter()
            .zip(inputs.drain(..))
            .zip(code.schemas.iter().zip(&code.inputs))
        {
            let (schema, key) = schema;
            let v = v.unwrap_or(Value::Missing);
            // A list or record given again and again is known to fit.
            let v = match key.is_some_and(|k| v.has_shape(k)) {
                true => Ok(v),
                false => schema.conform(&v),
            };
            let v = match v {
                Ok(typed) => {
                    if let Some(k) = key {
                        typed.set_shape(*k);
                    }
                    typed
                }
                Err(e) => return Err(Halt::Error(format!("input `{}`: {e}", i.name.name))),
            };
            slots[slot] = Some(v);
        }
        self.give_back(inputs);
        let mut fr = Frame { code: &code, slots };
        self.depth += 1;
        let out = self.block(&mut fr, &code.body);
        self.depth -= 1;
        self.give_back(fr.slots);
        match out? {
            Next::Done(v) => Ok(v),
            Next::Go if flow.gives.is_none() => Ok(Value::Missing),
            Next::Go => Err(Halt::Error(format!(
                "flow `{}` ended without `finish`",
                flow.name.name
            ))),
        }
    }

    fn block(&mut self, fr: &mut Frame<'_, 'p>, stmts: &[St<'p>]) -> Result<Next, Halt> {
        for s in stmts {
            if let Next::Done(v) = self.stmt(fr, s)? {
                return Ok(Next::Done(v));
            }
        }
        Ok(Next::Go)
    }

    /// Runs the body of a loop once, with `item` in `slot`. The item has no
    /// value once the loop is left, early or not.
    fn round(
        &mut self,
        fr: &mut Frame<'_, 'p>,
        slot: Slot,
        item: Value,
        body: &[St<'p>],
    ) -> Result<Next, Halt> {
        fr.slots[slot] = Some(item);
        let r = self.block(fr, body);
        if !matches!(r, Ok(Next::Go)) {
            fr.slots[slot] = None;
        }
        r
    }

    fn stmt(&mut self, fr: &mut Frame<'_, 'p>, s: &St<'p>) -> Result<Next, Halt> {
        match s {
            St::Ask(a) => {
                let v = self.ask(fr, a)?;
                fr.slots[a.slot] = Some(v);
            }
            St::Set { slot, value } => {
                let v = self.eval(fr, value)?;
                fr.slots[*slot] = Some(v);
            }
            // `set x to x + more`: appends to the text or list of `x` in
            // place when no other name shares it, instead of copying it.
            // The result is the one `value` gives: reading a variable
            // cannot fail and does nothing else, so `more` can be read
            // first.
            St::SetAdd { slot, more, value } => {
                if fr.slots[*slot].is_some() {
                    let more = self.eval(fr, more)?;
                    let current = fr.slots[*slot].replace(Value::Missing);
                    let current = current.unwrap_or(Value::Missing);
                    fr.slots[*slot] = Some(add(current, &more)?);
                } else {
                    let v = self.eval(fr, value)?;
                    fr.slots[*slot] = Some(v);
                }
            }
            St::Add { value, slot, name } => {
                let v = self.eval(fr, value)?;
                match slot.and_then(|s| fr.slots[s].as_mut()) {
                    // Copies the items first if another name shares them.
                    Some(Value::List(items)) => Arc::make_mut(items).push(v),
                    _ => return Err(Halt::Error(format!("`{name}` is not a list"))),
                }
            }
            St::SetEntry {
                slot,
                name,
                key,
                value,
            } => {
                let key = text_arg("set ...[...] to", self.eval(fr, key)?)?;
                let v = self.eval(fr, value)?;
                if matches!(v, Value::Missing) {
                    return Err(Halt::Error(says::missing_in_table(name, &key)));
                }
                match slot.and_then(|s| fr.slots[s].as_mut()) {
                    // Copies the entries first if another name shares them.
                    Some(Value::Table(t)) => {
                        Arc::make_mut(t).insert(key.compact(), v);
                    }
                    _ => return Err(Halt::Error(format!("`{name}` is not a table"))),
                }
            }
            St::Remove { key, slot, name } => {
                let key = text_arg("remove ... from", self.eval(fr, key)?)?;
                match slot.and_then(|s| fr.slots[s].as_mut()) {
                    Some(Value::Table(t)) => {
                        // Nothing to copy when the key is not there.
                        if t.contains_key(key.as_str()) {
                            Arc::make_mut(t).remove(key.as_str());
                        }
                    }
                    _ => return Err(Halt::Error(format!("`{name}` is not a table"))),
                }
            }
            St::If {
                cond,
                then,
                otherwise,
            } => {
                if self.truthy(fr, cond)? {
                    return self.block(fr, then);
                } else if let Some(b) = otherwise {
                    return self.block(fr, b);
                }
            }
            St::When {
                subject,
                arms,
                otherwise,
            } => {
                let body = {
                    let held;
                    let subject = value!(self, &*fr, subject, held);
                    let mut matched = None;
                    'arms: for (values, body) in arms {
                        for v in values {
                            if self.equals(fr, v, subject)? {
                                matched = Some(body);
                                break 'arms;
                            }
                        }
                    }
                    match (matched, otherwise) {
                        (Some(b), _) | (None, Some(b)) => b,
                        (None, None) => {
                            return Err(Halt::Error(says::no_when(subject)));
                        }
                    }
                };
                return self.block(fr, body);
            }
            St::ForEach { slot, iter, body } => {
                let v = self.eval(fr, iter)?;
                let Value::List(items) = v else {
                    return Err(Halt::Error(says::works_on("for each", "a list", v.kind())));
                };
                for item in items.iter() {
                    if let Next::Done(v) = self.round(fr, *slot, item.clone(), body)? {
                        return Ok(Next::Done(v));
                    }
                }
                fr.slots[*slot] = None;
            }
            St::ForRange {
                slot,
                from,
                to,
                body,
            } => {
                let from = int_arg("for each ... from", self.eval(fr, from)?)?;
                let to = int_arg("for each ... to", self.eval(fr, to)?)?;
                for n in from..=to {
                    if let Next::Done(v) = self.round(fr, *slot, Value::Int(n), body)? {
                        return Ok(Next::Done(v));
                    }
                }
                fr.slots[*slot] = None;
            }
            St::RepeatWhile { cond, body, span } => {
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
            St::Finish(value) => {
                let v = match value {
                    Some(e) => self.eval(fr, e)?,
                    None => Value::Missing,
                };
                return Ok(Next::Done(v));
            }
            St::Stop(message) => {
                let held;
                let msg = value!(self, &*fr, message, held);
                return Err(Halt::Stop(msg.to_string()));
            }
            St::HandOver(run) => {
                let v = self.run_call(fr, run)?;
                return Ok(Next::Done(v));
            }
            St::Together(branches) => self.together(fr, branches)?,
            St::Expr(e) => {
                self.eval(fr, e)?;
            }
        }
        Ok(Next::Go)
    }

    fn ask(&mut self, fr: &Frame<'_, 'p>, a: &AskCode<'p>) -> Result<Value, Halt> {
        let (m, flow, ask) = (fr.code.m, fr.code.flow, a.ask);
        let values: Vec<(String, Value)> = match &a.about {
            About::Given(list) => {
                let mut out = vec![];
                for (name, e) in list {
                    out.push((name.clone(), self.eval(fr, e)?));
                }
                out
            }
            About::Inputs(inputs) => inputs
                .iter()
                .map(|(name, slot)| {
                    let v = slot.and_then(|s| fr.slots[s].clone());
                    (name.to_string(), v.unwrap_or(Value::Missing))
                })
                .collect(),
        };
        let q = Question {
            m,
            flow: &flow.name.name,
            name: &ask.name.name,
            prompt: &ask.prompt,
            answer: &ask.answer,
            using: ask.using.as_ref().map(|u| u.name.as_str()),
            with: &ask.with,
            fallback: a.fallback,
        };
        self.ask_with(&q, values)
    }

    /// Asks question `q` about `values` (worked out by the engine), and
    /// keeps the answer in the path and the trace.
    fn ask_with(&mut self, q: &Question, values: Vec<(String, Value)>) -> Result<Value, Halt> {
        let m = q.m;
        let key = StepKey {
            module: m,
            flow: q.flow.to_string(),
            step: q.name.to_string(),
        };
        let mut documents = vec![];
        for d in q.with {
            documents.push(self.document(m, d)?);
        }
        let model_name = q.using.unwrap_or("default");
        let model = self
            .p
            .config
            .models
            .get(model_name)
            .ok_or_else(|| Halt::Error(format!("unknown model `{model_name}`")))?;
        let schema = self.schema(m, q.answer);

        #[cfg(not(target_arch = "wasm32"))]
        let started = Instant::now();
        let req = AskRequest {
            key: &key,
            prompt: q.prompt,
            schema: &schema,
            documents,
            values,
            model,
            fallback: q.fallback,
            retries: Default::default(),
            from_cache: Default::default(),
        };
        let answer = self.ai.ask(&req);
        if answer.is_err() && !self.record {
            return answer.map(|a| a.value);
        }
        let asked = self.record.then(|| {
            let full = crate::provider::request(&req);
            Asked {
                prompt: q.prompt.to_string(),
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
            from_cache: req.from_cache.get(),
        });
        if let Some(h) = failed {
            return Err(h);
        }
        self.path.push(key);
        Ok(value)
    }

    /// One line of `together`, reading the values from before the block:
    /// where its value goes, and the value.
    fn branch(&mut self, fr: &Frame<'_, 'p>, b: &Branch<'p>) -> Result<(Slot, Value), Halt> {
        match b {
            Branch::Ask(a) => self.ask(fr, a).map(|v| (a.slot, v)),
            Branch::Set { slot, value } => self.eval(fr, value).map(|v| (*slot, v)),
            Branch::Other => Err(Halt::Error(
                "each line inside `together` is an `ask` or a `set`".into(),
            )),
        }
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
    fn together(&mut self, fr: &mut Frame<'_, 'p>, branches: &[Branch<'p>]) -> Result<(), Halt> {
        if self.in_order {
            return self.together_in_order(fr, branches);
        }
        type Done = (Result<(Slot, Value), Halt>, Vec<TraceEntry>, Vec<StepKey>);
        let (p, ai, depth, record) = (self.p, self.ai, self.depth, self.record);
        let codes = &self.codes;
        let shared: &Frame = fr;
        let results: Vec<Done> = std::thread::scope(|scope| {
            let handles: Vec<_> = branches
                .iter()
                .map(|b| {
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
                            codes: codes.clone(),
                            spare: vec![],
                            in_order: false,
                            record,
                            engine: Engine::Tree,
                            trusted: false,
                            keep_given: false,
                            irs: vec![],
                            stack: vec![],
                            frames: vec![],
                            tvm: tvm::Stack::default(),
                        };
                        let done = rt.branch(shared, b);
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
            if let Ok((slot, value)) = r {
                fr.slots[slot] = Some(value);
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
    fn together(&mut self, fr: &mut Frame<'_, 'p>, branches: &[Branch<'p>]) -> Result<(), Halt> {
        self.together_in_order(fr, branches)
    }

    fn together_in_order(
        &mut self,
        fr: &mut Frame<'_, 'p>,
        branches: &[Branch<'p>],
    ) -> Result<(), Halt> {
        let mut done = Vec::with_capacity(branches.len());
        let mark = self.trace.len();
        for b in branches {
            match self.branch(fr, b) {
                Ok(d) => done.push(d),
                Err(halt) => {
                    for t in &mut self.trace[mark..] {
                        t.failed_block = self.record;
                    }
                    return Err(halt);
                }
            }
        }
        for (slot, value) in done {
            fr.slots[slot] = Some(value);
        }
        Ok(())
    }

    fn run_call(&mut self, fr: &Frame<'_, 'p>, run: &RunCode<'p>) -> Result<Value, Halt> {
        let (tm, flow) = match &run.target {
            Ok(t) => *t,
            Err(e) => return Err(Halt::Error(e.clone())),
        };
        let mut given = self.spare();
        for e in &run.args {
            match self.eval(fr, e) {
                Ok(v) => given.push(Some(v)),
                Err(h) => {
                    self.give_back(given);
                    return Err(h);
                }
            }
        }
        // Inputs not given explicitly are passed by name.
        let mut inputs = self.spare();
        inputs.extend(run.inputs.iter().map(|from| match from {
            From::Arg(k) => given[*k].take(),
            From::Name(slot) => slot.and_then(|s| fr.slots[s].clone()),
        }));
        self.give_back(given);
        // Only a running flow runs another, so this is never the outermost
        // run and needs no thread of its own.
        self.run_flow(tm, flow, inputs)
    }

    // ----- expressions -----

    /// A condition: yes or no. The ones that compare are worked out here
    /// directly, without making a yes/no value first.
    fn truthy(&mut self, fr: &Frame<'_, 'p>, e: &Ex<'p>) -> Result<bool, Halt> {
        match e {
            Ex::Not(inner) => return Ok(!self.truthy(fr, inner)?),
            Ex::And(l, r) => return Ok(self.truthy(fr, l)? && self.truthy(fr, r)?),
            Ex::Or(l, r) => return Ok(self.truthy(fr, l)? || self.truthy(fr, r)?),
            Ex::IsText { value, text, eq } => {
                let held;
                return Ok(is_text(value!(self, fr, value, held), text) == *eq);
            }
            Ex::Binary(
                op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge),
                l,
                r,
            ) => {
                let (held_l, held_r);
                let a = value!(self, fr, l, held_l);
                let b = value!(self, fr, r, held_r);
                return compare(*op, a, b);
            }
            Ex::OneOfValue { .. } | Ex::OneOf { .. } => return self.one_of(fr, e),
            _ => {}
        }
        let held;
        match value!(self, fr, e, held) {
            Value::Bool(b) => Ok(*b),
            other => Err(Halt::Error(says::not_yes_no(other.kind()))),
        }
    }

    /// The value of `e`, worked out. Where only a look at it is needed,
    /// `value!` lends it instead, when it can (see [`lend`]).
    fn eval(&mut self, fr: &Frame<'_, 'p>, e: &Ex<'p>) -> Result<Value, Halt> {
        Ok(match e {
            Ex::Const(v) | Ex::Text(v) => v.clone(),
            Ex::Var { slot, label } => fr.slots[*slot].as_ref().unwrap_or(label).clone(),
            Ex::Field {
                base,
                name,
                root,
                unset,
            } => {
                if let Some(s) = root
                    && fr.slots[*s].is_none()
                {
                    return unset.clone().map_err(Halt::Error);
                }
                let held;
                match value!(self, fr, base, held) {
                    Value::Record(r) => r.get_name(name).cloned().unwrap_or(Value::Missing),
                    Value::Missing => {
                        return Err(Halt::Error(says::field_of_missing(name)));
                    }
                    other => {
                        return Err(Halt::Error(says::no_field(other.kind(), name)));
                    }
                }
            }
            Ex::Unset(v) => return v.clone().map_err(Halt::Error),
            // `list[i]` is `item(list, i)`: items are numbered from 1.
            // `table[k]` is the value of key `k`, or `missing`.
            Ex::Index(base, idx) => {
                let (held, held_i);
                let base = value!(self, fr, base, held);
                let i = value!(self, fr, idx, held_i);
                match base {
                    Value::Table(t) => {
                        let key = text_ref("table[...]", i)?;
                        t.get(key.as_str()).cloned().unwrap_or(Value::Missing)
                    }
                    base => item(base, i)?,
                }
            }
            Ex::Has(table, key) => {
                let (held, held_key);
                let t = value!(self, fr, table, held);
                let key = text_ref("has", value!(self, fr, key, held_key))?;
                match t {
                    Value::Table(t) => Value::Bool(t.contains_key(key.as_str())),
                    other => {
                        return Err(Halt::Error(says::works_on("has", "a table", other.kind())));
                    }
                }
            }
            Ex::Call(c) => self.call(fr, c)?,
            Ex::Run(run) => self.run_call(fr, run)?,
            Ex::Not(inner) => Value::Bool(!self.truthy(fr, inner)?),
            Ex::Neg(inner) => {
                let held;
                match value!(self, fr, inner, held) {
                    // The least integer has no opposite: too large, as `-`
                    // of two integers says.
                    Value::Int(n) => n.checked_neg().map(Value::Int).ok_or_else(too_large)?,
                    Value::Num(n) => Value::Num(-n),
                    other => {
                        return Err(Halt::Error(says::works_on("-", "a number", other.kind())));
                    }
                }
            }
            Ex::And(l, r) => Value::Bool(self.truthy(fr, l)? && self.truthy(fr, r)?),
            Ex::Or(l, r) => Value::Bool(self.truthy(fr, l)? || self.truthy(fr, r)?),
            Ex::IsText { value, text, eq } => {
                let held;
                Value::Bool(is_text(value!(self, fr, value, held), text) == *eq)
            }
            // `+` may append to its left side in place, so it takes it.
            Ex::Binary(BinOp::Add, l, r) => {
                // Counting: two integers, nothing to take.
                if let (Some(Value::Int(x)), Some(Value::Int(y))) = (lend(fr, l), lend(fr, r)) {
                    return x.checked_add(*y).map(Value::Int).ok_or_else(too_large);
                }
                let a = self.eval(fr, l)?;
                let held;
                add(a, value!(self, fr, r, held))?
            }
            Ex::Binary(op, l, r) => {
                let (held_l, held_r);
                let a = value!(self, fr, l, held_l);
                let b = value!(self, fr, r, held_r);
                binary(*op, a, b)?
            }
            Ex::OneOfValue { .. } | Ex::OneOf { .. } => Value::Bool(self.one_of(fr, e)?),
            Ex::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for i in items {
                    out.push(self.eval(fr, i)?);
                }
                Value::list(out)
            }
            Ex::Record {
                values,
                layout,
                kind,
            } => {
                let mut given = self.spare();
                for v in values {
                    match self.eval(fr, v) {
                        Ok(v) => given.push(Some(v)),
                        Err(h) => {
                            self.give_back(given);
                            return Err(h);
                        }
                    }
                }
                let fields = layout
                    .iter()
                    .map(|(k, from)| {
                        let v = match from {
                            Some(i) => given[*i].take(),
                            None => kind.clone(),
                        };
                        (k.clone(), v.unwrap_or(Value::Missing))
                    })
                    .collect();
                self.give_back(given);
                Value::sorted_record(fields)
            }
            Ex::Update(base, fields) => {
                let Value::Record(mut r) = self.eval(fr, base)? else {
                    return Err(Halt::Error("`with` needs a record".into()));
                };
                for (k, v) in fields {
                    let v = self.eval(fr, v)?;
                    // Copies the fields first if another name shares them.
                    r.insert(k.clone(), v);
                }
                Value::Record(r)
            }
            Ex::Fail(why) => return Err(Halt::Error(why.clone())),
        })
    }

    fn call(&mut self, fr: &Frame<'_, 'p>, c: &Call<'p>) -> Result<Value, Halt> {
        match c {
            Call::Count(x) => {
                let held;
                match value!(self, fr, x, held) {
                    Value::List(items) => Ok(Value::Int(items.len() as i64)),
                    Value::Text(s) => Ok(Value::Int(s.char_len() as i64)),
                    Value::Table(t) => Ok(Value::Int(t.len() as i64)),
                    other => Err(Halt::Error(says::works_on(
                        "count",
                        "a list, text or a table",
                        other.kind(),
                    ))),
                }
            }
            // The keys in Unicode code point order (`Entries::keys` sorts them
            // by their UTF-8 bytes, which is the same order).
            Call::Keys(x) => {
                let held;
                match value!(self, fr, x, held) {
                    Value::Table(t) => Ok(Value::list(
                        t.keys().map(|k| Value::Text(k.clone())).collect(),
                    )),
                    other => Err(Halt::Error(says::works_on("keys", "a table", other.kind()))),
                }
            }
            Call::Sum(list, field) => {
                let held;
                let v = value!(self, fr, list, held);
                let Value::List(items) = v else {
                    return Err(Halt::Error(says::works_on("sum", "a list", v.kind())));
                };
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
            Call::ReadFile(path) => {
                let held;
                let path = text_ref("read_file", value!(self, fr, path, held))?;
                read_project_file(self.p, path).map(Value::text)
            }
            Call::First(list) | Call::Last(list) => {
                let name = if matches!(c, Call::First(_)) {
                    "first"
                } else {
                    "last"
                };
                let held;
                match value!(self, fr, list, held) {
                    Value::List(items) => {
                        let pick = if name == "first" {
                            items.first()
                        } else {
                            items.last()
                        };
                        let pick = pick.cloned();
                        pick.ok_or_else(|| Halt::Error(says::empty_list(name)))
                    }
                    other => Err(Halt::Error(says::works_on(name, "a list", other.kind()))),
                }
            }
            Call::Part(args) => {
                let [list, from, to] = &**args;
                let (held, held_from, held_to);
                let v = value!(self, fr, list, held);
                let from = int_ref("part", value!(self, fr, from, held_from))?;
                let to = int_ref("part", value!(self, fr, to, held_to))?;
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
            Call::Item(list, i) => {
                let (held, held_i);
                let list = value!(self, fr, list, held);
                item(list, value!(self, fr, i, held_i))
            }
            // The default is worked out only when it is needed.
            Call::ValueOr(x, default) => match self.eval(fr, x)? {
                Value::Missing => self.eval(fr, default),
                v => Ok(v),
            },
            Call::Sort(list, field) => {
                let held;
                let v = value!(self, fr, list, held);
                let Value::List(items) = v else {
                    return Err(Halt::Error(says::works_on("sort", "a list", v.kind())));
                };
                sort(items, *field).map(Value::list)
            }
            Call::Div(a, b) | Call::Rem(a, b) => {
                let name = if matches!(c, Call::Div(..)) {
                    "div"
                } else {
                    "rem"
                };
                let (held_a, held_b);
                let a = int_ref(name, value!(self, fr, a, held_a))?;
                let b = int_ref(name, value!(self, fr, b, held_b))?;
                div_rem(name, a, b)
            }
            Call::Plain(name, f, args) => {
                // Lent where they can be; the others are worked out, in order.
                // The built-ins take at most two values; an unknown name may
                // be given more.
                if let [a] = &args[..] {
                    let held;
                    return text_builtin(name, *f, &[value!(self, fr, a, held)]);
                }
                if let [a, b] = &args[..] {
                    let (held_a, held_b);
                    let a = value!(self, fr, a, held_a);
                    let b = value!(self, fr, b, held_b);
                    return text_builtin(name, *f, &[a, b]);
                }
                let mut held = Vec::with_capacity(args.len());
                for a in args {
                    if lend(fr, a).is_none() {
                        held.push(self.eval(fr, a)?);
                    }
                }
                let mut held = held.iter();
                let values: Vec<&Value> = args
                    .iter()
                    .map(|a| lend(fr, a).unwrap_or_else(|| held.next().unwrap_or(&MISSING)))
                    .collect();
                text_builtin(name, *f, &values)
            }
        }
    }

    /// `x is one of ...` and `x is not one of ...`.
    fn one_of(&mut self, fr: &Frame<'_, 'p>, e: &Ex<'p>) -> Result<bool, Halt> {
        Ok(match e {
            Ex::OneOfValue {
                value,
                only,
                negated,
            } => {
                let (held, held_only);
                let v = value!(self, fr, value, held);
                let found = match value!(self, fr, only, held_only) {
                    Value::List(list) if !matches!(v, Value::List(_)) => list.contains(v),
                    other => other == v,
                };
                found != *negated
            }
            Ex::OneOf {
                value,
                items,
                negated,
            } => {
                let held;
                let v = value!(self, fr, value, held);
                let mut found = false;
                for it in items {
                    if self.equals(fr, it, v)? {
                        found = true;
                        break;
                    }
                }
                found != *negated
            }
            _ => unreachable!("not `one of`"),
        })
    }

    /// Whether `e` equals `v`, without making a value for a text written in
    /// the program (`c is "#"`, `when c is "("`, `is one of "a", "b"`).
    fn equals(&mut self, fr: &Frame<'_, 'p>, e: &Ex<'p>, v: &Value) -> Result<bool, Halt> {
        Ok(match e {
            Ex::Text(Value::Text(t)) => is_text(v, t.as_str()),
            _ => {
                let held;
                value!(self, fr, e, held) == v
            }
        })
    }
}

/// `missing`, to lend where a value has no field of a name.
pub(crate) static MISSING: Value = Value::Missing;

/// The value of `e` without working anything out, where it is a name, the
/// fields of a name or a value written in the program: lent by the frame or
/// the code, so looking at it copies nothing. `None` for anything else, and
/// where reading a field would fail.
#[inline]
fn lend<'f>(fr: &'f Frame<'_, '_>, e: &'f Ex<'_>) -> Option<&'f Value> {
    match e {
        Ex::Const(v) | Ex::Text(v) => Some(v),
        Ex::Var { slot, label } => Some(fr.slots[*slot].as_ref().unwrap_or(label)),
        Ex::Field {
            base, name, root, ..
        } => {
            if let Some(s) = root
                && fr.slots[*s].is_none()
            {
                return None;
            }
            match lend(fr, base)? {
                Value::Record(r) => Some(r.get_name(name).unwrap_or(&MISSING)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `a <op> b` for the operators that compare or count, `+` aside.
fn binary(op: BinOp, a: &Value, b: &Value) -> Result<Value, Halt> {
    match op {
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            compare(op, a, b).map(Value::Bool)
        }
        _ => arith(op, a, b),
    }
}

/// `a <op> b` for the operators that compare.
fn compare(op: BinOp, a: &Value, b: &Value) -> Result<bool, Halt> {
    Ok(match op {
        BinOp::Eq => a == b,
        BinOp::Ne => a != b,
        _ => {
            let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) else {
                return Err(Halt::Error(says::cannot_compare(a.kind(), b.kind())));
            };
            match op {
                BinOp::Lt => x < y,
                BinOp::Le => x <= y,
                BinOp::Gt => x > y,
                _ => x >= y,
            }
        }
    })
}

/// Whether `v` is text (or an answer) spelled `s`, or a value of a choice
/// with fields whose option is `s`.
pub(crate) fn is_text(v: &Value, s: &str) -> bool {
    match v {
        Value::Text(t) | Value::Choice(t) => t.is(s),
        Value::Record(r) => {
            matches!(r.kind(), Some(Value::Text(t) | Value::Choice(t)) if t.is(s))
        }
        _ => false,
    }
}

/// [`is_text`], `s` a text of the program (compared whole when both are
/// short).
#[inline]
pub(crate) fn is_text_of(v: &Value, s: &Text) -> bool {
    match v {
        Value::Text(t) | Value::Choice(t) => t.same(s),
        Value::Record(r) => {
            matches!(r.kind(), Some(Value::Text(t) | Value::Choice(t)) if t.same(s))
        }
        _ => false,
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
                return Err(Halt::Error(says::sort_needs_records(other.kind())));
            }
        };
        match k {
            Value::Text(_) | Value::Choice(_) | Value::Int(_) | Value::Num(_) => Ok(k),
            other => Err(Halt::Error(says::sort_what(other.kind()))),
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
        return Err(Halt::Error(says::SORT_MIXED.into()));
    }
    Ok(keyed.into_iter().map(|(_, v)| v).collect())
}

/// Whole-number arithmetic past the whole numbers.
#[cold]
#[inline(never)]
pub(crate) fn too_large() -> Halt {
    Halt::Error(says::TOO_LARGE.into())
}

/// `characters a to b of x` where `x` is not text or a list.
#[cold]
#[inline(never)]
pub(crate) fn not_part(v: &Value) -> Halt {
    Halt::Error(says::works_on("part", "text or a list", v.kind()))
}

/// `div(a, b)` and `rem(a, b)` on integers, rounding down: `div(-7, 2)` is
/// -4 and `rem(-7, 2)` is 1, so `a` is always `div(a, b) * b + rem(a, b)`.
fn div_rem(name: &str, a: i64, b: i64) -> Result<Value, Halt> {
    if b == 0 {
        return Err(Halt::Error(says::divide_by_zero(name)));
    }
    let (Some(q), Some(r)) = (a.checked_div(b), a.checked_rem(b)) else {
        return Err(too_large());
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
fn add(a: Value, b: &Value) -> Result<Value, Halt> {
    match (a, b) {
        (Value::Text(mut x), Value::Text(y)) => {
            x.push_str(y);
            Ok(Value::Text(x))
        }
        (Value::List(mut x), Value::List(y)) => {
            // `make_mut` only copies when another name shares the items.
            match Arc::strong_count(&x) {
                1 => Arc::make_mut(&mut x).extend(y.iter().cloned()),
                _ => {
                    let mut items = Vec::with_capacity(x.len() + y.len());
                    items.extend(x.iter().cloned());
                    items.extend(y.iter().cloned());
                    x = Arc::new(Payload::new(items));
                }
            }
            Ok(Value::List(x))
        }
        (x, y) => arith(BinOp::Add, &x, y),
    }
}

// ----- built-ins for text, lists and files (spec §5.10) -----

fn text_arg(name: &str, v: Value) -> Result<Text, Halt> {
    match v {
        Value::Text(s) => Ok(s),
        other => Err(Halt::Error(says::needs_text(name, other.kind()))),
    }
}

fn text_ref<'v>(name: &str, v: &'v Value) -> Result<&'v Text, Halt> {
    match v {
        Value::Text(s) => Ok(s),
        other => Err(Halt::Error(says::needs_text(name, other.kind()))),
    }
}

fn int_arg(name: &str, v: Value) -> Result<i64, Halt> {
    int_ref(name, &v)
}

fn int_ref(name: &str, v: &Value) -> Result<i64, Halt> {
    match v {
        Value::Int(n) => Ok(*n),
        other => Err(Halt::Error(says::needs_whole_number(name, other.kind()))),
    }
}

fn text_list(items: impl Iterator<Item = Text>) -> Value {
    Value::list(items.map(Value::Text).collect())
}

/// The `i`-th item of a list, counting from 1. Used by `item(list, i)` and
/// `list[i]`.
fn item(list: &Value, i: &Value) -> Result<Value, Halt> {
    let (Value::List(items), &Value::Int(i)) = (list, i) else {
        return Err(Halt::Error(says::NOT_AN_ITEM.into()));
    };
    let n = items.len();
    usize::try_from(i)
        .ok()
        .and_then(|i| i.checked_sub(1))
        .and_then(|i| items.get(i).cloned())
        .ok_or_else(|| Halt::Error(says::no_item(i, n)))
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
pub(crate) fn number_of(t: &str) -> Option<Value> {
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
    let clean: std::borrow::Cow<str> = if t.contains('_') {
        t.chars().filter(|c| *c != '_').collect::<String>().into()
    } else {
        t.into()
    };
    if frac.is_none()
        && let Ok(n) = clean.parse::<i64>()
    {
        return Some(Value::Int(n));
    }
    clean.parse::<f64>().ok().map(Value::Num)
}

/// The built-ins that only look at their values (no flow state, no files).
fn text_builtin(name: &str, f: TextFn, args: &[&Value]) -> Result<Value, Halt> {
    let arg = |i: usize| args.get(i).copied().unwrap_or(&MISSING);
    let text = |i: usize| text_ref(name, arg(i));
    Ok(match f {
        TextFn::Length => Value::Int(text(0)?.char_len() as i64),
        TextFn::Characters => {
            let t = text(0)?;
            Value::list(t.characters())
        }
        TextFn::Trim => {
            let t = text(0)?;
            Value::Text(t.pieces([t.trim()]).next().expect("one piece"))
        }
        TextFn::Lower => Value::text(text(0)?.to_lowercase()),
        TextFn::Upper => Value::text(text(0)?.to_uppercase()),
        // `str::lines` splits on `\n` and drops a `\r` before it.
        TextFn::Lines => {
            let t = text(0)?;
            text_list(t.split_byte(b'\n', true).into_iter())
        }
        TextFn::StartsWith => Value::Bool(text(0)?.starts_with(text(1)?.as_str())),
        TextFn::EndsWith => Value::Bool(text(0)?.ends_with(text(1)?.as_str())),
        TextFn::Contains => Value::Bool(text(0)?.contains(text(1)?.as_str())),
        TextFn::Split => {
            let (t, sep) = (text(0)?, text(1)?);
            if sep.is_empty() {
                return Err(Halt::Error(says::SPLIT_BY_EMPTY.into()));
            }
            match sep.as_bytes() {
                // One ASCII character (most separators): one pass.
                &[b] if b.is_ascii() => text_list(t.split_byte(b, false).into_iter()),
                _ => text_list(t.pieces(t.split(sep.as_str()))),
            }
        }
        TextFn::Join => {
            let Value::List(items) = arg(0) else {
                return Err(Halt::Error(says::works_on(
                    "join",
                    "a list of text",
                    arg(0).kind(),
                )));
            };
            let parts = items
                .iter()
                .map(|v| text_ref(name, v).map(|t| t.as_str()))
                .collect::<Result<Vec<_>, _>>()?;
            Value::text(parts.join(text(1)?))
        }
        TextFn::TextOf => match arg(0) {
            // The text itself, shared; a whole number written without
            // making a string first.
            Value::Text(t) | Value::Choice(t) => Value::Text(t.clone()),
            Value::Int(n) => Value::Text(Text::of_int(*n)),
            v @ (Value::Num(_) | Value::Bool(_)) => Value::text(v.to_string()),
            other => {
                return Err(Halt::Error(says::works_on(
                    "text_of",
                    "text, a number, yes/no or an answer",
                    other.kind(),
                )));
            }
        },
        TextFn::NumberOf => number_of(text(0)?).unwrap_or(Value::Missing),
        // `number_of` gives an integer exactly for a whole number written
        // without a `.` that fits in 64 bits.
        TextFn::IntegerOf => match number_of(text(0)?) {
            Some(n @ Value::Int(_)) => n,
            _ => Value::Missing,
        },
        // The same Unicode tests the lexer uses for names (spec §5.10).
        TextFn::IsLetter | TextFn::IsNumeric | TextFn::IsMark => {
            Value::Bool(char_test(f, text(0)?))
        }
        // A text already in the form asked for (all ASCII, say) is kept
        // as it is.
        TextFn::Normalize => {
            let t = text(0)?;
            match unicode_normalization::is_nfc_quick(t.chars()) {
                unicode_normalization::IsNormalized::Yes => Value::Text(t.clone()),
                _ => Value::text(t.nfc().collect::<String>()),
            }
        }
        TextFn::Decompose => {
            let t = text(0)?;
            match unicode_normalization::is_nfd_quick(t.chars()) {
                unicode_normalization::IsNormalized::Yes => Value::Text(t.clone()),
                _ => Value::text(t.nfd().collect::<String>()),
            }
        }
        TextFn::CharacterOf => {
            let code = int_ref(name, arg(0))?;
            let ch = u32::try_from(code).ok().and_then(char::from_u32);
            match ch {
                Some(c) => Value::text(c.to_string()),
                None => {
                    return Err(Halt::Error(says::not_a_character(code)));
                }
            }
        }
        TextFn::Unknown => return Err(Halt::Error(format!("unknown function `{name}`"))),
    })
}

/// `yes` when `t` is not empty and every character passes `test`.
fn every_char(t: &str, test: impl Fn(char) -> bool) -> bool {
    !t.is_empty() && t.chars().all(test)
}

/// `is_letter`, `is_numeric` or `is_mark` (`f`) of `t`: one ASCII
/// character, the common case, is told at once.
#[inline]
fn char_test(f: TextFn, t: &str) -> bool {
    if let [b] = t.as_bytes() {
        return match f {
            TextFn::IsLetter => b.is_ascii_alphabetic(),
            TextFn::IsNumeric => b.is_ascii_digit(),
            _ => false,
        };
    }
    match f {
        TextFn::IsLetter => every_char(t, char::is_alphabetic),
        TextFn::IsNumeric => every_char(t, char::is_numeric),
        _ => every_char(t, is_combining_mark),
    }
}

/// Reads a UTF-8 file inside the project. The path is relative to the
/// project root; absolute paths and paths that leave the root (with `..` or
/// through a link) are refused, so a flow only ever sees its own project.
fn read_project_file(p: &Project, rel: &str) -> Result<String, Halt> {
    let root = p.root.as_path();
    let refuse = |why: &str| Halt::Error(says::read_file(rel, why));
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
    let bytes = std::fs::read(&real).map_err(|e| refuse(&format!("can't read it: {e}")))?;
    String::from_utf8(bytes).map_err(|_| refuse("the file is not text in UTF-8"))
}

/// The text of a file of the project: from memory for a project built in
/// memory, otherwise from disk.
pub(crate) fn read_text(p: &Project, path: &Path) -> std::io::Result<String> {
    if p.in_memory {
        return match p.sources.find(path) {
            Some(id) => Ok(p.sources.get(id).text().to_string()),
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
        return r.map(Value::Int).ok_or_else(too_large);
    }
    let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) else {
        return Err(Halt::Error(says::cannot_count(op, a.kind(), b.kind())));
    };
    Ok(Value::Num(match op {
        BinOp::Add => x + y,
        BinOp::Sub => x - y,
        BinOp::Mul => x * y,
        _ => {
            if y == 0.0 {
                return Err(Halt::Error(says::divide_by_zero("/")));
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
