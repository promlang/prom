//! The lowered program an executable made by `prom build` carries
//! (spec/tir-codec.md, spec/typed.md §6.79): read back into a project of
//! the same files with no tree, it is the program lowering makes, flow for
//! flow, with the same declarations, and runs as it does, every value
//! `dyn` too; and bytes that are not one, cut, changed or made up, are
//! refused, never read into a panic.

use super::*;
use crate::cli::built;
use crate::project::{Project, from_memory};
use crate::runtime::tir::lowered;
use crate::runtime::{Ai, Answer, AskRequest};

/// The files of a project: each path and its text.
type Files = Vec<(String, String)>;

/// The files of a project with questions, documents, several modules,
/// `use`, record types with descriptions, a choice and tests.
fn support() -> Vec<(String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/support");
    let mut files: Vec<(String, String)> = std::fs::read_dir(&dir)
        .expect("examples/support")
        .filter(|e| e.as_ref().is_ok_and(|e| e.path().is_file()))
        .map(|e| {
            let path = e.expect("a file").path();
            let name = path
                .file_name()
                .expect("a name")
                .to_string_lossy()
                .into_owned();
            (name, std::fs::read_to_string(&path).expect("text"))
        })
        .collect();
    files.sort();
    // `prom.toml` first, as a project in memory reads it.
    files.sort_by_key(|(n, _)| n != crate::project::CONFIG_FILE);
    files
}

/// A flow whose types may not hold (W0280), which runs with every value
/// `dyn` (spec/typed.md §6.74), run by one that runs typed, and a test.
const UNSOUND: &str = r#"assessment has:
    amount: number, optional
    note: text, optional

shade is one of:
    light has:
        level: integer
    dark

flow risky assessment, gives yes/no:
    finish with assessment.amount > 5

flow both items as list of assessment, gives list of yes/no:
    set out to []
    for each a in items:
        set r to run risky with assessment: a
        add r to out
    finish with out

flow tone s as shade, gives integer:
    when s is light:
        finish with s.level
    otherwise:
        finish with 0

test "risky":
    assessment: assessment:
        amount: 7
    expect result: yes
"#;

/// The tests of the typed engine: one flow for each typed instruction.
fn engine_tests() -> Vec<(String, String)> {
    vec![("main.prom".into(), super::tests::SRC.to_string())]
}

/// The offline tests of `bytes` (spec/typed.md §6.77): its type, kernel
/// functions and constants.
fn bytes() -> Vec<(String, String)> {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/offline/bytes.prom");
    vec![(
        "main.prom".into(),
        std::fs::read_to_string(path).expect("text"),
    )]
}

/// The offline tests of outcomes (spec/typed.md §6.81): `outcome of X`,
/// `system problem`, the system's kernel functions and `or stop`, with the
/// project's file they read.
fn outcomes() -> Vec<(String, String)> {
    fixture("outcomes", &["main.prom", "prom.toml", "data/note.txt"])
}

/// The offline tests of files and folders (spec/typed.md §6.83): the
/// operations of the system that write, open files and locks, and the
/// types of what they give.
fn files() -> Vec<(String, String)> {
    fixture("files", &["main.prom", "prom.toml", "data/lines.txt"])
}

/// The offline tests of a program (spec/typed.md §6.88): its arguments,
/// environment variables and the standard streams.
fn program() -> Vec<(String, String)> {
    fixture("program", &["main.prom", "prom.toml"])
}

/// The offline tests of child processes (spec/system.md §10): commands,
/// finished commands and processes. Carried, not run here: they run `prom`
/// itself.
fn processes() -> Vec<(String, String)> {
    fixture("processes", &["main.prom", "prom.toml", "child.prom"])
}

/// The offline tests of tasks, channels and shared cells (spec/system.md
/// §12).
fn tasks() -> Vec<(String, String)> {
    fixture("tasks", &["main.prom", "prom.toml"])
}

/// The offline tests of sockets (spec/system.md §13).
fn sockets() -> Vec<(String, String)> {
    fixture("sockets", &["main.prom", "prom.toml"])
}

