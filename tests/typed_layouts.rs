//! Layouts and conversions (spec/typed.md §3, §9 T3, PROM-54) on every type
//! of every program of the repository (`examples/`, `tests/fixtures/`,
//! `selfhost/`, `bench/`), with values made from the types
//! (`prom::typed::values`):
//!
//! - `ToDyn(FromDyn(v))` is `v`, down to whole or not, field order, fields
//!   left out or `missing`, extra fields, answers outside the list;
//!   `FromDyn(ToDyn(x))` is `x`; a copy is the same value; `is` on typed
//!   values is `==` on their `Value`s.
//! - `FromDyn` of an outside value (with the type's shape) accepts what
//!   today's check (`Schema::conform`) accepts, gives the value it gives,
//!   and refuses with its message.
//! - For each input of each flow, a value that `FromDyn` refuses is
//!   refused by the runtime too, when it starts the flow, with the same
//!   message.
//!
//! The unsafe core is tested under Miri by the unit tests of
//! `src/typed/tests.rs`.

use prom::diag::Severity;
use prom::project::{self, Project};
use prom::runtime::{Ai, Answer, AskRequest, Halt, Runtime};
use prom::typed::values::Gen;
use prom::typed::{Kind, Layouts, same_value, schema_of};
use prom::types::TypeId;
use prom::value::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

struct NoAi;

impl Ai for NoAi {
    fn ask(&self, req: &AskRequest) -> Result<Answer, Halt> {
        panic!("a flow given a wrong input asked the AI ({})", req.key.step)
    }
}

/// The projects (folders with a `prom.toml`) and `.prom` files under `dir`.
fn targets(dir: &Path, out: &mut Vec<PathBuf>) {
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
            targets(&path, out);
        } else if path.extension().is_some_and(|e| e == "prom") {
            out.push(path);
        }
    }
}

/// Every program of the repository that runs (no errors).
fn programs() -> Vec<(PathBuf, Project)> {
    let mut out = vec![];
    for dir in ["examples", "tests/fixtures", "selfhost", "bench"] {
        let mut found = vec![];
        targets(&root().join(dir), &mut found);
        for target in found {
            let (p, diags) = project::load(&target);
            let errors = diags.iter().any(|d| d.severity == Severity::Error)
                || prom::selfhost::problems_of(&p)
                    .iter()
                    .any(|d| d.severity == Severity::Error);
            if !errors {
                out.push((target, p));
            }
        }
    }
    assert!(out.len() > 30, "only {} programs", out.len());
    out
}

#[derive(Default, Debug)]
struct Counts {
    programs: usize,
    types: usize,
    values: usize,
    checked_ok: usize,
    checked_refused: usize,
    inputs_refused: usize,
    boxed: usize,
    in_place: usize,
    outside: usize,
}

#[test]
fn every_type_of_the_repository_round_trips() {
    let mut c = Counts::default();
    for (target, p) in programs() {
        let types = prom::selfhost::types_of_project(&p);
        let layouts = Layouts::new(&types);
        let rt = Runtime::new(&p, &NoAi);
        let mut g = Gen::new(&layouts, c.programs as u64 + 1);
        c.programs += 1;
        let at = target.display();
        for i in 0..types.len() {
            let ty = TypeId(i as u32);
            let show = types.show(ty, &p);
            c.types += 1;
            match &layouts.get(ty).kind {
                Kind::Record { boxed: true, .. } => c.boxed += 1,
                Kind::Record { boxed: false, .. } => c.in_place += 1,
                _ => {}
            }
            let mut last: Option<Value> = None;
            for _ in 0..40 {
                let v = g.value(&layouts, ty);
                c.values += 1;
                if has_outside(&v) {
                    c.outside += 1;
                }
                let x = layouts
                    .adopt(ty, &v)
                    .unwrap_or_else(|e| panic!("{at}: {show}: {e}: {v:?}"));
                let back = x.to_dyn();
                assert!(
                    same_value(&back, &v),
                    "{at}: {show}: {v:?} came back as {back:?}"
                );
                let y = layouts.adopt(ty, &back).expect("ToDyn has the type");
                assert!(x.same(&y), "{at}: {show}: {v:?}");
                let z = y.clone();
                drop(y);
                assert!(z.same(&x) && z.is(&x), "{at}: {show}: {v:?}");
                if let Some(w) = last.take() {
                    let tw = layouts.adopt(ty, &w).unwrap();
                    assert_eq!(tw.is(&x), w == v, "{at}: {show}: {w:?} is {v:?}");
                }
                last = Some(v);
            }
            // Outside values: today's check, then the value it gives.
            let Some(schema) = schema_of(&rt, &p, &types, ty) else {
                continue;
            };
            g.outside = false;
            for k in 0..30 {
                let v = if k % 3 == 0 {
                    g.value(&layouts, ty)
                } else {
                    g.bad(&layouts, ty)
                };
                match (layouts.from_dyn(ty, &v, Some(&schema)), schema.conform(&v)) {
                    (Ok(x), Ok(want)) => {
                        c.checked_ok += 1;
                        assert!(
                            same_value(&x.to_dyn(), &want),
                            "{at}: {show}: {v:?} gave {:?}, not {want:?}",
                            x.to_dyn()
                        );
                    }
                    (Err(e), Err(want)) => {
                        c.checked_refused += 1;
                        assert_eq!(e, want, "{at}: {show}: {v:?}");
                    }
                    (got, want) => panic!("{at}: {show}: {v:?}: {got:?} against {want:?}"),
                }
            }
            g.outside = true;
        }
    }
    eprintln!("{c:?}");
    assert!(c.boxed > 0 && c.in_place > 0 && c.outside > 0);
    assert!(c.checked_ok > 1000 && c.checked_refused > 1000, "{c:?}");
}

