//! Ownership (spec/typed.md §4, PROM-56) on hand-written cases
//! (`tests/fixtures/typed/own.prom`): the TIR the pass makes is kept in
//! `own.dump`; each flow runs on the reference interpreter with every
//! block counted, and ends with none left and none freed twice; and the
//! verifier refuses TIR whose counts do not balance.

use super::reference::{Halt, Interp};
use super::*;
use crate::runtime::{Ai, Answer, AskRequest, Halt as RunHalt};
use crate::typed::track;
use std::collections::BTreeMap;
use std::path::PathBuf;

struct NoAi;

impl Ai for NoAi {
    fn ask(&self, _: &AskRequest) -> Result<Answer, RunHalt> {
        unreachable!("nothing is asked")
    }
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/typed/own.prom")
}

const FLOWS: &[&str] = &[
    "make_item",
    "pair",
    "partial",
    "tally",
    "early",
    "both",
    "with_once",
    "with_shared",
    "grow",
    "keep",
];

/// Runs `f` on the fixture's project: its runtime, its layouts, and the
/// TIR of its flows with ownership explicit (made while blocks are
/// counted, so the layouts' own blocks are known).
fn with_fixture(f: impl FnOnce(&Runtime, &Layouts, Vec<Tir>)) {
    let (p, diags) = crate::project::load(&fixture());
    assert!(
        diags
            .iter()
            .all(|d| d.severity != crate::diag::Severity::Error),
        "{diags:?}"
    );
    let rt = Runtime::new(&p, &NoAi);
    rt.checked_types();
    track::start();
    {
        let layouts = Layouts::new(rt.checked_types());
        let (tirs, _) = rt.tir_owned_all(&layouts);
        f(&rt, &layouts, tirs);
    }
    assert_eq!(track::live(), 0, "the layouts' blocks are freed with them");
    track::stop();
}

/// [`with_fixture`] for runs expected to go wrong: what they leave is
/// not checked, and is not freed.
#[cfg(debug_assertions)]
fn with_fixture_unchecked(f: impl FnOnce(&Runtime, &Layouts, Vec<Tir>)) {
    let (p, _) = crate::project::load(&fixture());
    let rt = Runtime::new(&p, &NoAi);
    rt.checked_types();
    track::start();
    let layouts = Layouts::new(rt.checked_types());
    let (tirs, _) = rt.tir_owned_all(&layouts);
    f(&rt, &layouts, tirs);
    track::stop();
    drop(layouts);
}

