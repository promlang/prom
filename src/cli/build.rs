//! `prom build <file-or-folder> [-o out] [--flow name]`: a standalone
//! executable that runs one flow the way `prom run` does (spec/core.md
//! §10, spec/ir.md §9).
//!
//! The project is read and checked by the front end written in prom, and
//! the flows compiled are those of its parser's trees. The executable
//! carries the project's files and what the front end made of them (its
//! trees, the flows each flow runs and the types, spec/typed.md §6.58), so
//! it reads and checks nothing at start, and each flow finds its compiled
//! code by the fingerprint of its typed IR.
//!
//! The flows of the project are compiled ahead of time, from their typed IR
//! (spec/typed.md §6.2.1), to an object file
//! (`crate::runtime::native_object`), which also carries the project's files
//! and a `main`; the system's C compiler (`cc`, or `CC`) links it against
//! the prom runtime, `libprom_rt.a` (the `rt/` crate), found next to the
//! `prom` executable or at `PROM_RT_LIB`.

use super::built::{Checked, Program};
use super::{Calls, paint};
use crate::decls::Decl;
use crate::project::Project;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const USAGE: &str =
    "prom build: give a .prom file or a project folder, e.g. `prom build reply.prom -o reply`";

pub fn cmd_build(args: &[String]) -> ExitCode {
    // `PROM_BUILD_DYN=1` asked for the dynamic IR, removed with the dynamic
    // engines after prom 0.17: refused, as `PROM_ENGINE=vm-dyn` is, rather
    // than build what was not asked for.
    if std::env::var("PROM_BUILD_DYN").is_ok_and(|v| v == "1") {
        eprintln!(
            "prom build: PROM_BUILD_DYN=1 is no longer taken: the dynamic engines were removed after prom 0.17; prom build compiles the typed IR"
        );
        return ExitCode::from(2);
    }
    let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let (mut target, mut out, mut flow_name) = (None, None, None);
    let mut use_cache = true;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            _ if let Some(f) = super::front_flag("prom build", a) => {
                if let Err(code) = f {
                    return code;
                }
            }
            "-o" | "--output" => match it.next() {
                Some(o) => out = Some(PathBuf::from(o)),
                None => {
                    eprintln!("prom build: `{a}` needs a file name");
                    return ExitCode::from(2);
                }
            },
            "--flow" => match it.next() {
                Some(f) => flow_name = Some(f.clone()),
                None => {
                    eprintln!("prom build: `--flow` needs the name of a flow");
                    return ExitCode::from(2);
                }
            },
            "--no-cache" => use_cache = false,
            _ if a.starts_with('-') => {
                eprintln!("prom build: unknown option `{a}`");
                return ExitCode::from(2);
            }
            _ if target.is_none() => target = Some(a.clone()),
            _ => {
                eprintln!("prom build: unexpected `{a}`");
                return ExitCode::from(2);
            }
        }
    }
    let Some(target) = target else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if cfg!(windows) {
        eprintln!("prom build: not supported on Windows yet");
        return ExitCode::FAILURE;
    }
    if !crate::runtime::Engine::native_available() {
        eprintln!(
            "prom build: this build of prom has no native engine (the `native` cargo feature); build prom from source with default features"
        );
        return ExitCode::FAILURE;
    }
    let Some((project, calls)) =
        super::load_checked_with(Path::new(&target), use_cache, true, super::Lowers::Carried)
    else {
        return ExitCode::FAILURE;
    };
    let (m, flow) = match pick_flow(&project, flow_name.as_deref()) {
        Ok(x) => x,
        Err(msg) => {
            eprintln!("prom build: {msg}");
            return ExitCode::from(2);
        }
    };
    let out = out.unwrap_or_else(|| {
        let stem = project.modules[m]
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| flow.clone());
        PathBuf::from(stem)
    });
    let rt = match runtime_library() {
        Ok(rt) => rt,
        Err(msg) => {
            eprintln!("prom build: {msg}");
            return ExitCode::FAILURE;
        }
    };

    // What the front end written in prom made of the project, carried so
    // that the executable reads and checks nothing at start (spec/typed.md
    // §6.58); taken before the flows are lowered, which reads it.
    let Some(checked) = checked(&project, &calls) else {
        eprintln!("prom build: the front end written in prom gave no types to carry");
        return ExitCode::FAILURE;
    };
    let program = program(&project, m, &flow, checked);
    let object = match crate::runtime::native_object(&project, &program.encode()) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("prom build: {e}");
            return ExitCode::FAILURE;
        }
    };
    // The object file, linked into `out` and then removed with its folder
    // on every way out of here (an error writing it or linking, a panic).
    let dir = Scratch(std::env::temp_dir().join(format!("prom-build-{}", std::process::id())));
    let obj = dir.0.join("program.o");
    if let Err(e) =
        std::fs::create_dir_all(&dir.0).and_then(|_| std::fs::write(&obj, &object.bytes))
    {
        eprintln!("prom build: cannot write {}: {e}", obj.display());
        return ExitCode::FAILURE;
    }
    let linked = link(&obj, &rt, &out);
    drop(dir);
    if let Err(msg) = linked {
        eprintln!("prom build: {msg}");
        return ExitCode::FAILURE;
    }
    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    let vm: Vec<String> = object
        .vm_flows
        .iter()
        .map(|(why, n)| format!("{n} ({why})"))
        .collect();
    eprintln!(
        "{} {} ({:.1} MB): flow `{flow}` of {}; {} flow(s) compiled to machine code{}",
        paint(color, "1;32", "built"),
        out.display(),
        size as f64 / 1_000_000.0,
        program.entry,
        object.native_flows,
        if vm.is_empty() {
            String::new()
        } else {
            format!(", on the virtual machine: {}", vm.join(", "))
        }
    );
    ExitCode::SUCCESS
}