/// The folder of the offline fixture `name`.
fn fixture_dir(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/offline")
        .join(name)
}

fn fixture(name: &str, files: &[&str]) -> Vec<(String, String)> {
    let dir = fixture_dir(name);
    files
        .iter()
        .map(|f| {
            (
                f.to_string(),
                std::fs::read_to_string(dir.join(f)).expect("text"),
            )
        })
        .collect()
}

fn unsound() -> Vec<(String, String)> {
    vec![("main.prom".into(), UNSOUND.to_string())]
}

fn refs(files: &[(String, String)]) -> Vec<(&str, &str)> {
    files
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect()
}

/// The project of `files`, lowered here.
fn lowered_here(files: &[(String, String)]) -> Project {
    let (p, diags) = from_memory(&refs(files));
    assert!(
        diags
            .iter()
            .all(|d| d.severity != crate::diag::Severity::Error),
        "{diags:?}"
    );
    p
}

/// The lowered program of `p`, its modules named by their files.
fn lowered_of(p: &Project) -> Vec<u8> {
    let rel = |m: usize| {
        p.modules[m]
            .path
            .to_string_lossy()
            .trim_start_matches('/')
            .to_string()
    };
    crate::runtime::lowered_program(p, &rel).expect("a lowered program")
}

/// The project of `files` running the lowered program `bytes`, as an
/// executable makes it ([`built::Program::project`]).
fn carried(files: &[(String, String)], bytes: Vec<u8>) -> Result<Project, &'static str> {
    let lowered: &'static [u8] = Box::leak(bytes.into_boxed_slice());
    let entry = files
        .iter()
        .find(|(p, _)| p.ends_with(".prom"))
        .map(|(p, _)| p.clone())
        .expect("a module");
    let program = built::Program {
        build: String::new(),
        entry,
        flow: String::new(),
        program: false,
        files: files.to_vec(),
        calls: vec![],
        lowers: None,
        lowered,
    };
    program.project().map(|(p, _)| p)
}

struct Answers {
    asked: std::sync::Mutex<Vec<String>>,
}

impl Ai for Answers {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        let schema = without_ids(&format!("{:?}", req.schema));
        let docs: Vec<&str> = req.documents.iter().map(|(n, _)| n.as_str()).collect();
        self.asked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!(
                "{} {schema} {docs:?} {}",
                req.key.step, req.fallback
            ));
        let json = match req.key.step.as_str() {
            "topic" => serde_json::json!("billing"),
            "assess" => {
                serde_json::json!({"eligible": true, "reason": "twice", "amount": 9_000_000})
            }
            _ => serde_json::json!({"message": "ok", "escalate": false}),
        };
        Ok(Answer {
            value: Value::from_json(&json),
            usage: None,
            attempts: 1,
        })
    }
}

/// `s` with the numbers that tell shapes apart (`id: 20`) left out: each
/// project numbers its own.
fn without_ids(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(at) = rest.find("id: ") {
        out.push_str(&rest[..at + 4]);
        rest = rest[at + 4..].trim_start_matches(|c: char| c.is_ascii_digit());
    }
    out.push_str(rest);
    out
}

/// Every flow of `p`'s typed program as the engines see it: its TIR (the
/// questions' shapes and documents too), how it runs, what is zeroed.
fn flows(p: &Project) -> Vec<String> {
    let ai = Answers {
        asked: Default::default(),
    };
    let rt = Runtime::new(p, &ai);
    let prog = rt.typed_program();
    (0..prog.flows.len())
        .map(|k| {
            let f = &prog.flows[k];
            without_ids(&format!(
                "{:?} {:?} {:?}\n{}",
                f.tir,
                f.mode,
                f.zero(),
                f.tir.dump(prog.types(&rt), &prog.layouts, p)
            ))
        })
        .collect()
}

/// Each module's declarations, as bytes.
fn decls(p: &Project) -> Vec<Vec<u8>> {
    p.modules
        .iter()
        .map(|m| crate::decls::codec::encode(m.decls()))
        .collect()
}