/// Whether `v` holds an answer that is none of its choice's options, as
/// far as can be told from the value (a `kind` or answer spelled oddly).
fn has_outside(v: &Value) -> bool {
    match v {
        Value::Choice(t) => t.is_empty() || t.as_str() == "something else",
        Value::List(items) => items.iter().any(has_outside),
        Value::Record(r) => r.values().any(has_outside),
        Value::Table(t) => t.values().any(has_outside),
        _ => false,
    }
}

/// A wrong input is refused by `FromDyn` exactly as the runtime refuses it
/// when it starts the flow (`vm_start`'s checks).
#[test]
fn wrong_inputs_are_refused_with_todays_message() {
    let mut c = Counts::default();
    for (target, p) in programs() {
        let types = prom::selfhost::types_of_project(&p);
        let layouts = Layouts::new(&types);
        let mut rt = Runtime::new(&p, &NoAi);
        let mut g = Gen::new(&layouts, 99 + c.programs as u64);
        g.outside = false;
        c.programs += 1;
        for (m, module) in p.modules.iter().enumerate() {
            for (d, decl) in module.ast.decls.iter().enumerate() {
                let prom::ast::Decl::Flow(f) = decl else {
                    continue;
                };
                // What a run is given: the flow's declaration.
                let prom::decls::Decl::Flow(sig) = &module.decls().decls[d] else {
                    unreachable!("a flow")
                };
                let Some(ft) = types.flow(f) else {
                    continue;
                };
                let inputs = ft.inputs.clone();
                let names: Vec<&str> = inputs.iter().map(|(n, _)| n.as_str()).collect();
                if (1..names.len()).any(|i| names[..i].contains(&names[i])) {
                    continue;
                }
                for (k, (input, ty)) in inputs.iter().enumerate() {
                    let schema = schema_of(&rt, &p, &types, *ty);
                    for _ in 0..3 {
                        let bad = g.bad(&layouts, *ty);
                        let Err(e) = layouts.from_dyn_input(input, *ty, &bad, schema.as_ref())
                        else {
                            continue;
                        };
                        // The other inputs right, the ones before first.
                        let mut given: HashMap<String, Value> = HashMap::new();
                        for (j, (n, t)) in inputs.iter().enumerate() {
                            if j != k {
                                given.insert(n.clone(), g.value(&layouts, *t));
                            }
                        }
                        let before_ok = inputs[..k].iter().all(|(n, t)| {
                            let s = schema_of(&rt, &p, &types, *t);
                            layouts.from_dyn(*t, &given[n], s.as_ref()).is_ok()
                        });
                        if !before_ok {
                            continue;
                        }
                        given.insert(input.clone(), bad.clone());
                        match rt.run(m, sig, given) {
                            Err(Halt::Error(got)) => assert_eq!(
                                got,
                                e,
                                "{}: flow `{}`, input `{input}`: {bad:?}",
                                target.display(),
                                f.name.name
                            ),
                            other => panic!(
                                "{}: flow `{}` ran with input `{input}` {bad:?}: {other:?}; FromDyn said {e}",
                                target.display(),
                                f.name.name
                            ),
                        }
                        c.inputs_refused += 1;
                    }
                }
            }
        }
    }
    eprintln!("{c:?}");
    assert!(c.inputs_refused > 300, "{c:?}");
}
