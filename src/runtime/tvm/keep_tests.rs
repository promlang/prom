//! The typed program kept between processes (spec/typed.md §6.10): read
//! back, it is the program made in the process, flow for flow, and runs as
//! it does; an entry cut, changed, of another format or for another project
//! is a miss, never used, and the program made again is written again.

use super::*;
use crate::project::{Project, from_memory};
use crate::runtime::tir::keep;
use crate::typed::values::Gen;

/// The flows of the typed engine's tests that do not ask (the programs
/// that ask are kept too: `carry_tests`).
fn source() -> String {
    let src = super::tests::SRC;
    src[..src.find("flow together_ask").expect("the last flow")].to_string()
        + r#"
flow both t as text, gives text:
    together:
        set a to length of t
        set b to t + "!"
    finish with b + a as text
"#
}

fn project(src: &str) -> Project {
    let (p, diags) = from_memory(&[("main.prom", src)]);
    assert!(diags.is_empty());
    p
}

struct NoAi;

impl Ai for NoAi {
    fn ask(&self, _: &AskRequest) -> Result<Answer, Halt> {
        Err(Halt::Error("no questions".into()))
    }
}

use crate::runtime::{Ai, Answer, AskRequest};

/// A folder of its own in the user's cache of the tests (under `target/`,
/// `.cargo/config.toml`).
fn folder(name: &str) -> crate::test_temp::TempDir {
    let base = crate::cache::user_dir().unwrap_or_else(std::env::temp_dir);
    crate::test_temp::TempDir::new_in(&base, &format!("test-typed-program-{name}"))
}

const KEY: &str = "test typed program";

/// The key of the program kept for `dir`: the store is the process's,
/// whatever the folder, so each folder's program has a key of its own.
fn key(dir: &std::path::Path) -> String {
    format!("{KEY} {}", dir.display())
}

/// The project of `src`, keeping its typed program in `dir`, its program
/// made (or read) and written as `prom check --selfhost` does.
fn prepared(src: &str, dir: &std::path::Path) -> Project {
    let p = project(src);
    p.shapes.keep_program_in(dir.to_path_buf(), key(dir));
    let mut rt = Runtime::new(&p, &NoAi);
    rt.engine = Engine::Vm;
    rt.prepare();
    // Written to the store as a command ends.
    crate::cache::store::flush();
    p
}

fn was_read(p: &Project) -> bool {
    let rt = Runtime::new(p, &NoAi);
    rt.typed_program().kept
}

fn entry(dir: &std::path::Path) -> std::path::PathBuf {
    crate::cache::entry_path("typed", &key(dir), KEPT_TEXT)
}

/// Every flow as the engines see it: its TIR (all of it), how it runs and
/// its code's fingerprint.
fn flows(p: &Project) -> Vec<String> {
    flows_with(p, true)
}

/// [`flows`], the shapes of the inputs of the bridges left out: a program
/// linked into prom has none, the selfhost programs being given what they
/// made (spec/typed.md §6.50).
fn flows_without_shapes(p: &Project) -> Vec<String> {
    flows_with(p, false)
}

fn flows_with(p: &Project, shapes: bool) -> Vec<String> {
    let rt = Runtime::new(p, &NoAi);
    let prog = rt.typed_program();
    (0..prog.flows.len())
        .map(|k| {
            let f = &prog.flows[k];
            #[cfg(prom_native)]
            let fp = tnative::fingerprint(prog, k);
            #[cfg(not(prom_native))]
            let fp = 0;
            let mut tir = (*f.tir).clone();
            if !shapes {
                for (_, _, schema) in tir.bridge.inputs.iter_mut() {
                    *schema = None;
                }
            }
            format!(
                "{:?} {:?} {:?} {fp:x}\n{}",
                tir,
                f.mode,
                f.zero(),
                f.tir.dump(prog.types(&rt), &prog.layouts, p)
            )
        })
        .map(|s: String| without_shape_ids(&s))
        .collect()
}

/// `s` with the numbers of the shapes of the bridges (`id: 20`) left out:
/// each project numbers its own.
fn without_shape_ids(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(at) = rest.find("id: ") {
        out.push_str(&rest[..at + 4]);
        rest = rest[at + 4..].trim_start_matches(|c: char| c.is_ascii_digit());
    }
    out.push_str(rest);
    out
}