/// Runs flow `name` of module `m` of `p` with `inputs` on the typed VM,
/// every value `dyn` or not: what it gives and what it asked.
fn run(p: &Project, m: usize, name: &str, inputs: serde_json::Value, dynamic: bool) -> String {
    let ai = Answers {
        asked: Default::default(),
    };
    let mut rt = Runtime::new(p, &ai);
    rt.engine = Engine::Vm;
    let flow = rt.flow(m, name).expect("a flow");
    let given = match Value::from_json(&inputs) {
        Value::Record(r) => r
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect::<HashMap<_, _>>(),
        _ => HashMap::new(),
    };
    super::EVERY_FLOW_DYN_HERE.with(|c| c.set(dynamic));
    let out = rt.run(m, flow, given);
    super::EVERY_FLOW_DYN_HERE.with(|c| c.set(false));
    let asked = ai.asked.into_inner().unwrap_or_else(|e| e.into_inner());
    format!("{:?}\n{asked:?}", out.map(|v| v.to_json()))
}

#[test]
fn a_carried_program_is_the_program_made() {
    for files in [
        support(),
        engine_tests(),
        unsound(),
        bytes(),
        outcomes(),
        files(),
        program(),
        processes(),
        tasks(),
        sockets(),
    ] {
        let here = lowered_here(&files);
        let bytes = lowered_of(&here);
        let there = carried(&files, bytes.clone()).expect("carried");
        // Nothing of it is lowered: its modules have no tree.
        assert_eq!(decls(&here), decls(&there));
        assert_eq!(flows(&here), flows(&there));
        // Written again, it is the same bytes.
        assert_eq!(lowered_of(&there), bytes);
    }
}