/// A folder of `prom build`'s own under the system's temporary folder,
/// removed with what is in it when this is dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The module and the flow to build: `--flow` names it (in the file given,
/// or anywhere in a folder's project); without it, the only flow there is.
fn pick_flow(project: &Project, name: Option<&str>) -> Result<(usize, String), String> {
    let flows_of = |m: usize| -> Vec<String> {
        project.modules[m]
            .decls()
            .decls
            .iter()
            .filter_map(|d| match d {
                Decl::Flow(f) => Some(f.name.clone()),
                _ => None,
            })
            .collect()
    };
    let modules: Vec<usize> = match project.entry {
        Some(m) => vec![m],
        None => (0..project.modules.len()).collect(),
    };
    let all: Vec<(usize, String)> = modules
        .iter()
        .flat_map(|&m| flows_of(m).into_iter().map(move |f| (m, f)))
        .collect();
    let rel = |m: usize| project.modules[m].rel.trim_start_matches('/').to_string();
    let listed = || {
        all.iter()
            .map(|(m, f)| {
                if project.entry.is_some() {
                    f.clone()
                } else {
                    format!("{f} ({})", rel(*m))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let hits: Vec<&(usize, String)> = match name {
        Some(n) => all.iter().filter(|(_, f)| f == n).collect(),
        None => all.iter().collect(),
    };
    match (name, hits.as_slice()) {
        (_, [one]) => Ok((*one).clone()),
        (None, []) => Err("there is no flow to build".into()),
        (None, _) => Err(format!(
            "say which flow to build with --flow (flows: {})",
            listed()
        )),
        (Some(n), []) => Err(format!("no flow `{n}` (flows: {})", listed())),
        (Some(n), several) => Err(format!(
            "there is a flow `{n}` in several modules ({}); give its file",
            several
                .iter()
                .map(|(m, _)| rel(*m))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The program an executable carries: the files of the project (its
/// `prom.toml`, modules and documents) and the flow.
fn program(project: &Project, m: usize, flow: &str, checked: Checked) -> Program {
    let rel = |p: &Path| rel_path(project, p);
    let mut files = vec![];
    if project.has_config {
        let path = project.root.join(crate::project::CONFIG_FILE);
        if let Some(id) = project.sources.find(&path) {
            files.push((
                crate::project::CONFIG_FILE.to_string(),
                project.sources.get(id).text().to_string(),
            ));
        }
    }
    for module in &project.modules {
        files.push((
            rel(&module.path),
            project.sources.get(module.file).text().to_string(),
        ));
    }
    for k in &project.knowledge {
        if let Ok(text) = std::fs::read_to_string(project.root.join(&k.rel)) {
            files.push((k.rel.clone(), text));
        }
    }
    Program {
        build: env!("PROM_NATIVE_BUILD").to_string(),
        entry: rel(&project.modules[m].path),
        flow: flow.to_string(),
        files,
        checked,
    }
}

/// The path of `p` relative to the project root, with `/`, as the
/// executable names its files.
fn rel_path(project: &Project, p: &Path) -> String {
    p.strip_prefix(&project.root)
        .unwrap_or(p)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// What the front end written in prom made of `project` (its trees, the
/// flows each flow runs, the types lowering takes), as the executable
/// carries it: `None` when the prom checker gave no types (never, for a
/// project without errors read by it).
///
/// The trees are what the executable lowers its flows from when it
/// starts: the one use of the tree left outside lowering (PROM-156 step
/// 4, spec/typed.md §6.78), until the executable carries its lowered
/// program instead (the lowered TIR's codec, step 6).
fn checked(project: &Project, calls: &Calls) -> Option<Checked> {
    let typing = project.shapes.typing_now()?;
    let typing = crate::cache::value_codec::encode(&typing)?;
    let mut trees = vec![];
    for module in &project.modules {
        let tree = crate::cache::ast_codec::encode(module.file, &module.ast, &[])?;
        trees.push((rel_path(project, &module.path), tree));
    }
    let rel = |m: usize| project.modules[m].rel.clone();
    let mut calls: Vec<_> = calls
        .iter()
        .map(|((m, f), callees)| {
            let callees = callees.iter().map(|(m, f)| (rel(*m), f.clone())).collect();
            ((rel(*m), f.clone()), callees)
        })
        .collect();
    calls.sort();
    let lowers = project.lowers.as_ref().map(|l| {
        (0..project.modules.len())
            .filter(|&m| l[m])
            .map(rel)
            .collect()
    });
    Some(Checked {
        trees,
        calls,
        typing,
        lowers,
    })
}

/// `libprom_rt.a`: at `PROM_RT_LIB`, else next to the `prom` executable
/// (or in `../lib/prom/` from it).
fn runtime_library() -> Result<PathBuf, String> {
    const NAME: &str = "libprom_rt.a";
    if let Some(p) = std::env::var_os("PROM_RT_LIB") {
        let p = PathBuf::from(p);
        return if p.is_file() {
            Ok(p)
        } else {
            Err(format!(
                "PROM_RT_LIB is {}, which is not a file",
                p.display()
            ))
        };
    }
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot find the prom executable: {e}"))?;
    let dir = exe.parent().unwrap_or(Path::new("."));
    let candidates = [dir.join(NAME), dir.join("../lib/prom").join(NAME)];
    candidates
        .iter()
        .find(|p| p.is_file())
        .cloned()
        .ok_or_else(|| {
            format!(
                "cannot find the prom runtime library ({NAME}) next to {}; build it with `cargo build -p prom-rt` (add `--release` for a release build of prom), or set PROM_RT_LIB to its path",
                exe.display()
            )
        })
}

/// Links `obj` against the runtime `rt` with the system's C compiler.
fn link(obj: &Path, rt: &Path, out: &Path) -> Result<(), String> {
    // A prom built for musl (the release binaries for Linux) has a runtime
    // library for musl, linked statically by musl's compiler driver.
    let default_cc = if cfg!(target_env = "musl") {
        "musl-gcc"
    } else {
        "cc"
    };
    let cc = std::env::var("CC").unwrap_or_else(|_| default_cc.into());
    let mut cmd = Command::new(&cc);
    cmd.arg(obj).arg(rt).arg("-o").arg(out);
    // What the Rust standard library needs from the system
    // (`rustc --print native-static-libs`), and dropping unused code.
    if cfg!(target_os = "macos") {
        // The machine prom was built for, which is not the compiler's
        // default when an Intel prom runs under Rosetta 2.
        let arch = if cfg!(target_arch = "x86_64") {
            "x86_64"
        } else {
            "arm64"
        };
        cmd.args(["-arch", arch, "-Wl,-dead_strip", "-liconv"]);
    } else if cfg!(target_env = "musl") {
        cmd.args(["-static", "-Wl,--gc-sections", "-lc"]);
    } else {
        cmd.args([
            "-Wl,--gc-sections",
            "-lgcc_s",
            "-lutil",
            "-lrt",
            "-lpthread",
            "-lm",
            "-ldl",
            "-lc",
        ]);
    }
    let output = cmd.output().map_err(|e| {
        format!("cannot run the C compiler `{cc}` to link the executable ({e}); `prom build` needs one on PATH (or named by CC)")
    })?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let hint = if stderr.contains("prom_rt_abi_") {
        "\nthe runtime library is from another build of prom: build it again with `cargo build -p prom-rt` (with the same profile as prom)"
    } else {
        ""
    };
    Err(format!(
        "linking with `{cc}` failed ({}):\n{}{hint}",
        output.status,
        stderr.trim_end()
    ))
}
