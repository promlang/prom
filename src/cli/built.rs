//! An executable made by `prom build`: the program it carries, and the
//! entry point its `main` calls (`prom_rt_main`).
//!
//! The program is the files of the project (its modules, `prom.toml` and
//! documents), which flow to run, the build of prom that made it, and the
//! project lowered (spec/tir-codec.md, spec/typed.md §6.79): each module's
//! declarations, the typed IR of every flow and its type table. The
//! executable makes the project of these, its modules with their
//! declarations and no syntax tree, checks the lowered program against it
//! and runs it without lowering anything: each flow's machine code when it
//! was compiled ahead of time (found by the fingerprint of its IR), the
//! typed virtual machine otherwise.

use super::Calls;
use crate::cache::bytes::{Reader, Writer};
use crate::project::{self, Project};
use crate::span::FileId;
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int};
use std::process::ExitCode;

const MAGIC: &str = "prom-program 6";

/// What an executable made by `prom build` runs.
pub struct Program<'b> {
    /// `PROM_NATIVE_BUILD` of the prom that made it.
    pub build: String,
    /// The file of the flow, relative to the project root, with `/`.
    pub entry: String,
    pub flow: String,
    /// Whether it is the project's program (`[program]`, spec/system.md
    /// §9.1): the executable runs its entry flow with its own arguments,
    /// instead of one flow with an input as `prom run` does.
    pub program: bool,
    /// Each file, relative to the project root with `/`, and its text.
    pub files: Vec<(String, String)>,
    /// The flows each flow runs (`--estimate`), by module (`/billing`)
    /// and name, as the prom checker found them when it was built
    /// (spec/typed.md §6.58).
    pub calls: Vec<(FlowName, Vec<FlowName>)>,
    /// The modules (`/billing`) a run lowers, when not all of them
    /// ([`Project::lowers`], spec/typed.md §6.64).
    pub lowers: Option<Vec<String>>,
    /// The project lowered (`runtime::tir::lowered`, spec/tir-codec.md):
    /// what the executable runs instead of lowering the project.
    pub lowered: &'b [u8],
}

/// A flow by its module (`/billing`) and its name.
pub type FlowName = (String, String);

impl Program<'_> {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.str(MAGIC);
        w.str(&self.build);
        w.str(&self.entry);
        w.str(&self.flow);
        w.bool(self.program);
        w.len(self.files.len());
        for (path, text) in &self.files {
            w.str(path);
            w.str(text);
        }
        w.len(self.calls.len());
        for ((file, flow), callees) in &self.calls {
            w.str(file);
            w.str(flow);
            w.len(callees.len());
            for (file, flow) in callees {
                w.str(file);
                w.str(flow);
            }
        }
        w.bool(self.lowers.is_some());
        let lowers = self.lowers.as_deref().unwrap_or_default();
        w.len(lowers.len());
        for rel in lowers {
            w.str(rel);
        }
        w.len(self.lowered.len());
        w.buf.extend_from_slice(self.lowered);
        w.buf
    }

    pub fn decode(bytes: &[u8]) -> Option<Program<'_>> {
        let mut r = Reader::new(bytes);
        if r.str()? != MAGIC {
            return None;
        }
        let build = r.str()?.to_string();
        let entry = r.str()?.to_string();
        let flow = r.str()?.to_string();
        let program = r.bool()?;
        let n = r.len()?;
        let mut files = Vec::with_capacity(n.min(1 << 12));
        for _ in 0..n {
            files.push((r.string()?, r.string()?));
        }
        let n = r.len()?;
        let mut calls = Vec::with_capacity(n.min(1 << 12));
        for _ in 0..n {
            let caller = (r.string()?, r.string()?);
            let k = r.len()?;
            let mut callees = Vec::with_capacity(k.min(1 << 12));
            for _ in 0..k {
                callees.push((r.string()?, r.string()?));
            }
            calls.push((caller, callees));
        }
        let some = r.bool()?;
        let n = r.len()?;
        let mut lowers = Vec::with_capacity(n.min(1 << 12));
        for _ in 0..n {
            lowers.push(r.string()?);
        }
        let n = r.len()?;
        let lowered = r.bytes(n)?;
        r.at_end().then_some(Program {
            build,
            entry,
            flow,
            program,
            files,
            calls,
            lowers: some.then_some(lowers),
            lowered,
        })
    }
}