#[test]
fn a_carried_program_runs_as_the_program_made() {
    let cases: Vec<(Files, &str, serde_json::Value)> = vec![
        (
            support(),
            "handle",
            serde_json::json!({"ticket": {"subject": "refund", "body": "charged twice"}}),
        ),
        (
            unsound(),
            "both",
            serde_json::json!({"items": [{"amount": 7}, {"amount": 2}, {}]}),
        ),
        (unsound(), "risky", serde_json::json!({"assessment": {}})),
        (bytes(), "hex_of", serde_json::json!({"t": "héllo"})),
        (bytes(), "parts", serde_json::json!({"t": "a,b,c"})),
        (
            bytes(),
            "cut",
            serde_json::json!({"l": [1, 2, 3, 250, 7], "a": 2, "z": 4}),
        ),
        (outcomes(), "note", serde_json::json!({})),
        (
            outcomes(),
            "described",
            serde_json::json!({"name": "note.txt"}),
        ),
        (
            outcomes(),
            "described",
            serde_json::json!({"name": "none.txt"}),
        ),
        (
            outcomes(),
            "first_line",
            serde_json::json!({"name": "none.txt"}),
        ),
        (
            outcomes(),
            "or_stopped",
            serde_json::json!({"name": "none.txt"}),
        ),
        (
            outcomes(),
            "untried",
            serde_json::json!({"name": "none.txt"}),
        ),
        (
            outcomes(),
            "config_text",
            serde_json::json!({"folder": "data"}),
        ),
        (outcomes(), "sized", serde_json::json!({"name": "none.txt"})),
        (
            outcomes(),
            "sized_or_stop",
            serde_json::json!({"name": "note.txt"}),
        ),
        (
            outcomes(),
            "kinds",
            serde_json::json!({"names": ["note.txt", "none.txt", "../x"]}),
        ),
        (outcomes(), "maybe_default", serde_json::json!({"name": ""})),
        (
            outcomes(),
            "exists_tried",
            serde_json::json!({"path": "/etc/hosts"}),
        ),
        (
            outcomes(),
            "old_read_tried",
            serde_json::json!({"path": "../x"}),
        ),
        (
            unsound(),
            "tone",
            serde_json::json!({"s": {"kind": "light", "level": 4}}),
        ),
        (files(), "whole", serde_json::json!({})),
        (files(), "listing", serde_json::json!({})),
        (files(), "failures", serde_json::json!({})),
        (files(), "streams", serde_json::json!({})),
        (files(), "locked", serde_json::json!({})),
        (files(), "stops_locked", serde_json::json!({})),
        (files(), "paths", serde_json::json!({})),
        (
            files(),
            "refused",
            serde_json::json!({"name": "scratch/../data/x.txt"}),
        ),
        (program(), "arguments_in_a_test", serde_json::json!({})),
        (program(), "variables", serde_json::json!({})),
        (program(), "streams", serde_json::json!({})),
        (tasks(), "pool", serde_json::json!({})),
        (
            tasks(),
            "doubled",
            serde_json::json!({"numbers": [1, 2, 3]}),
        ),
        (tasks(), "counted", serde_json::json!({})),
        (tasks(), "memo", serde_json::json!({})),
        (tasks(), "failures", serde_json::json!({})),
        (tasks(), "own_line_stop", serde_json::json!({})),
        (tasks(), "nested", serde_json::json!({})),
        (sockets(), "server", serde_json::json!({})),
        (sockets(), "many", serde_json::json!({})),
        (sockets(), "half_closed", serde_json::json!({})),
        (sockets(), "failures", serde_json::json!({})),
    ];
    for (files, name, inputs) in cases {
        let mut here = lowered_here(&files);
        let mut there = carried(&files, lowered_of(&here)).expect("carried");
        // Both work on the disk from the fixture's folder, as an
        // executable started there does (spec/system.md §8.1).
        let folder = if files.iter().any(|(f, _)| f == "data/lines.txt") {
            fixture_dir("files")
        } else if files.iter().any(|(_, t)| t.contains("[program]")) {
            fixture_dir("program")
        } else {
            fixture_dir("outcomes")
        };
        here.folder = Some(folder.clone());
        there.folder = Some(folder);
        let m = here.entry.unwrap_or(0);
        let m = (0..here.modules.len())
            .find(|&k| {
                here.modules[k]
                    .decls()
                    .decls
                    .iter()
                    .any(|d| matches!(d, crate::decls::Decl::Flow(f) if f.name == name))
            })
            .unwrap_or(m);
        for dynamic in [false, true] {
            let want = run(&here, m, name, inputs.clone(), dynamic);
            let got = run(&there, m, name, inputs.clone(), dynamic);
            assert_eq!(want, got, "{name}, every value dyn: {dynamic}");
            if name == "note" {
                // The project's file is read from the disk.
                assert!(got.starts_with("Ok(String(\"hello\\n\"))"), "{got}");
            }
        }
    }
}

/// A small generator of numbers, the same on every machine.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// `good` changed at random by `rng`: a byte changed, cut short, a byte
/// put in or taken out, or a run of bytes made up.
fn broken(good: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut b = good.to_vec();
    for _ in 0..1 + rng.below(3) {
        let at = rng.below(b.len());
        match rng.below(6) {
            0 | 1 => {
                if let Some(x) = b.get_mut(at) {
                    *x ^= 1 << rng.below(8);
                }
            }
            2 => b.truncate(at),
            3 => b.insert(at.min(b.len()), rng.next() as u8),
            4 => {
                if at < b.len() {
                    b.remove(at);
                }
            }
            _ => {
                for k in at..(at + 1 + rng.below(16)).min(b.len()) {
                    b[k] = rng.next() as u8;
                }
            }
        }
    }
    b
}

/// The bytes of a lowered program of `modules`, `typed` and `dynamic`,
/// with a checksum that matches: what gets past the checksum to every
/// reader behind it.
fn with_checksum(modules: &[(String, Vec<u8>)], typed: &[u8], dynamic: &[u8]) -> Vec<u8> {
    lowered::encode(modules, typed, dynamic)
}

