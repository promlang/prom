//! An executable made by `prom build`: the program it carries, and the
//! entry point its `main` calls (`prom_rt_main`).
//!
//! The program is the files of the project (its modules, `prom.toml` and
//! documents), which flow to run, and the build of prom that made it. The
//! executable loads the project from these copies, lowers its flows as
//! `prom run` does, and runs each flow's machine code when it was compiled
//! ahead of time (found by the fingerprint of its IR), on the virtual
//! machine otherwise.

use super::Calls;
use crate::cache::bytes::{Reader, Writer};
use crate::project::{self, Project};
use crate::span::FileId;
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int};
use std::process::ExitCode;

const MAGIC: &str = "prom-program 4";

/// What an executable made by `prom build` runs.
pub struct Program {
    /// `PROM_NATIVE_BUILD` of the prom that made it.
    pub build: String,
    /// The file of the flow, relative to the project root, with `/`.
    pub entry: String,
    pub flow: String,
    /// Each file, relative to the project root with `/`, and its text.
    pub files: Vec<(String, String)>,
    /// Whether its flows were compiled from their typed IR
    /// (the default, spec/typed.md §6.2.1; `PROM_BUILD_DYN=1` not): they run on the typed
    /// native engine.
    pub typed: bool,
    /// What the front end written in prom made of the project when it was
    /// built (spec/typed.md §6.58), so that the executable reads and
    /// checks nothing at start; whatever front end `prom build` was asked
    /// for (§6.60).
    pub checked: Checked,
}

/// A flow by its module (`/billing`) and its name.
pub type FlowName = (String, String);

/// What the front end written in prom made of the project of an
/// executable (spec/typed.md §6.58).
pub struct Checked {
    /// The tree of each module, by its file (relative, with `/`), encoded
    /// as the parse cache encodes trees (`cache::ast_codec`).
    pub trees: Vec<(String, Vec<u8>)>,
    /// The flows each flow runs (`--estimate`), by module (`/billing`)
    /// and name.
    pub calls: Vec<(FlowName, Vec<FlowName>)>,
    /// What the prom checker gave of the types lowering takes
    /// (`checked.typing`, spec/typed.md §6.56), encoded as the cache
    /// encodes values (`cache::value_codec`).
    pub typing: Vec<u8>,
    /// The modules (`/billing`) a run lowers, when not all of them
    /// ([`Project::lowers`], spec/typed.md §6.64).
    pub lowers: Option<Vec<String>>,
}