#[test]
fn ownership_dumps_are_the_ones_kept() {
    let (p, _) = crate::project::load(&fixture());
    let rt = Runtime::new(&p, &NoAi);
    let got = rt.tir_dump(FLOWS);
    let kept = fixture().with_file_name("own.dump");
    if std::env::var("PROM_UPDATE_SNAPSHOTS").is_ok_and(|v| v == "1") {
        std::fs::write(&kept, &got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&kept).unwrap_or_default();
    assert!(
        got == want,
        "the dumps changed; if that is meant, run again with PROM_UPDATE_SNAPSHOTS=1\n--- got\n{got}\n--- kept\n{want}"
    );
}

fn text(s: &str) -> Value {
    Value::text(s)
}

fn texts(l: &[&str]) -> Value {
    Value::list(l.iter().map(|s| text(s)).collect())
}

fn record(fields: &[(&str, Value)]) -> Value {
    Value::record(
        fields
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect::<BTreeMap<_, _>>(),
    )
}

fn item(name: &str, tags: &[&str]) -> Value {
    record(&[("name", text(name)), ("tags", texts(tags))])
}

fn big(a: &str, s: &str, d: &[&str]) -> Value {
    record(&[
        ("a", text(a)),
        ("b", text(s)),
        ("c", text(s)),
        ("d", texts(d)),
        ("e", texts(&[])),
    ])
}

/// Runs flow `name` on `args` with every block counted: what it gives (or
/// why it ended), with no block left made by the run. The inputs the flow
/// borrows are the caller's: checked unchanged after the run, then
/// dropped.
fn run(it: &Interp, name: &str, args: &[Value]) -> Result<Value, Halt> {
    run_flow(it, it.flow(name), args)
}

/// [`run`] of the flow numbered `f`.
fn run_flow(it: &Interp, f: usize, args: &[Value]) -> Result<Value, Halt> {
    let l = it.layouts;
    let tir = &it.tirs[f];
    let name = &tir.name;
    let before = track::live();
    let mut bufs: Vec<Vec<u64>> = vec![];
    for (k, v) in args.iter().enumerate() {
        let ty = tir.ty(tir.inputs[k]);
        let mut buf = vec![0u64; l.get(ty).size.div_ceil(8).max(1)];
        // SAFETY: zeroed room for a value of `ty`.
        unsafe { l.adopt_at(ty, v, buf.as_mut_ptr() as *mut u8) }.unwrap();
        bufs.push(buf);
    }
    let ptrs: Vec<*const u8> = bufs.iter().map(|b| b.as_ptr() as *const u8).collect();
    let kept: Vec<Value> = bufs
        .iter()
        .enumerate()
        // SAFETY: each holds a value of its input's type.
        .map(|(k, b)| unsafe { l.to_dyn(tir.ty(tir.inputs[k]), b.as_ptr() as *const u8) })
        .collect();
    let mut out = vec![0u64; l.get(tir.gives).size.div_ceil(8).max(1)];
    // SAFETY: each buffer holds a value of its input's type.
    let r = unsafe { it.call(f, &ptrs, out.as_mut_ptr() as *mut u8) };
    for (k, buf) in bufs.iter_mut().enumerate() {
        let reg = tir.inputs[k];
        if tir.regs[reg as usize].own == Own::Owned {
            continue;
        }
        let ty = tir.ty(reg);
        let p = buf.as_mut_ptr() as *mut u8;
        // SAFETY: the caller's value, lent to the flow.
        unsafe {
            assert!(
                crate::typed::same_value(&l.to_dyn(ty, p), &kept[k]),
                "flow `{name}` changed input {k}, which it borrows"
            );
            l.drop_value(ty, p);
        }
    }
    let r = r.map(|()| {
        let p = out.as_mut_ptr() as *mut u8;
        // SAFETY: what the flow gave.
        unsafe {
            let v = l.to_dyn(tir.gives, p);
            l.drop_value(tir.gives, p);
            v
        }
    });
    assert_eq!(
        track::live(),
        before,
        "flow `{name}` left {} blocks made (a leak)",
        track::live() as isize - before as isize
    );
    r
}

#[test]
fn hand_written_cases_run_without_leaks_or_double_frees() {
    with_fixture(|_, layouts, tirs| {
        let it = Interp::new(&tirs, layouts);
        let long = "a long name, kept in a shared string";
        assert_eq!(
            run(&it, "pair", &[text(long)]),
            Ok(Value::list(vec![
                item(long, &[long, "y"]),
                item("second", &[long, "y"])
            ]))
        );
        assert_eq!(run(&it, "partial", &[text("b")]), Ok(texts(&["a", "b!"])));
        let items = Value::list(vec![
            item("a", &["x"]),
            item("skip", &[]),
            item("b", &["x", "y"]),
        ]);
        assert_eq!(run(&it, "tally", &[items]), Ok(Value::Int(5)));
        let two = Value::list(vec![item("a", &[]), item("b", &[])]);
        assert_eq!(
            run(&it, "early", &[two.clone(), Value::Int(2)]),
            Ok(text("b"))
        );
        // A failure with the list held: its unwind drops it.
        assert!(matches!(
            run(&it, "early", &[two, Value::Int(7)]),
            Err(Halt::Fail(_))
        ));
        let five = Value::list((0..5).map(|k| item(&format!("n{k}"), &[])).collect());
        assert_eq!(
            run(&it, "early", &[five, Value::Int(1)]),
            Err(Halt::Stop("too many".into()))
        );
        assert_eq!(
            run(&it, "early", &[Value::list(vec![]), Value::Int(1)]),
            Ok(text("none"))
        );
        assert_eq!(run(&it, "both", &[texts(&["p", "q"])]), Ok(Value::Int(4)));
        assert_eq!(
            run(&it, "with_once", &[text("s")]),
            Ok(big("new", "s", &[]))
        );
        assert_eq!(
            run(&it, "with_shared", &[text(long)]),
            Ok(Value::list(vec![
                big(long, long, &[long]),
                big("new", long, &[long])
            ]))
        );
        assert_eq!(
            run(&it, "grow", &[texts(&["a"]), Value::Int(3)]),
            Ok(texts(&["a", "x", "x", "x"]))
        );
        assert_eq!(
            run(&it, "keep", &[texts(&["a", "b", "c"])]),
            Ok(texts(&["a", "b", "c"]))
        );
    });
}

/// The programs of the repository that run (no error from the checker).
fn programs() -> Vec<(PathBuf, crate::project::Project)> {
    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                if path.join("prom.toml").exists() {
                    out.push(path.clone());
                }
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "prom") {
                out.push(path);
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut out = vec![];
    for dir in ["examples", "tests/fixtures", "selfhost", "bench"] {
        let mut found = vec![];
        if root.join(dir).join("prom.toml").exists() {
            found.push(root.join(dir));
        }
        walk(&root.join(dir), &mut found);
        for target in found {
            let (p, diags) = crate::project::load(&target);
            let errors = diags
                .iter()
                .chain(crate::check::check(&p).diagnostics.iter())
                .any(|d| d.severity == crate::diag::Severity::Error);
            if !errors {
                out.push((target, p));
            }
        }
    }
    out
}

/// `v` with its integers made small: loops counted to them end soon.
fn tame(v: Value) -> Value {
    match v {
        Value::Int(n) if !(-50..=50).contains(&n) => Value::Int(n.rem_euclid(7)),
        Value::List(items) => Value::list(items.iter().cloned().map(tame).collect()),
        Value::Record(r) => Value::sorted_record(
            r.iter()
                .map(|(k, x)| (k.clone(), tame(x.clone())))
                .collect(),
        ),
        Value::Table(t) => {
            let mut e = crate::value::Entries::new();
            for (k, x) in t.iter() {
                e.insert(k.clone(), tame(x.clone()));
            }
            Value::table_of(e)
        }
        other => other,
    }
}

/// Every flow of the repository the reference interpreter runs, on
/// values made from its input types: no block is left, none freed twice
/// or used after it was freed, and the inputs a flow borrows are as they
/// were. Failures are fine (the values are made at random).
#[test]
fn the_flows_of_the_repository_run_without_leaks() {
    let (mut flows, mut runs, mut ended) = (0, 0, 0);
    for (target, p) in programs() {
        let rt = Runtime::new(&p, &NoAi);
        rt.checked_types();
        track::start();
        {
            let layouts = Layouts::new(rt.checked_types());
            let (tirs, _) = rt.tir_owned_all(&layouts);
            let it = Interp::new(&tirs, &layouts);
            let mut g = crate::typed::values::Gen::new(&layouts, 11);
            g.outside = false;
            for (f, tir) in tirs.iter().enumerate() {
                if !it.runs(f) {
                    continue;
                }
                flows += 1;
                for _ in 0..3 {
                    let args: Vec<Value> = tir
                        .inputs
                        .iter()
                        .map(|&r| tame(g.value(&layouts, tir.ty(r))))
                        .collect();
                    // Values `adopt` does not take (a choice with fields given
                    // as its answer: `from_dyn` makes such a record) are
                    // left out.
                    if tir
                        .inputs
                        .iter()
                        .zip(&args)
                        .any(|(&r, v)| layouts.adopt(tir.ty(r), v).is_err())
                    {
                        continue;
                    }
                    it.fuel.set(20_000);
                    runs += 1;
                    if run_flow(&it, f, &args).is_ok() {
                        ended += 1;
                    }
                }
            }
        }
        assert_eq!(track::live(), 0, "{}", target.display());
        track::stop();
    }
    eprintln!("{flows} flows run on the reference interpreter, {runs} runs, {ended} gave a value");
    assert!(flows > 500, "only {flows} flows run");
}

/// The first instruction of flow `name` that `pick` matches: its block
/// and place.
fn find(tirs: &[Tir], name: &str, pick: impl Fn(&Inst) -> bool) -> (usize, usize, usize) {
    let f = tirs.iter().position(|t| t.name == name).unwrap();
    for (b, block) in tirs[f].blocks.iter().enumerate() {
        if let Some(k) = block.code.iter().position(&pick) {
            return (f, b, k);
        }
    }
    panic!("no such instruction in `{name}`")
}

fn remove(tirs: &mut [Tir], (f, b, k): (usize, usize, usize)) {
    tirs[f].blocks[b].code.remove(k);
    tirs[f].blocks[b].unwind.remove(k);
}

fn insert(tirs: &mut [Tir], (f, b, k): (usize, usize, usize), i: Inst) {
    tirs[f].blocks[b].code.insert(k, i);
    tirs[f].blocks[b].unwind.insert(k, 0);
}

/// What the verifier says of flow `name` once `change` has changed the
/// fixture's TIR.
fn verdict(name: &str, change: impl Fn(&mut Vec<Tir>)) -> Result<(), String> {
    let (p, _) = crate::project::load(&fixture());
    let rt = Runtime::new(&p, &NoAi);
    let layouts = Layouts::new(rt.checked_types());
    let (mut tirs, _) = rt.tir_owned_all(&layouts);
    change(&mut tirs);
    let tir = tirs.iter().find(|t| t.name == name).unwrap();
    Verifier {
        tir,
        types: rt.checked_types(),
        layouts: &layouts,
    }
    .verify()
}

fn refused(name: &str, change: impl Fn(&mut Vec<Tir>), says: &str) {
    let e = verdict(name, change).expect_err("refused");
    assert!(e.contains(says), "{e}");
}

#[test]
fn the_verifier_accepts_what_the_pass_makes() {
    for f in FLOWS {
        verdict(f, |_| {}).unwrap();
    }
}

#[test]
fn the_verifier_refuses_a_leak() {
    // `early`: the list is not dropped before the flow finishes.
    refused(
        "early",
        |t| {
            let at = find(t, "early", |i| matches!(i, Inst::Index { .. }));
            remove(t, (at.0, at.1, at.2 + 2));
        },
        "a leak",
    );
    // Nor before it stops.
    refused(
        "early",
        |t| {
            let f = t.iter().position(|t| t.name == "early").unwrap();
            let b = t[f]
                .blocks
                .iter()
                .position(|b| matches!(b.end, Term::Stop { .. }))
                .unwrap();
            remove(t, (f, b, 0));
        },
        "a leak",
    );
}

#[test]
fn the_verifier_refuses_a_value_dropped_twice() {
    refused(
        "early",
        |t| {
            let at = find(t, "early", |i| matches!(i, Inst::Index { .. }));
            let Inst::Drop { src } = t[at.0].blocks[at.1].code[at.2 + 2] else {
                panic!("a drop")
            };
            insert(t, (at.0, at.1, at.2 + 2), Inst::Drop { src });
        },
        "after it was moved or dropped",
    );
}

#[test]
fn the_verifier_refuses_a_borrowed_value_dropped_or_given() {
    // `tally` borrows its list of items.
    refused(
        "tally",
        |t| {
            let f = t.iter().position(|t| t.name == "tally").unwrap();
            let r = t[f].inputs[0];
            insert(t, (f, 0, 0), Inst::Drop { src: r });
        },
        "which the flow borrows",
    );
    // `pair` gives its name to a record and to a call (run in place,
    // spec/typed.md §4.8): one copy is needed.
    refused(
        "pair",
        |t| {
            let at = find(t, "pair", |i| matches!(i, Inst::Dup { .. }));
            remove(t, at);
        },
        "moved or dropped",
    );
    // `both`'s second branch gives on what the flow holds.
    refused(
        "both",
        |t| {
            let at = find(t, "both", |i| matches!(i, Inst::Dup { .. }));
            remove(t, at);
        },
        "which the flow borrows",
    );
}

#[test]
fn the_verifier_refuses_a_read_after_a_move() {
    refused(
        "grow",
        |t| {
            let at = find(t, "grow", |i| matches!(i, Inst::Move { .. }));
            let Inst::Move { src, .. } = t[at.0].blocks[at.1].code[at.2] else {
                unreachable!()
            };
            let n = t[at.0].inputs[1];
            insert(t, (at.0, at.1, at.2 + 1), Inst::Len { dst: n, src });
        },
        "reads r0 after it was moved",
    );
}

#[test]
fn the_verifier_refuses_a_view_that_outlives_its_value() {
    // `early`: the item read from the list is copied before the list is
    // dropped; swapped, the copy is of a dropped value.
    refused(
        "early",
        |t| {
            let at = find(t, "early", |i| matches!(i, Inst::Index { .. }));
            let code = &mut t[at.0].blocks[at.1].code;
            code.swap(at.2 + 1, at.2 + 2);
        },
        "after it was moved or dropped",
    );
}

#[test]
fn the_verifier_refuses_paths_that_disagree() {
    // `keep`: the list made in the loop is not dropped, so the loop's
    // head is reached holding it and not.
    refused(
        "keep",
        |t| {
            let at = find(t, "keep", |i| matches!(i, Inst::List { .. }));
            remove(t, (at.0, at.1, at.2 + 1));
        },
        "on one path and",
    );
}

#[test]
fn the_verifier_refuses_a_wrong_unwind() {
    // `grow` may fail (an integer out of range) holding its list.
    refused(
        "grow",
        |t| {
            let at = find(t, "grow", |i| matches!(i, Inst::Int { .. }));
            t[at.0].blocks[at.1].unwind[at.2] = 0;
        },
        "may fail holding",
    );
}

/// The TIR of `tir` changed in one count at a time: each drop and each
/// copy taken out, each made twice, each move made a copy.
fn mutants(tir: &Tir) -> Vec<(String, Tir)> {
    let mut out = vec![];
    for (b, block) in tir.blocks.iter().enumerate() {
        for (k, i) in block.code.iter().enumerate() {
            let at = (0, b, k);
            let one = || vec![tir.clone()];
            match *i {
                Inst::Drop { .. } | Inst::DropField { .. } | Inst::Dup { .. } => {
                    let mut t = one();
                    remove(&mut t, at);
                    out.push((format!("{i:?} at {b}.{k} taken out"), t.remove(0)));
                    let mut t = one();
                    insert(&mut t, at, *i);
                    out.push((format!("{i:?} at {b}.{k} made twice"), t.remove(0)));
                }
                Inst::Move { dst, src } => {
                    let mut t = one();
                    t[0].blocks[b].code[k] = Inst::Copy { dst, src };
                    out.push((format!("{i:?} at {b}.{k} made a copy"), t.remove(0)));
                }
                _ => {}
            }
        }
    }
    out
}

/// The count balance refuses TIR changed in one count, on the fixture's
/// flows and the selfhost programs'. (When PROM-70 made it keep its states
/// in sets of bits, it gave the same verdict and message as the checker
/// before on each of these, 7,526 in a release build, all but one
/// refused.)
#[test]
fn the_count_balance_refuses_one_count_changed() {
    let mut checked = 0;
    let mut refused = 0;
    let mut each = |tirs: &[Tir], layouts: &Layouts, limit: usize| {
        for tir in tirs.iter().take(limit) {
            assert_eq!(
                balance::check(tir, layouts),
                Ok(()),
                "{} as the pass made it",
                tir.name
            );
            for (_, t) in mutants(tir) {
                checked += 1;
                refused += usize::from(balance::check(&t, layouts).is_err());
            }
        }
    };
    with_fixture(|_, layouts, tirs| each(&tirs, layouts, usize::MAX));
    // The selfhost programs with their flows' bodies (the project they
    // run in has only their declarations).
    let rt = Runtime::new(crate::selfhost::whole(), &NoAi);
    let layouts = Layouts::new(rt.checked_types());
    let (tirs, _) = rt.tir_owned_all(&layouts);
    let limit = if cfg!(debug_assertions) {
        40
    } else {
        usize::MAX
    };
    each(&tirs, &layouts, limit);
    assert!(
        refused * 100 >= checked * 99,
        "{refused} of {checked} refused"
    );
}

/// Blocks are counted only in debug builds (`typed::track`), so a release
/// build has no leak or second free to see.
#[test]
#[cfg(debug_assertions)]
fn the_interpreter_sees_leaks_and_double_frees() {
    // A drop taken out: the run ends with a block left.
    with_fixture_unchecked(|_, layouts, mut tirs| {
        let at = find(&tirs, "early", |i| matches!(i, Inst::Index { .. }));
        remove(&mut tirs, (at.0, at.1, at.2 + 2));
        let it = Interp::new(&tirs, layouts);
        let two = Value::list(vec![item("a", &[]), item("b", &[])]);
        let leak = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run(&it, "early", &[two, Value::Int(2)])
        }));
        let e = leak.expect_err("a leak is seen");
        let msg = e.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(msg.contains("a leak"), "{msg}");
    });
    // A drop made twice: the second is refused before memory is touched.
    with_fixture_unchecked(|_, layouts, mut tirs| {
        let at = find(&tirs, "early", |i| matches!(i, Inst::Index { .. }));
        let Inst::Drop { src } = tirs[at.0].blocks[at.1].code[at.2 + 2] else {
            panic!("a drop")
        };
        insert(&mut tirs, (at.0, at.1, at.2 + 2), Inst::Drop { src });
        let it = Interp::new(&tirs, layouts);
        let two = Value::list(vec![item("a", &[]), item("b", &[])]);
        let twice = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run(&it, "early", &[two, Value::Int(2)])
        }));
        let e = twice.expect_err("a double free is seen");
        let msg = e.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(msg.contains("freed"), "{msg}");
    });
}