impl Program<'static> {
    /// The project, as `prom run` would load it from the files, but with
    /// each module's declarations from the lowered program instead of a
    /// tree, and running that program, checked against it ([`Runtime::carry_program`]);
    /// and the flows each flow runs, for `--estimate`. Why not, when the
    /// lowered program is not one, or not this project's.
    ///
    /// [`Runtime::carry_program`]: crate::runtime::Runtime
    pub fn project(&self) -> Result<(Project, Calls), &'static str> {
        let parts = crate::runtime::tir::lowered::split(self.lowered)?;
        let mut decls: HashMap<&str, crate::decls::ModuleDecls> = HashMap::new();
        for (file, bytes) in &parts.modules {
            let d = crate::decls::codec::decode(bytes)
                .ok_or("the declarations of a module cannot be read")?;
            if decls.insert(file, d).is_some() {
                return Err("a module is there twice");
            }
        }
        let files: Vec<(&str, &str)> = self
            .files
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        // Each module's declarations, given once: the project has no tree.
        let given = std::sync::Mutex::new(decls);
        let with = |path: &str, _: FileId| {
            let d = given
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(path)?;
            Some((project::Ast::decls_only(d), vec![]))
        };
        let (mut project, _) = project::from_memory_with_entry_trees(&files, &self.entry, &with);
        // The files it carries are its project; the system layer works on
        // the disk from the folder it was started in (spec/system.md §8.1,
        // *As built (S5)*): `project folder`, and where relative paths and
        // the grants of its `prom.toml` start.
        project.folder = std::env::current_dir().ok();
        if !given
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
            || parts.modules.len() != project.modules.len()
        {
            return Err("its modules are not the project's");
        }
        if let Some(lowers) = &self.lowers {
            let mask = project
                .modules
                .iter()
                .map(|m| lowers.contains(&m.rel))
                .collect();
            project.lowers = Some(mask);
        }
        crate::runtime::carry_program(&project, parts.typed, parts.dynamic)?;
        let module = |rel: &str| project.modules.iter().position(|m| m.rel == rel);
        let mut calls = Calls::new();
        for ((file, flow), callees) in &self.calls {
            let Some(m) = module(file) else { continue };
            let callees = callees
                .iter()
                .filter_map(|(f, name)| Some((module(f)?, name.clone())))
                .collect();
            calls.insert((m, flow.clone()), callees);
        }
        Ok((project, calls))
    }
}

/// An entry of the object's table of flows (`prom_flows`).
#[repr(C)]
pub struct FlowEntry {
    pub low: u64,
    pub high: u64,
    pub code: *const u8,
    /// Where the flow starts in `code`: the bytes before are padding
    /// (spec/typed.md §6.27).
    pub entry: u64,
}