impl Program {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.str(MAGIC);
        w.str(&self.build);
        w.str(&self.entry);
        w.str(&self.flow);
        w.len(self.files.len());
        for (path, text) in &self.files {
            w.str(path);
            w.str(text);
        }
        w.bool(self.typed);
        {
            let c = &self.checked;
            w.len(c.trees.len());
            for (path, tree) in &c.trees {
                w.str(path);
                w.len(tree.len());
                w.buf.extend_from_slice(tree);
            }
            w.len(c.calls.len());
            for ((file, flow), callees) in &c.calls {
                w.str(file);
                w.str(flow);
                w.len(callees.len());
                for (file, flow) in callees {
                    w.str(file);
                    w.str(flow);
                }
            }
            w.len(c.typing.len());
            w.buf.extend_from_slice(&c.typing);
            w.bool(c.lowers.is_some());
            let lowers = c.lowers.as_deref().unwrap_or_default();
            w.len(lowers.len());
            for rel in lowers {
                w.str(rel);
            }
        }
        w.buf
    }

    pub fn decode(bytes: &[u8]) -> Option<Program> {
        let mut r = Reader::new(bytes);
        if r.str()? != MAGIC {
            return None;
        }
        let build = r.str()?.to_string();
        let entry = r.str()?.to_string();
        let flow = r.str()?.to_string();
        let n = r.uint()? as usize;
        let mut files = Vec::with_capacity(n.min(bytes.len()));
        for _ in 0..n {
            files.push((r.str()?.to_string(), r.str()?.to_string()));
        }
        let typed = r.bool()?;
        let checked = {
            {
                let n = r.len()?;
                let mut trees = Vec::with_capacity(n.min(bytes.len()));
                for _ in 0..n {
                    let path = r.string()?;
                    let len = r.len()?;
                    trees.push((path, r.bytes(len)?.to_vec()));
                }
                let n = r.len()?;
                let mut calls = Vec::with_capacity(n.min(bytes.len()));
                for _ in 0..n {
                    let caller = (r.string()?, r.string()?);
                    let k = r.len()?;
                    let mut callees = Vec::with_capacity(k.min(bytes.len()));
                    for _ in 0..k {
                        callees.push((r.string()?, r.string()?));
                    }
                    calls.push((caller, callees));
                }
                let len = r.len()?;
                let typing = r.bytes(len)?.to_vec();
                let some = r.bool()?;
                let n = r.len()?;
                let mut lowers = Vec::with_capacity(n.min(bytes.len()));
                for _ in 0..n {
                    lowers.push(r.string()?);
                }
                Checked {
                    trees,
                    calls,
                    typing,
                    lowers: some.then_some(lowers),
                }
            }
        };
        r.at_end().then_some(Program {
            build,
            entry,
            flow,
            files,
            typed,
            checked,
        })
    }

    /// The project, as `prom run` would load it from the files: with the
    /// trees the front end written in prom read when it was built, decoded
    /// (spec/typed.md §6.58); and the flows each flow runs, for
    /// `--estimate`.
    pub fn project(&self) -> (Project, Calls) {
        let files: Vec<(&str, &str)> = self
            .files
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        let c = &self.checked;
        let trees: HashMap<&str, &[u8]> = c
            .trees
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_slice()))
            .collect();
        let decode = |path: &str, id: FileId| {
            let (tree, diags) = crate::cache::ast_codec::decode(id, trees.get(path)?)?;
            Some((std::sync::Arc::new(tree).into(), diags))
        };
        let (mut project, _) = project::from_memory_with_entry_trees(&files, &self.entry, &decode);
        if let Some(lowers) = &c.lowers {
            let mask = project
                .modules
                .iter()
                .map(|m| lowers.contains(&m.rel))
                .collect();
            project.lowers = Some(mask);
        }
        // The types lowering takes: the prom checker's, read from what it
        // gave when the executable was built, when a flow is first lowered.
        if let Some(typing) = crate::cache::value_codec::decode(&c.typing) {
            project.shapes.type_with(crate::prom_types::carried);
            project.shapes.give_typing(typing);
        }
        let module = |rel: &str| project.modules.iter().position(|m| m.rel == rel);
        let mut calls = Calls::new();
        for ((file, flow), callees) in &c.calls {
            let Some(m) = module(file) else { continue };
            let callees = callees
                .iter()
                .filter_map(|(f, name)| Some((module(f)?, name.clone())))
                .collect();
            calls.insert((m, flow.clone()), callees);
        }
        (project, calls)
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
    let program = unsafe { std::slice::from_raw_parts(program, len as usize) };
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
    if code == ExitCode::SUCCESS {
        0
    } else if code == ExitCode::from(2) {
        2
    } else {
        1
    }
}

/// An executable made by `prom build`: runs its flow with `args` (the
/// process's, the first naming the executable) as `prom run` does.
fn main(args: &[String], program: &[u8], table: &[(u128, *const u8)]) -> ExitCode {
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
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "{name}: runs flow `{}` of {} (made by `prom build`)\n\nUsage:\n  {name} [text]\n  {name} --input <json>\n         [--no-trace] [--reuse-answers] [--answers-older-than <age>] [--estimate]\n\nAs `prom run {} --flow {}`.",
            program.flow, program.entry, program.entry, program.flow
        );
        return ExitCode::SUCCESS;
    }
    // `PROM_ENGINE=tree` asked for the tree interpreter, removed after
    // prom 0.17: refused, as `prom` does.
    if let Some(why) = crate::runtime::Engine::removed_in_env() {
        eprintln!("{name}: {why}");
        return ExitCode::from(2);
    }
    // The flows run on their compiled code unless `PROM_ENGINE` names
    // another engine.
    if std::env::var_os("PROM_ENGINE").is_none() {
        crate::runtime::Engine::set_default(match program.typed {
            true => crate::runtime::Engine::Native,
            false => crate::runtime::Engine::NativeDyn,
        });
    }
    // SAFETY: the table is the object's, made with the program by the same
    // build of prom (checked above, and by the linker: `prom_rt_abi_*`).
    unsafe {
        match program.typed {
            true => crate::runtime::use_typed_native_code(table),
            false => crate::runtime::use_native_code(table),
        }
    };
    // `--no-cache` means nothing here: there is nothing to cache.
    args.retain(|a| a != "--no-cache");
    let flow = program.flow.clone();
    let (project, calls) = program.project();
    let code = super::run_flow(&name, &args, Some((project, flow, calls)));
    super::print_native_stats();
    code
}