#[test]
fn bytes_that_are_not_a_lowered_program_are_refused() {
    for files in [
        support(),
        unsound(),
        engine_tests(),
        bytes(),
        outcomes(),
        files(),
        program(),
        processes(),
        tasks(),
        sockets(),
    ] {
        let here = lowered_here(&files);
        let good = lowered_of(&here);
        let parts = lowered::split(&good).expect("whole");
        let modules: Vec<(String, Vec<u8>)> = parts
            .modules
            .iter()
            .map(|(f, d)| (f.to_string(), d.to_vec()))
            .collect();
        let (typed, dynamic) = (parts.typed.to_vec(), parts.dynamic.to_vec());
        let types = crate::runtime::tir::keep::decode_types_alone(&typed)
            .expect("a table")
            .0
            .len();
        // Whole bytes changed anywhere: the checksum refuses them.
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for _ in 0..200 {
            let bad = broken(&good, &mut rng);
            if bad != good {
                assert!(lowered::split(&bad).is_err());
                assert!(carried(&files, bad).is_err());
            }
        }
        // Each part changed behind a checksum that matches: its reader
        // refuses it, or reads something the checks after it refuse, or
        // (a change that means the same, as in a text) runs; never a panic.
        let rounds = if files.len() > 1 { 300 } else { 150 };
        for round in 0..rounds {
            let mut modules = modules.clone();
            let (mut t, mut d) = (typed.clone(), dynamic.clone());
            match round % 3 {
                0 => {
                    let k = rng.below(modules.len());
                    modules[k].1 = broken(&modules[k].1, &mut rng);
                    let _ = crate::decls::codec::decode(&modules[k].1);
                }
                1 => t = broken(&typed, &mut rng),
                _ => {
                    d = broken(&dynamic, &mut rng);
                    if let Some(read) = lowered::read_dynamic(types, &d) {
                        // What is read is verified once ownership is made
                        // explicit, which refuses what is not sound.
                        let tirs: Vec<Tir> = read.into_iter().map(|(t, _)| t).collect();
                        let rt_p = lowered_here(&files);
                        let rt = Runtime::new(&rt_p, &NoAi);
                        let layouts = Layouts::new(rt.checked_types());
                        for t in &tirs {
                            let _ = Runtime::verify_one(
                                t,
                                &Default::default(),
                                rt.checked_types(),
                                &layouts,
                            );
                        }
                    }
                }
            }
            let bytes = with_checksum(&modules, &t, &d);
            let _ = carried(&files, bytes);
        }
        // Made-up bytes, at every length up to a few hundred.
        for n in 0..300 {
            let junk: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
            let _ = crate::decls::codec::decode(&junk);
            let _ = lowered::read_dynamic(types, &junk);
            let _ = crate::runtime::tir::keep::decode_types_alone(&junk);
            let _ = carried(&files, with_checksum(&modules, &junk, &dynamic));
        }
    }
}

/// Declarations nested deeper than the reader takes are refused, not read
/// on a stack they could overflow.
#[test]
fn declarations_nested_too_deep_are_refused() {
    use crate::cache::bytes::Writer;
    let mut w = Writer::default();
    w.len(1);
    w.u8(1); // a record type
    w.str("deep");
    w.len(1); // one field
    w.str("f");
    for _ in 0..100_000 {
        w.u8(2); // `list of` ...
    }
    w.u8(1); // ... yes/no
    w.bool(false);
    w.u8(0);
    assert!(crate::decls::codec::decode(&w.buf).is_none());
}

struct NoAi;

impl Ai for NoAi {
    fn ask(&self, _: &AskRequest) -> Result<Answer, Halt> {
        Err(Halt::Error("no questions".into()))
    }
}

/// Runs flow `name` of `p` (its first module) with `inputs` on the typed
/// VM with every value `dyn`: what it gives, or why it stopped.
fn run_dyn(p: &Project, name: &str, inputs: serde_json::Value) -> Result<Value, Halt> {
    let ai = Answers {
        asked: Default::default(),
    };
    let mut rt = Runtime::new(p, &ai);
    rt.engine = Engine::Vm;
    let flow = rt.flow(0, name).expect("a flow");
    let given = match Value::from_json(&inputs) {
        Value::Record(r) => r
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect::<HashMap<_, _>>(),
        _ => HashMap::new(),
    };
    super::EVERY_FLOW_DYN_HERE.with(|c| c.set(true));
    let out = rt.run(0, flow, given);
    super::EVERY_FLOW_DYN_HERE.with(|c| c.set(false));
    out
}