/// The entry point of an executable made by `prom build`, called by the
/// `main` of its object with the process's arguments, the program
/// (`prom_program`, `len` bytes), the table of compiled flows
/// (`prom_flows`, `n` entries) and the address of `prom_rt_abi_<build>`.
/// Returns the exit code.
///
/// # Safety
///
/// Only the `main` `prom build` writes calls it, with what it says.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn prom_rt_main(
    argc: c_int,
    argv: *const *const c_char,
    program: *const u8,
    len: u64,
    flows: *const FlowEntry,
    n: u64,
    _abi: *const u8,
) -> c_int {
    // SAFETY: as the caller promises: `argv` holds `argc` C strings, and
    // the program and the table live as long as the process.
    let args: Vec<String> = (0..argc.max(0) as usize)
        .map(|i| {
            unsafe { CStr::from_ptr(*argv.add(i)) }
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let program: &'static [u8] = unsafe { std::slice::from_raw_parts(program, len as usize) };
    let flows = unsafe { std::slice::from_raw_parts(flows, n as usize) };
    let table: Vec<(u128, *const u8)> = flows
        .iter()
        .map(|f| {
            let code = f.code.wrapping_add(f.entry as usize);
            ((u128::from(f.high) << 64) | u128::from(f.low), code)
        })
        .collect();
    let code = main(&args, program, &table);
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    let program_code = PROGRAM_CODE.load(std::sync::atomic::Ordering::Relaxed);
    if program_code >= 0 {
        program_code
    } else if code == ExitCode::SUCCESS {
        0
    } else if code == ExitCode::from(2) {
        2
    } else {
        1
    }
}

/// An executable made from a project with `[program]` (spec/system.md
/// §9.1): runs the entry flow with `args`, all of them the program's.
fn run_built_program(
    name: &str,
    program: &Program<'static>,
    args: Vec<String>,
    table: &[(u128, *const u8)],
) -> ExitCode {
    if let Some(why) = crate::runtime::Engine::removed_in_env() {
        eprintln!("{name}: {why}");
        return ExitCode::from(2);
    }
    if std::env::var_os("PROM_ENGINE").is_none() {
        crate::runtime::Engine::set_default(crate::runtime::Engine::Native);
    }
    // SAFETY: as in `main`: the table is the object's, made with the
    // program by the same build of prom.
    unsafe { crate::runtime::use_typed_native_code(table) };
    let (project, _) = match program.project() {
        Ok(p) => p,
        Err(why) => {
            eprintln!("{name}: the program in this executable cannot be read: {why}");
            return ExitCode::FAILURE;
        }
    };
    let Some(m) = project.entry else {
        eprintln!("{name}: the program in this executable cannot be read");
        return ExitCode::FAILURE;
    };
    let providers = crate::provider::Providers::default();
    let code = super::program_code(name, project, m, args, &providers);
    super::print_native_stats();
    PROGRAM_CODE.store(i32::from(code), std::sync::atomic::Ordering::Relaxed);
    ExitCode::from(code)
}

/// The exit code of a program's run ([`run_built_program`]), which an
/// `ExitCode` does not tell: -1 when no program ran.
static PROGRAM_CODE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// An executable made by `prom build`: runs its flow with `args` (the
/// process's, the first naming the executable) as `prom run` does.
fn main(args: &[String], program: &'static [u8], table: &[(u128, *const u8)]) -> ExitCode {
    let name = args
        .first()
        .map(|a| {
            std::path::Path::new(a)
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_else(|| a.clone())
        })
        .unwrap_or_else(|| "program".into());
    let Some(program) = Program::decode(program) else {
        eprintln!("{name}: the program in this executable cannot be read");
        return ExitCode::FAILURE;
    };
    if program.build != env!("PROM_NATIVE_BUILD") {
        eprintln!("{name}: this executable was linked against another build of the prom runtime");
        return ExitCode::FAILURE;
    }
    let mut args: Vec<String> = args.iter().skip(1).cloned().collect();
    if program.program {
        return run_built_program(&name, &program, args, table);
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "{name}: runs flow `{}` of {} (made by `prom build`)\n\nUsage:\n  {name} [text]\n  {name} --input <json>\n         [--no-trace] [--reuse-answers] [--answers-older-than <age>] [--estimate]\n\nAs `prom run {} --flow {}`.",
            program.flow, program.entry, program.entry, program.flow
        );
        return ExitCode::SUCCESS;
    }
    // `PROM_ENGINE=tree`, `vm-dyn` or `native-dyn` asked for an engine
    // removed after prom 0.17: refused, as `prom` does.
    if let Some(why) = crate::runtime::Engine::removed_in_env() {
        eprintln!("{name}: {why}");
        return ExitCode::from(2);
    }
    // The flows run on their compiled code unless `PROM_ENGINE` names
    // another engine.
    if std::env::var_os("PROM_ENGINE").is_none() {
        crate::runtime::Engine::set_default(crate::runtime::Engine::Native);
    }
    // SAFETY: the table is the object's, made with the program by the same
    // build of prom (checked above, and by the linker: `prom_rt_abi_*`).
    unsafe { crate::runtime::use_typed_native_code(table) };
    // `--no-cache` means nothing here: there is nothing to cache.
    args.retain(|a| a != "--no-cache");
    let flow = program.flow.clone();
    let (project, calls) = match program.project() {
        Ok(p) => p,
        Err(why) => {
            eprintln!("{name}: the program in this executable cannot be read: {why}");
            return ExitCode::FAILURE;
        }
    };
    let code = super::run_flow(&name, &args, Some((project, flow, calls)));
    super::print_native_stats();
    code
}