#[test]
fn a_kept_program_is_the_program_made() {
    let dir = folder("same");
    let src = source();
    let made = prepared(&src, &dir);
    assert!(!was_read(&made));
    assert!(entry(&dir).exists(), "written by `prepare`");
    let read = prepared(&src, &dir);
    assert!(was_read(&read));
    assert_eq!(flows(&made), flows(&read));
    // And it runs as the one made, on values made from the inputs' types.
    let rt = Runtime::new(&made, &NoAi);
    let types = rt.checked_types();
    let layouts = crate::typed::Layouts::new(types);
    let mut runs = 0;
    // The checker's types of each flow, found by its tree.
    for flow in made.modules[0].ast.decls.iter().filter_map(|d| match d {
        crate::ast::Decl::Flow(f) => Some(f),
        _ => None,
    }) {
        let ft = types.flow(flow).expect("typed");
        for seed in 0..5u64 {
            let mut g = Gen::new(&layouts, seed * 31 + 7);
            let inputs: HashMap<String, Value> = ft
                .inputs
                .iter()
                .map(|(n, t)| (n.clone(), g.value(&layouts, *t)))
                .collect();
            let run = |p: &Project| {
                let mut rt = Runtime::new(p, &NoAi);
                rt.engine = Engine::Vm;
                let f = rt.flow(0, &flow.name.name).expect("a flow");
                rt.run(0, f, inputs.clone())
            };
            let (a, b) = (run(&made), run(&read));
            let same = match (&a, &b) {
                (Ok(x), Ok(y)) => crate::typed::same_value(x, y),
                (Err(x), Err(y)) => x == y,
                _ => false,
            };
            assert!(same, "flow `{}`: {a:?} / {b:?}", flow.name.name);
            runs += 1;
        }
    }
    assert!(runs > 100);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Ways to break a kept program's entry (as `tests/cache.rs` breaks the
/// entries of `.prom-cache/`).
fn break_entry(path: &std::path::Path, good: &[u8], how: usize) {
    let mut b = good.to_vec();
    match how {
        0 => b.clear(),
        1 => b.truncate(b.len() / 2),
        2 => {
            let at = b.len() - 3;
            b[at] ^= 0x40;
        }
        3 => b = b"not an entry".to_vec(),
        // The version before (`prom-cache 4`).
        4 => b[11] = b'4',
        // Another key (another build of prom).
        5 => {
            let at = b
                .windows(KEY.len())
                .position(|w| w == KEY.as_bytes())
                .unwrap();
            b[at] = b'T';
        }
        _ => b.extend_from_slice(b"trailing"),
    }
    std::fs::write(path, b).unwrap();
}

#[test]
fn a_bad_entry_is_a_miss_and_is_written_again() {
    let dir = folder("bad");
    let src = source();
    let want = flows(&prepared(&src, &dir));
    let good = std::fs::read(entry(&dir)).unwrap();
    for how in 0..7 {
        break_entry(&entry(&dir), &good, how);
        let p = prepared(&src, &dir);
        assert!(!was_read(&p), "broken with {how}");
        assert_eq!(flows(&p), want, "broken with {how}");
        assert_eq!(
            std::fs::read(entry(&dir)).unwrap(),
            good,
            "written again after {how}"
        );
        assert!(was_read(&prepared(&src, &dir)));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The payload of the entry of the program of `src`.
fn payload(src: &str, dir: &std::path::Path) -> Vec<u8> {
    prepared(src, dir);
    crate::cache::read_entry(&entry(dir), &key(dir), KEPT_TEXT)
        .expect("written")
        .to_vec()
}

/// What [`keep`] reads of `bytes` for the project `p`: `None` when it is
/// not a program of it.
fn decode(p: &Project, bytes: &[u8]) -> Option<keep::Flows> {
    let rt = Runtime::new(p, &NoAi);
    let (types, closed, at) = keep::decode_types(p, bytes)?;
    let layouts = Layouts::with_closed(&types, &closed);
    keep::decode_flows(&rt, &types, &layouts, &bytes[at..])
}

#[test]
fn bytes_that_are_not_the_projects_program_are_not_read() {
    let dir = folder("bytes");
    let src = source();
    let good = payload(&src, &dir);
    let p = project(&src);
    assert!(decode(&p, &good).is_some());
    // Cut anywhere.
    for cut in (0..good.len()).step_by(good.len() / 97 + 1) {
        assert!(decode(&p, &good[..cut]).is_none(), "cut at {cut}");
    }
    // Another format.
    let mut other = good.clone();
    other[0] = other[0].wrapping_add(1);
    assert!(decode(&p, &other).is_none());
    // Bytes changed with a right checksum (as no entry written by prom
    // has): never a panic; what is read is verified.
    for at in (0..good.len()).step_by(good.len() / 211 + 1) {
        for bit in [0x01u8, 0x80] {
            let mut b = good.clone();
            b[at] ^= bit;
            let _ = decode(&p, &b);
        }
    }
    // Another project's program: here one flow more.
    let more = payload(
        &format!("flow first:\n    finish\n\n{src}"),
        &folder("bytes-more"),
    );
    assert!(decode(&p, &more).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// TIR that is not sound, written as prom writes a program, is not read:
/// the verifier runs again on what is read.
#[test]
fn a_program_that_is_not_sound_is_not_read() {
    let dir = folder("unsound");
    let src = source();
    let good = payload(&src, &dir);
    let p = project(&src);
    let (types, closed, at) = keep::decode_types(&p, &good).unwrap();
    let layouts = Layouts::with_closed(&types, &closed);
    let rt = Runtime::new(&p, &NoAi);
    let tamper = |change: &dyn Fn(&mut Tir, &Types)| {
        let mut f = keep::decode_flows(&rt, &types, &layouts, &good[at..]).unwrap();
        let k = f.tirs.iter().position(|t| t.name == "int_add").unwrap();
        change(&mut f.tirs[k], &types);
        let flows: Vec<(&Tir, bool)> = f
            .tirs
            .iter()
            .zip(&f.unsound)
            .map(|(t, &u)| (t, u))
            .collect();
        let bytes = keep::encode(&types, layouts.closed(), &flows, &f.sigs).unwrap();
        decode(&p, &bytes)
    };
    use crate::types::{Type, Types};
    assert!(tamper(&|_, _| {}).is_some(), "unchanged");
    // What it gives: a text, not an integer.
    assert!(
        tamper(&|t, ty| t.gives = ty.find(&Type::Text).unwrap()).is_none(),
        "gives"
    );
    // An input of another type.
    assert!(
        tamper(&|t, ty| t.regs[0].ty = ty.find(&Type::Text).unwrap()).is_none(),
        "an input"
    );
    // A register outside the frame.
    assert!(tamper(&|t, _| t.frame = 0).is_none(), "the frame");
    // A drop missing: the counts do not balance.
    assert!(
        tamper(&|t, _| {
            for b in &mut t.blocks {
                b.code.push(Inst::Drop { src: t.inputs[0] });
                b.unwind.push(0);
            }
        })
        .is_none(),
        "counts"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Types that read well with flows that are not sound: values made typed
/// ahead with the kept types are let go, and the program is made again of
/// the checker's types, with layouts of its own.
#[test]
fn values_made_ahead_of_flows_that_are_not_sound_are_let_go() {
    let dir = folder("ahead");
    let src = source();
    let good = payload(&src, &dir);
    let p = project(&src);
    let (types, closed, at) = keep::decode_types(&p, &good).unwrap();
    let layouts = Layouts::with_closed(&types, &closed);
    let rt = Runtime::new(&p, &NoAi);
    let mut f = keep::decode_flows(&rt, &types, &layouts, &good[at..]).unwrap();
    let k = f.tirs.iter().position(|t| t.name == "int_add").unwrap();
    f.tirs[k].frame = 0;
    let flows: Vec<(&Tir, bool)> = f
        .tirs
        .iter()
        .zip(&f.unsound)
        .map(|(t, &u)| (t, u))
        .collect();
    let bytes = keep::encode(&types, layouts.closed(), &flows, &f.sigs).unwrap();
    crate::cache::write_entry(&entry(&dir), &key(&dir), KEPT_TEXT, &bytes);
    crate::cache::store::flush();

    let p = project(&src);
    p.shapes.keep_program_in(dir.to_path_buf(), key(&dir));
    let mut rt = Runtime::new(&p, &NoAi);
    rt.engine = Engine::Vm;
    let point = Value::record(
        [("x", Value::Int(1)), ("y", Value::Int(2))]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    );
    rt.adopt_ahead(0, "point", &[point.clone(), point.clone()]);
    let prog = rt.typed_program();
    assert!(!prog.kept);
    assert!(!std::ptr::eq(&*prog.layouts, &**rt.typed_layouts()));
    let f = rt.flow(0, "int_add").unwrap();
    let got = rt.run(
        0,
        f,
        [("a", 2), ("b", 3)]
            .into_iter()
            .map(|(k, v)| (k.to_string(), Value::Int(v)))
            .collect(),
    );
    assert!(matches!(got, Ok(Value::Int(5))), "{got:?}");
    // Written again, sound.
    rt.prepare();
    assert!(was_read(&prepared(&src, &dir)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Values given typed to a run (`GivenTyped`, spec/typed.md §6.11) are seen
/// by the flow as the same values given as `Value`s: written into the
/// input made typed on the typed engines, made `Value`s on the dynamic
/// ones and when they were loaded with other layouts than the program's;
/// given in place of a field that is there, the run fails rather than
/// lose either.
#[test]
fn values_given_typed_are_the_values_given() {
    const GIVEN: &str = "point has:
    x: integer
    y: integer

item has:
    name: text
    at: point, optional

flow total items as list of item, gives integer:
    set n to 0
    for each i in items:
        if i.at is not missing:
            set n to n + i.at.x * 10 + i.at.y
    finish with n
";
    let rec = |fields: &[(&str, Value)]| {
        Value::record(
            fields
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        )
    };
    let point = |x, y| rec(&[("x", Value::Int(x)), ("y", Value::Int(y))]);
    let name = |n: &str| ("name", Value::text(n));
    let items = Value::list(vec![
        rec(&[name("a")]),
        rec(&[name("b")]),
        rec(&[name("c"), ("at", point(3, 4))]),
    ]);
    let p = project(GIVEN);
    for (engine, own) in [
        (Engine::Vm, false),
        (Engine::Native, false),
        (Engine::Vm, true),
    ] {
        let mut rt = Runtime::new(&p, &NoAi);
        rt.engine = engine;
        let (t, layouts) = rt.typed_record(0, "point").unwrap();
        // Loaded with the program's layouts, or with layouts of their own
        // (of the same types: the image loads, the run converts).
        let layouts = match own {
            false => layouts.clone(),
            true => Arc::new(Layouts::new(rt.program_types())),
        };
        let fp = crate::typed::image::fingerprint(&layouts, t);
        let load = |v: &Value| {
            let bytes = crate::typed::image::encode_value(&layouts, t, fp, v).unwrap();
            crate::typed::image::load(&layouts, t, fp, &bytes).unwrap()
        };
        let f = rt.flow(0, "total").unwrap();
        let mut run = |at: usize| {
            rt.give_typed(GivenTyped {
                input: "items",
                field: "at",
                layouts: layouts.clone(),
                items: vec![(at, load(&point(1, 2)))],
            });
            rt.run(0, f, [("items".to_string(), items.clone())].into())
        };
        let got = run(1);
        assert!(
            matches!(got, Ok(Value::Int(46))),
            "{engine:?} {own}: {got:?}"
        );
        if engine == Engine::Vm && !own {
            let got = run(2);
            assert!(
                matches!(&got, Err(Halt::Error(e)) if e.contains("do not fit")),
                "{got:?}"
            );
        }
    }
}

/// What a run gives in a field taken typed (`Runtime::take_typed`) is the
/// list the `Value` would hold, item for item, and the `Value` holds the
/// empty list instead.
#[test]
fn what_is_taken_typed_is_what_the_run_gives() {
    const TAKEN: &str = "point has:
    x: integer
    y: integer

both has:
    n: integer
    points: list of point

flow points_of n as integer, gives both:
    set ps to []
    for each i in [1, 2, 3]:
        add { x: i, y: i * 2 } to ps
    finish with both:
        n: n
        points: ps
";
    let p = project(TAKEN);
    let point = |x: i64| {
        Value::record(
            [("x", Value::Int(x)), ("y", Value::Int(2 * x))]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )
    };
    let want: Vec<Value> = (1..=3).map(point).collect();
    for engine in [Engine::Vm, Engine::Native] {
        let mut rt = Runtime::new(&p, &NoAi);
        rt.engine = engine;
        let f = rt.flow(0, "points_of").unwrap();
        rt.take_typed("points");
        let got = rt
            .run(0, f, [("n".to_string(), Value::Int(3))].into())
            .unwrap();
        let Value::Record(r) = &got else {
            panic!("{got:?}")
        };
        let given = r.get("points").cloned();
        let t = rt.taken_typed().expect("taken typed");
        assert_eq!(given, Some(Value::list(vec![])), "{engine:?}");
        let taken: Vec<Value> = (0..3)
            // SAFETY: values of `t.ty` made with `t.layouts`.
            .map(|i| unsafe { t.layouts.to_dyn(t.ty, t.get(i).unwrap()) })
            .collect();
        assert!(t.get(3).is_none());
        assert_eq!(taken, want, "{engine:?}");
        assert_eq!(r.get("n"), Some(&Value::Int(3)));
    }
}

/// The fingerprint of a flow's code as it was made before (PROM-69): of
/// the `Debug` text of what the code generator reads.
#[cfg(prom_native)]
fn fingerprint_of_text(prog: &Program, k: usize) -> u128 {
    use std::fmt::Write;
    let fl = &prog.flows[k];
    let t = &fl.tir;
    let mut h = tnative::Fp::new("typed-native flow");
    let slots: Vec<(u32, u32, u32)> = fl.slots.iter().map(|s| (s.at, s.size, s.ty.0)).collect();
    let _ = write!(
        h,
        "{slots:?}\n{:?} {} {} {}\n",
        t.inputs, t.gives.0, t.frame, t.max_repeat
    );
    for b in &t.blocks {
        let _ = write!(h, "{:?}\n{:?}\n{:?}\n", b.code, b.end, b.unwind);
    }
    let _ = write!(
        h,
        "{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n",
        t.consts,
        t.lists,
        t.records,
        t.switches,
        t.unwinds,
        fl.zero()
    );
    for (c, &callee) in t.calls.iter().zip(fl.callees.iter()) {
        let g = &prog.flows[callee as usize];
        let ins: Vec<(u32, u32)> = g
            .tir
            .inputs
            .iter()
            .map(|&r| (g.slots[r as usize].at, g.slots[r as usize].size))
            .collect();
        let _ = writeln!(h, "{:?} {ins:?}", c.args);
    }
    h.finish()
}

/// Two flows have the same fingerprint (fed by `Hash`) exactly when they
/// had the same fingerprint of their `Debug` text: the fingerprint tells
/// apart what it told apart, among the flows of the selfhost programs and
/// of the typed engine's tests, flows changed in one thing each included.
#[cfg(prom_native)]
#[test]
fn fingerprints_tell_flows_apart_as_their_text_did() {
    let own = project(&source());
    for p in [crate::selfhost::whole(), &own] {
        let rt = Runtime::new(p, &NoAi);
        let prog = rt.typed_program();
        let mut seen: HashMap<u128, u128> = HashMap::new();
        let mut text_seen: HashMap<u128, u128> = HashMap::new();
        let check = |seen: &mut HashMap<u128, u128>,
                     text_seen: &mut HashMap<u128, u128>,
                     prog: &Program,
                     k: usize,
                     what: &str| {
            let (fp, text) = (tnative::fingerprint(prog, k), fingerprint_of_text(prog, k));
            assert_eq!(*seen.entry(fp).or_insert(text), text, "{what}");
            assert_eq!(*text_seen.entry(text).or_insert(fp), fp, "{what}");
        };
        for k in 0..prog.flows.len() {
            check(&mut seen, &mut text_seen, prog, k, &prog.flows[k].tir.name);
        }
        // Each flow changed in one thing at a time: a fingerprint of its
        // own each time.
        let mut changed = rt.make_program();
        let before = seen.len();
        let n = changed.flows.len();
        for k in 0..n {
            let name = changed.flows[k].tir.name.clone();
            if let Some(s) = changed.flows[k].slots.first_mut() {
                s.at += 8;
                check(
                    &mut seen,
                    &mut text_seen,
                    &changed,
                    k,
                    &format!("{name}, a slot moved"),
                );
                changed.flows[k].slots[0].at -= 8;
            }
            changed.flows[k].tir.frame += 8;
            check(
                &mut seen,
                &mut text_seen,
                &changed,
                k,
                &format!("{name}, its frame"),
            );
            changed.flows[k].tir.frame -= 8;
            let z: Vec<(u32, u32)> = changed.flows[k]
                .zero()
                .iter()
                .copied()
                .chain([(0, 1)])
                .collect();
            let zero = std::mem::replace(
                &mut changed.flows[k].zero,
                std::sync::OnceLock::from(Box::from(z)),
            );
            check(
                &mut seen,
                &mut text_seen,
                &changed,
                k,
                &format!("{name}, its zeroing"),
            );
            changed.flows[k].zero = zero;
            if let Some(c) = changed.flows[k].tir.consts.first_mut() {
                let was = std::mem::replace(c, crate::runtime::tir::Konst::Int(-7));
                check(
                    &mut seen,
                    &mut text_seen,
                    &changed,
                    k,
                    &format!("{name}, a constant"),
                );
                changed.flows[k].tir.consts[0] = was;
            }
        }
        assert!(
            seen.len() > before,
            "the changes made fingerprints of their own"
        );
    }
}

/// A pack (the code of a whole program in one entry) is read back as it
/// was written; cut anywhere, or of another version, it is not read, and
/// a byte changed anywhere never makes it panic; it is the code of a
/// program only when the program's fingerprint and each flow compiled,
/// its fingerprint and level, are those it was written for.
#[cfg(prom_native)]
#[test]
fn a_pack_is_read_whole_and_only_for_its_program() {
    use tnative::{
        FlowCode, compiled_flows, decode_pack, encode_pack, pack_is_for, program_fingerprint,
    };
    let p = project(&source());
    let rt = Runtime::new(&p, &NoAi);
    let prog = rt.typed_program();
    let isa = tnative::host_isa(false).unwrap();
    let fps: FlowCode = (0..prog.flows.len())
        .map(|k| {
            let f = &prog.flows[k];
            tnative::compiles(f).then(|| (tnative::fingerprint(prog, k), tnative::at_speed(f)))
        })
        .collect();
    assert!(fps.iter().flatten().count() > 3);
    let code: Vec<Option<tnative::Machine>> = (0..prog.flows.len())
        .map(|k| {
            fps[k].map(|_| {
                let mut cx = cranelift_codegen::Context::new();
                let mut fctx = cranelift_frontend::FunctionBuilderContext::new();
                tnative::generate(&*isa, prog, k, &mut cx, &mut fctx).unwrap()
            })
        })
        .collect();
    let program = program_fingerprint(&fps);
    let refs: Vec<Option<&tnative::Machine>> = code.iter().map(Option::as_ref).collect();
    let bytes = encode_pack(0, program, &fps, &refs);
    let pack = decode_pack(&bytes).expect("read back");
    assert_eq!(pack.program, program);
    let flows: Vec<(usize, u128, bool)> = pack
        .flows
        .iter()
        .map(|&(k, fp, speed, _)| (k, fp, speed))
        .collect();
    assert_eq!(flows, compiled_flows(&fps));
    for (k, _, _, m) in &pack.flows {
        let want = code[*k].as_ref().unwrap();
        assert_eq!(
            (m.align, m.entry, &m.bytes),
            (want.align, want.entry, &want.bytes)
        );
    }
    assert!(pack_is_for(pack.program, &flows, program, &fps));
    // Another program: its fingerprint, a flow's fingerprint or level, a
    // flow compiled or not.
    assert!(!pack_is_for(pack.program, &flows, program ^ 1, &fps));
    let first = fps.iter().position(Option::is_some).unwrap();
    let mut other = fps.clone();
    other[first] = other[first].map(|(fp, speed)| (fp ^ 1, speed));
    assert!(!pack_is_for(
        pack.program,
        &flows,
        program_fingerprint(&other),
        &other
    ));
    assert!(!pack_is_for(pack.program, &flows, program, &other));
    let mut other = fps.clone();
    other[first] = other[first].map(|(fp, speed)| (fp, !speed));
    assert!(!pack_is_for(pack.program, &flows, program, &other));
    let mut other = fps.clone();
    other[first] = None;
    assert!(!pack_is_for(pack.program, &flows, program, &other));
    assert_ne!(program_fingerprint(&other), program);
    // Cut anywhere, lengthened, of another version: not read.
    for cut in 0..bytes.len() {
        assert!(decode_pack(&bytes[..cut]).is_none(), "cut at {cut}");
    }
    let mut longer = bytes.clone();
    longer.push(0);
    assert!(decode_pack(&longer).is_none());
    for v in [1, 3] {
        let mut version = bytes.clone();
        version[0] = v;
        assert!(decode_pack(&version).is_none());
    }
    // Its binding is read back as written.
    let bound = encode_pack(0x1234_5679, program, &fps, &refs);
    assert_eq!(decode_pack(&bound).map(|p| p.bound), Some(0x1234_5679));
    assert_eq!(pack.bound, 0);
    // A byte changed anywhere: read or not, never a panic.
    for at in 0..bytes.len() {
        for x in [0x01, 0x80, 0xff] {
            let mut b = bytes.clone();
            b[at] ^= x;
            let _ = decode_pack(&b);
        }
    }
}

/// The frames' zeroing worked out with sets of bits is the one worked out
/// a register at a time, for every flow of the selfhost programs and of
/// the typed engine's tests.
#[test]
fn zeroing_is_the_same_as_before() {
    let own = project(&source());
    for p in [crate::selfhost::whole(), &own] {
        let rt = Runtime::new(p, &NoAi);
        let prog = rt.typed_program();
        for f in &prog.flows {
            assert_eq!(
                ops::zeroed(&f.tir, &f.slots),
                ops::zeroed_before(&f.tir, &f.slots),
                "{}",
                f.tir.name
            );
        }
    }
}

/// The project of `src`, keeping its typed program in `dir`, with the
/// program read there since before the project was made, its flows read
/// and verified meanwhile (`KeptAhead`, as `crate::selfhost` reads the
/// selfhost programs', spec/typed.md §6.49).
fn read_ahead(src: &str, dir: &std::path::Path) -> Project {
    let ahead = KeptAhead::start(dir.to_path_buf(), key(dir)).expect("a thread");
    let p = project(src);
    p.shapes.keep_program_in(dir.to_path_buf(), key(dir));
    p.shapes.read_program_ahead(ahead);
    p
}

/// A program read ahead, its flows read and verified before the project is
/// there, is the program made, flow for flow; what needs the project (the
/// shapes of the inputs, how each flow runs, the record types closed) is
/// the same as when it is read with the project.
#[test]
fn a_program_read_ahead_is_the_program_made() {
    let dir = folder("ahead-same");
    let src = source();
    let made = prepared(&src, &dir);
    let want = flows(&made);
    let p = read_ahead(&src, &dir);
    assert!(was_read(&p));
    assert_eq!(flows(&p), want);
    // Read ahead for another key: not used, read here.
    let ahead = KeptAhead::start(dir.to_path_buf(), "another key".into()).unwrap();
    let p = project(&src);
    p.shapes.keep_program_in(dir.to_path_buf(), key(&dir));
    p.shapes.read_program_ahead(ahead);
    assert!(was_read(&p));
    assert_eq!(flows(&p), want);
    // Read ahead for another project (one flow more): its flows are not
    // the project's, and the program is made again.
    let other = format!("flow first:\n    finish\n\n{src}");
    let p = read_ahead(&other, &dir);
    assert!(!was_read(&p));
    let _ = std::fs::remove_dir_all(&dir);
}

/// An entry missing, cut, changed, of another format or another key, read
/// ahead, is a miss: the program is made again, the same, and written
/// again.
#[test]
fn a_bad_entry_read_ahead_is_a_miss() {
    let dir = folder("ahead-bad");
    let src = source();
    let want = flows(&prepared(&src, &dir));
    let good = std::fs::read(entry(&dir)).unwrap();
    for how in 0..7 {
        break_entry(&entry(&dir), &good, how);
        let p = read_ahead(&src, &dir);
        assert!(!was_read(&p), "broken with {how}");
        assert_eq!(flows(&p), want, "broken with {how}");
        let mut rt = Runtime::new(&p, &NoAi);
        rt.engine = Engine::Vm;
        rt.prepare();
        crate::cache::store::flush();
        assert_eq!(std::fs::read(entry(&dir)).unwrap(), good, "after {how}");
        assert!(was_read(&read_ahead(&src, &dir)), "read after {how}");
    }
    std::fs::remove_file(entry(&dir)).unwrap();
    assert!(!was_read(&read_ahead(&src, &dir)), "none");
    let _ = std::fs::remove_dir_all(&dir);
}

/// TIR that is not sound, in an entry whole, read ahead: the verifier,
/// run before the project is there, refuses it, and the program is made
/// again.
#[test]
fn a_program_read_ahead_that_is_not_sound_is_not_read() {
    let dir = folder("ahead-unsound");
    let src = source();
    let good = payload(&src, &dir);
    let want = flows(&prepared(&src, &dir));
    let p = project(&src);
    let (types, closed, at) = keep::decode_types(&p, &good).unwrap();
    let layouts = Layouts::with_closed(&types, &closed);
    let rt = Runtime::new(&p, &NoAi);
    let mut f = keep::decode_flows(&rt, &types, &layouts, &good[at..]).unwrap();
    let k = f.tirs.iter().position(|t| t.name == "int_add").unwrap();
    let input = f.tirs[k].inputs[0];
    for b in &mut f.tirs[k].blocks {
        b.code.push(Inst::Drop { src: input });
        b.unwind.push(0);
    }
    let tirs: Vec<(&Tir, bool)> = f
        .tirs
        .iter()
        .zip(&f.unsound)
        .map(|(t, &u)| (t, u))
        .collect();
    let bytes = keep::encode(&types, layouts.closed(), &tirs, &f.sigs).unwrap();
    crate::cache::write_entry(&entry(&dir), &key(&dir), KEPT_TEXT, &bytes);
    crate::cache::store::flush();
    let p = read_ahead(&src, &dir);
    assert!(!was_read(&p));
    assert_eq!(flows(&p), want);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The project of [`source`] running on its program as `build.rs` links
/// the selfhost programs' into prom (spec/typed.md §6.50): written by
/// `linked::write` from the program made, read back by `linked::read`;
/// the flows that do not run typed run in the project made whole.
fn linked(src: &str) -> Project {
    fn whole() -> &'static Project {
        static WHOLE: std::sync::OnceLock<Project> = std::sync::OnceLock::new();
        WHOLE.get_or_init(|| project(&source()))
    }
    let made = project(src);
    let bytes = {
        let rt = Runtime::new(&made, &NoAi);
        let prog = rt.typed_program();
        // What machine code runs through the kernel kept apart, as when
        // its code is linked too (spec/typed.md §6.52).
        #[cfg(prom_native)]
        let kernel = super::tnative::linked::kernel_of(prog);
        #[cfg(not(prom_native))]
        let kernel = vec![];
        linked::write(&rt, prog, &kernel, false, &[prog.flows.len()]).expect("a program to link")
    };
    let p = project(src);
    let bytes: &'static [u8] = Box::leak(bytes.into_boxed_slice());
    p.shapes
        .link(crate::runtime::Linked::new(bytes, &[], None, whole));
    p
}

/// A flow's registers are read where they are in the bytes when those are
/// at a multiple of 4, copied otherwise, the same either way; registers
/// of a type the layouts do not have, or of another size, are not read
/// (spec/typed.md §6.53).
#[test]
fn registers_are_read_where_they_are() {
    let made = project(&source());
    let rt = Runtime::new(&made, &NoAi);
    let prog = rt.typed_program();
    let mut seen = 0;
    for fl in prog.flows.iter().filter(|f| !f.slots.is_empty()) {
        let want = format!("{:?}", &*fl.slots);
        for at in 0..8 {
            let bytes = linked::slot_bytes(&fl.slots, at);
            // Put `at` bytes from a multiple of 8, as written, and one byte
            // further, where the registers are not at a multiple of 4.
            for shift in [0, 1] {
                let mut room = vec![0u64; (at + shift + bytes.len()).div_ceil(8)];
                // SAFETY: the bytes of `room`, which is as long.
                let all = unsafe {
                    std::slice::from_raw_parts_mut(room.as_mut_ptr().cast::<u8>(), room.len() * 8)
                };
                all[at + shift..at + shift + bytes.len()].copy_from_slice(&bytes);
                let all: &'static [u8] = Box::leak(Vec::from(&*all).into_boxed_slice());
                // The copy keeps the offsets from a multiple of 8 only when
                // the allocator gives 8 bytes at least: read where it is.
                let part = &all[at + shift..at + shift + bytes.len()];
                let got = linked::read_slots(part, &prog.layouts).expect("registers");
                assert_eq!(format!("{:?}", &*got), want, "{}", fl.tir.name);
                let in_place = matches!(got, linked::Slots::InBinary(_));
                let aligned = (part.as_ptr().addr() + 1 + bytes[0] as usize).is_multiple_of(4);
                assert_eq!(in_place, aligned && cfg!(target_endian = "little"));
            }
        }
        // A type the layouts do not have, then a size its layout does not.
        let mut bad = linked::slot_bytes(&fl.slots, 0);
        let first = 1 + bad[0] as usize;
        let ty = (prog.layouts.len() as u32).to_le_bytes();
        bad[first + 8..first + 12].copy_from_slice(&ty);
        let bad: &'static [u8] = Box::leak(bad.into_boxed_slice());
        assert!(linked::read_slots(bad, &prog.layouts).is_none());
        let mut bad = linked::slot_bytes(&fl.slots, 0);
        bad[first + 4] ^= 1;
        let bad: &'static [u8] = Box::leak(bad.into_boxed_slice());
        assert!(linked::read_slots(bad, &prog.layouts).is_none());
        seen += 1;
    }
    assert!(seen > 0);
}

#[test]
fn a_linked_program_is_the_program_made() {
    let src = source();
    let (made, read) = (project(&src), linked(&src));
    assert!(Runtime::new(&read, &NoAi).typed_program().linked.is_some());
    same_flows(&flows_without_shapes(&made), &flows_without_shapes(&read));
    let schemas = |p: &Project| {
        let rt = Runtime::new(p, &NoAi);
        let prog = rt.typed_program();
        (prog.layouts.len(), format!("{:?}", prog.schemas))
    };
    assert_eq!(schemas(&made), schemas(&read));
    // Its layouts are read as they were made, with their record types and
    // the fingerprints of their layouts; its type table is read only when
    // asked for, and is the one made (spec/typed.md §6.51).
    let (rm, rr) = (Runtime::new(&made, &NoAi), Runtime::new(&read, &NoAi));
    let (pm, pr) = (rm.typed_program(), rr.typed_program());
    assert_eq!(pm.layouts.closed(), pr.layouts.closed());
    for t in 0..pm.layouts.len() as u32 {
        let t = TypeId(t);
        assert_eq!(
            format!("{:?}", pm.layouts.get(t)),
            format!("{:?}", pr.layouts.get(t)),
            "type {t:?}"
        );
    }
    // What machine code needs of each flow's TIR is kept apart as the TIR
    // has it, the instructions it runs through the kernel at their places
    // (spec/typed.md §6.52).
    let mut kernel = 0;
    for (a, b) in pm.flows.iter().zip(&pr.flows) {
        let t = &*a.tir;
        assert_eq!(
            format!("{:?}", &*a.slots),
            format!("{:?}", &*b.slots),
            "{}",
            t.name
        );
        let apart = b.apart().expect("kept apart");
        let name = &t.name;
        assert_eq!(
            format!("{:?}", b.texts()),
            format!("{:?}", t.texts),
            "{name}"
        );
        assert_eq!(
            format!("{:?}", b.lists()),
            format!("{:?}", t.lists),
            "{name}"
        );
        for (u, parts) in t.unwinds.iter().enumerate() {
            assert_eq!(b.unwind(u as u32), &parts[..], "{name}");
        }
        assert_eq!(
            format!("{:?}", b.switches()),
            format!("{:?}", t.switches),
            "{name}"
        );
        assert_eq!(b.inputs(), &t.inputs[..], "{name}");
        for (k, &r) in t.inputs.iter().enumerate() {
            assert_eq!(b.input_own(k), t.regs[r as usize].own, "{name}");
        }
        assert_eq!(b.gives(), t.gives, "{name}");
        assert_eq!(b.bridge_flow(), t.bridge.flow, "{name}");
        let bridge =
            |i: &[(String, TypeId, Option<crate::value::Schema>)]| -> Vec<(String, TypeId)> {
                i.iter().map(|(n, t, _)| (n.clone(), *t)).collect()
            };
        assert_eq!(
            bridge(b.bridge_inputs()),
            bridge(&t.bridge.inputs),
            "{name}"
        );
        assert_eq!(b.zero(), a.zero(), "{name}");
        let insts: Vec<&Inst> = t.blocks.iter().flat_map(|b| b.code.iter()).collect();
        for (at, i) in apart.kernel.iter() {
            assert_eq!(
                format!("{i:?}"),
                format!("{:?}", insts[*at as usize]),
                "{name}"
            );
            assert_eq!(
                b.kernel_inst(*at).map(|i| format!("{i:?}")),
                Some(format!("{i:?}"))
            );
            kernel += 1;
        }
    }
    // The source has instructions machine code runs through the kernel.
    #[cfg(prom_native)]
    assert!(kernel > 0);
    #[cfg(not(prom_native))]
    let _ = kernel;
    let types = pm.types(&rm);
    let mut records = 0;
    for t in 0..types.len() as u32 {
        let t = TypeId(t);
        if let crate::types::Type::Record { module, decl } = *types.get(t) {
            let name = match &made.modules[module].decls().decls[decl] {
                Decl::Record(r) => r.name.clone(),
                _ => unreachable!("a record declared"),
            };
            let (got, _) = rr.typed_record(module, &name).expect("the record");
            assert_eq!(got, t, "{name}");
            assert_eq!(
                rr.record_fingerprint(t),
                crate::typed::image::fingerprint(&pm.layouts, t),
                "{name}"
            );
            records += 1;
        }
    }
    assert!(records > 3);
    let table = |types: &crate::types::Types| -> Vec<String> {
        (0..types.len() as u32)
            .map(TypeId)
            .map(|t| format!("{:?}", (types.get(t), types.fields(t), types.variant(t))))
            .collect()
    };
    assert_eq!(table(types), table(pr.types(&rr)));
    // And it runs as the one made, on `vm` and `native`, on values made
    // from the inputs' types.
    let rt = Runtime::new(&made, &NoAi);
    let types = rt.checked_types();
    let layouts = crate::typed::Layouts::new(types);
    let mut runs = 0;
    // The checker's types of each flow, found by its tree.
    for flow in made.modules[0].ast.decls.iter().filter_map(|d| match d {
        crate::ast::Decl::Flow(f) => Some(f),
        _ => None,
    }) {
        let ft = types.flow(flow).expect("typed");
        for seed in 0..3u64 {
            let mut g = Gen::new(&layouts, seed * 31 + 7);
            let inputs: HashMap<String, Value> = ft
                .inputs
                .iter()
                .map(|(n, t)| (n.clone(), g.value(&layouts, *t)))
                .collect();
            for engine in [Engine::Vm, Engine::Native] {
                let run = |p: &Project| {
                    let mut rt = Runtime::new(p, &NoAi);
                    rt.engine = engine;
                    let f = rt.flow(0, &flow.name.name).expect("a flow");
                    rt.run(0, f, inputs.clone())
                };
                let (a, b) = (run(&made), run(&read));
                let same = match (&a, &b) {
                    (Ok(x), Ok(y)) => crate::typed::same_value(x, y),
                    (Err(x), Err(y)) => x == y,
                    _ => false,
                };
                assert!(
                    same,
                    "flow `{}` on {engine:?}: {a:?} / {b:?}",
                    flow.name.name
                );
                runs += 1;
            }
        }
    }
    assert!(runs > 100);
}

/// The selfhost programs' program linked into prom is the one the Rust
/// front end makes of their sources when prom runs, flow for flow (in the
/// order it is linked in), and the
/// project they run in has the declarations of the whole one.
#[test]
fn the_selfhost_programs_linked_into_prom_are_the_ones_made() {
    let sh = crate::selfhost::selfhost();
    if Runtime::new(sh.project, &NoAi).p.shapes.linked().is_none() {
        // Nothing linked for this target, or an engine that does not take
        // typed programs: nothing to compare.
        return;
    }
    let whole = crate::selfhost::whole();
    let decls = |p: &Project| -> Vec<Vec<String>> {
        p.modules
            .iter()
            .map(|m| {
                m.decls()
                    .decls
                    .iter()
                    .map(|d| match d {
                        Decl::Flow(f) => format!(
                            "flow {} {:?}",
                            f.name,
                            f.inputs.iter().map(|i| &i.name).collect::<Vec<_>>()
                        ),
                        Decl::Record(r) => format!("record {}", r.name),
                        Decl::Choice(c) => format!("choice {}", c.name),
                        _ => "other".to_string(),
                    })
                    .collect()
            })
            .collect()
    };
    assert_eq!(decls(sh.project), decls(whole));
    // In another order: the flows a check runs first, then the tools'
    // (spec/typed.md §6.70).
    let sorted = |p: &Project| {
        let mut flows = flows_without_shapes(p);
        flows.sort();
        flows
    };
    same_flows(&sorted(whole), &sorted(sh.project));
}

/// `want` and `got` are the same, flow for flow: else where the first
/// that differs does.
fn same_flows(want: &[String], got: &[String]) {
    assert_eq!(want.len(), got.len(), "as many flows");
    for (w, g) in want.iter().zip(got) {
        if w != g {
            let at = w
                .bytes()
                .zip(g.bytes())
                .position(|(a, b)| a != b)
                .unwrap_or(0);
            let from = at.saturating_sub(300);
            panic!(
                "a flow differs at {at}:\nwant …{}\ngot  …{}",
                &w[from..(at + 200).min(w.len())],
                &g[from..(at + 200).min(g.len())]
            );
        }
    }
}