/// The flows lowered with every value `dyn` are read only when one first
/// runs so. Bytes there that pass the checksum but are not such flows
/// (made so on purpose: the checksum refuses bytes damaged by chance) let
/// the program start, and a run that needs them stops with a clean error
/// naming the damage, never a panic.
#[test]
fn carried_flows_lowered_dyn_that_are_not_sound_stop_the_run_cleanly() {
    let files = unsound();
    let here = lowered_here(&files);
    let good = lowered_of(&here);
    let parts = lowered::split(&good).expect("whole");
    let modules: Vec<(String, Vec<u8>)> = parts
        .modules
        .iter()
        .map(|(f, d)| (f.to_string(), d.to_vec()))
        .collect();
    let typed = parts.typed.to_vec();
    let types = crate::runtime::tir::keep::decode_types_alone(&typed)
        .expect("a table")
        .0
        .len();
    let read = lowered::read_dynamic(types, parts.dynamic).expect("whole");
    let tirs: Vec<Tir> = read.into_iter().map(|(t, _)| t).collect();
    // Bytes that are not flows; no flows; a flow that is not sound (a jump
    // to a block it does not have); one that runs a flow not there.
    let mut unsound_tirs = tirs.clone();
    unsound_tirs[0].blocks[0].end = Term::Jmp(9_999);
    let mut missing = tirs.clone();
    missing.retain(|t| t.name != "risky");
    let damaged: Vec<(&str, Vec<u8>)> = vec![
        ("junk", vec![3, 1, 2, 250, 7]),
        ("none", lowered::encode_dynamic(&[]).expect("bytes")),
        (
            "not sound",
            lowered::encode_dynamic(&unsound_tirs).expect("bytes"),
        ),
        ("missing", lowered::encode_dynamic(&missing).expect("bytes")),
    ];
    let inputs = serde_json::json!({"items": [{"amount": 7}, {}]});
    // The bytes as they are run, every value `dyn`.
    let want = run_dyn(&here, "both", inputs.clone()).map(|v| v.to_json());
    let fine = carried(&files, good.clone()).expect("carried");
    assert_eq!(
        want,
        run_dyn(&fine, "both", inputs.clone()).map(|v| v.to_json())
    );
    for (what, dynamic) in damaged {
        let bytes = with_checksum(&modules, &typed, &dynamic);
        // It starts: the flows lowered `dyn` are not read yet.
        let there = carried(&files, bytes).unwrap_or_else(|e| panic!("{what}: {e}"));
        match run_dyn(&there, "both", inputs.clone()) {
            Err(Halt::Error(e)) => assert!(
                e.starts_with("the program in this executable cannot be read: ")
                    && e.ends_with("; build it again with `prom build`"),
                "{what}: {e}"
            ),
            other => panic!("{what}: {:?}", other.map(|v| v.to_json())),
        }
    }
    // The flows lowered `dyn` changed at random behind a checksum that
    // matches, and made into the program a run takes (not run: a flow
    // changed so may loop for ever, as a program can): the program, or why
    // not, never a panic.
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let dynamic = parts.dynamic.to_vec();
    let roots: Vec<(usize, usize)> = tirs.iter().map(|t| (t.module, t.decl)).collect();
    for _ in 0..400 {
        let d = broken(&dynamic, &mut rng);
        if let Ok(there) = carried(&files, with_checksum(&modules, &typed, &d)) {
            let rt = Runtime::new(&there, &NoAi);
            let layouts = rt.typed_program().layouts.clone();
            let _ = rt.tir_dynamic_from(&layouts, &roots);
        }
    }
}
