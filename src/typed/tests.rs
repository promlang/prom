//! Layouts and conversions on a table of types made by hand, small enough
//! to run under Miri (`cargo +nightly miri test --no-default-features
//! --lib typed::`): every `unsafe` of `mem` is reached from here.
//! `tests/typed_layouts.rs` runs the same properties on every type of
//! every program of the repository.

use super::layout::{IN_PLACE_BYTES, Kind, Niche, Ptr};
use super::values::Gen;
use super::*;
use crate::types::FieldType;
use crate::value::{FieldSchema, Text};

/// How many values each property tries per type.
fn rounds() -> usize {
    if cfg!(miri) { 6 } else { 300 }
}

struct Table {
    types: Types,
    ids: Vec<(&'static str, TypeId)>,
}

impl Table {
    fn id(&self, name: &str) -> TypeId {
        self.ids
            .iter()
            .find(|(n, _)| *n == name)
            .unwrap_or_else(|| panic!("no type {name}"))
            .1
    }
}

fn field(n: &str, t: TypeId) -> FieldType {
    (n.to_string(), t, false)
}

fn optional(types: &mut Types, n: &str, t: TypeId) -> FieldType {
    (n.to_string(), types.intern(Type::Optional(t)), true)
}

/// Types like the ones the programs of the repository have.
fn table() -> Table {
    let mut t = Types::default();
    let int = t.intern(Type::Integer);
    let num = t.intern(Type::Number);
    let yes = t.intern(Type::YesNo);
    let text = t.intern(Type::Text);
    let missing = t.intern(Type::Missing);
    let dyn_ = t.dyn_type();
    let choice = t.intern(Type::Choice {
        decl: None,
        options: ["billing", "bug", "needs reply"].map(String::from).into(),
    });
    // token: two texts and two integers, 64 bytes of fields: in place.
    let token = t.intern(Type::Record { module: 0, decl: 0 });
    t.set_fields(
        token,
        vec![
            field("kind", text),
            field("text", text),
            field("line", int),
            field("col", int),
        ],
    );
    // ticket: optional fields of every niche.
    let ticket = t.intern(Type::Record { module: 0, decl: 1 });
    let fields = vec![
        field("title", text),
        optional(&mut t, "due", text),
        optional(&mut t, "count", int),
        optional(&mut t, "price", num),
        optional(&mut t, "urgent", yes),
        optional(&mut t, "category", choice),
        field("n", num),
    ];
    t.set_fields(ticket, fields);
    // stmt holds itself in place (through an optional field): boxed.
    let stmt = t.intern(Type::Record { module: 0, decl: 2 });
    let stmts = t.intern(Type::List(stmt));
    let fields = vec![
        field("kind", text),
        field("body", stmts),
        optional(&mut t, "inner", stmt),
        optional(&mut t, "at", token),
    ];
    t.set_fields(stmt, fields);
    // big: more than eight words of fields: boxed.
    let big = t.intern(Type::Record { module: 0, decl: 3 });
    t.set_fields(
        big,
        vec![
            field("a", token),
            field("b", int),
            field("c", yes),
            field("d", dyn_),
        ],
    );
    // A choice with fields, recursive, with a field every option has.
    let expr = t.intern(Type::Choice {
        decl: Some((0, 4)),
        options: ["num", "add", "none"].map(String::from).into(),
    });
    let table_of = t.intern(Type::Table(expr, crate::types::Keys::Text));
    let opt_tag = optional(&mut t, "tag", text);
    t.set_variant(
        expr,
        vec![
            (
                "num".into(),
                vec![field("value", int), field("line", int), opt_tag.clone()].into(),
            ),
            (
                "add".into(),
                vec![
                    field("left", expr),
                    field("line", int),
                    field("right", expr),
                    opt_tag,
                    field("names", table_of),
                ]
                .into(),
            ),
            ("none".into(), vec![].into()),
        ],
    );
    // A choice with fields kept in place (spec/typed.md §6.25): no option
    // holds anything counted; a field two options have; an option without
    // fields; optional fields of each niche.
    let shape = t.intern(Type::Choice {
        decl: Some((0, 5)),
        options: ["circle", "rect", "dot"].map(String::from).into(),
    });
    let opt_num = optional(&mut t, "weight", num);
    let opt_yes = optional(&mut t, "filled", yes);
    t.set_variant(
        shape,
        vec![
            (
                "circle".into(),
                vec![field("r", int), field("z", int), opt_yes.clone()].into(),
            ),
            (
                "rect".into(),
                vec![
                    field("w", int),
                    field("z", int),
                    field("h", int),
                    opt_num,
                    opt_yes,
                ]
                .into(),
            ),
            ("dot".into(), vec![].into()),
        ],
    );
    // A record holding one in place, and an optional one.
    let opt_shape = t.intern(Type::Optional(shape));
    let placed = t.intern(Type::Record { module: 0, decl: 6 });
    let other = optional(&mut t, "other", shape);
    t.set_fields(
        placed,
        vec![field("at", shape), field("label", text), other],
    );
    // A structural record holding a record in place, and optional ones.
    let opt_token = t.intern(Type::Optional(token));
    let opt_int = t.intern(Type::Optional(int));
    let structural = t.intern(Type::Structural(
        vec![
            ("at".to_string(), token),
            ("maybe".to_string(), opt_token),
            ("n".to_string(), opt_int),
            ("ok".to_string(), yes),
        ]
        .into(),
    ));
    // Records of up to 80 bytes of fields holding texts, kept in place
    // (spec/typed.md §6.32): `parsed` of bench/typed/kernels.prom (a
    // yes/no, a record of a word and a list, a record of a text and two
    // words, each with its `extra` word: 73 bytes), one of exactly 80
    // bytes with an optional text, and one a byte over: boxed.
    let texts = t.intern(Type::List(text));
    let pspot = t.intern(Type::Record { module: 0, decl: 7 });
    t.set_fields(pspot, vec![field("at", int), field("errors", texts)]);
    let pnode = t.intern(Type::Record { module: 0, decl: 8 });
    t.set_fields(
        pnode,
        vec![field("kind", text), field("at", int), field("value", int)],
    );
    let parsed = t.intern(Type::Record { module: 0, decl: 9 });
    t.set_fields(
        parsed,
        vec![field("ok", yes), field("next", pspot), field("node", pnode)],
    );
    let edge = t.intern(Type::Record {
        module: 0,
        decl: 10,
    });
    let fields = vec![
        field("a", text),
        field("b", text),
        optional(&mut t, "c", text),
        field("d", int),
    ];
    t.set_fields(edge, fields);
    let over = t.intern(Type::Record {
        module: 0,
        decl: 11,
    });
    let fields = vec![
        field("a", text),
        field("b", text),
        optional(&mut t, "c", text),
        field("d", int),
        field("e", yes),
    ];
    t.set_fields(over, fields);
    let opt_parsed = t.intern(Type::Optional(parsed));
    let mut ids = vec![
        ("parsed", parsed),
        ("edge", edge),
        ("over", over),
        ("optional parsed", opt_parsed),
        ("integer", int),
        ("number", num),
        ("yes/no", yes),
        ("text", text),
        ("missing", missing),
        ("dyn", dyn_),
        ("choice", choice),
        ("token", token),
        ("ticket", ticket),
        ("stmt", stmt),
        ("big", big),
        ("expr", expr),
        ("structural", structural),
        ("optional token", opt_token),
        ("optional integer", opt_int),
        ("shape", shape),
        ("optional shape", opt_shape),
        ("placed", placed),
    ];
    for n in ["list of", "table of"] {
        for base in [
            int, num, text, choice, token, ticket, expr, dyn_, yes, shape, placed, parsed, edge,
        ] {
            let id = t.intern(if n == "list of" {
                Type::List(base)
            } else {
                Type::Table(base, crate::types::Keys::Text)
            });
            ids.push((n, id));
        }
    }
    for base in [num, yes, text, choice, stmt, expr, dyn_, missing] {
        let id = t.intern(Type::Optional(base));
        ids.push(("optional", id));
    }
    Table { types: t, ids }
}

#[test]
fn layouts_follow_the_rules_of_the_spec() {
    let t = table();
    let l = Layouts::new(&t.types);
    let size = |n: &str| l.get(t.id(n)).size;
    assert_eq!(size("integer"), 8);
    assert_eq!(size("number"), 16);
    assert_eq!(size("yes/no"), 1);
    assert_eq!(size("text"), 24);
    assert_eq!(size("missing"), 0);
    assert_eq!(size("dyn"), 32);
    assert_eq!(size("choice"), 8);
    // token: 64 bytes of fields, its extra word: kept in place.
    let Kind::Record { body, boxed } = &l.get(t.id("token")).kind else {
        panic!()
    };
    assert!(!boxed);
    assert_eq!(body.field_bytes, 64);
    assert_eq!((body.extra, body.size), (Some(64), 72));
    assert_eq!(size("token"), 72);
    // Ordered by alignment, then as declared.
    let at: Vec<usize> = body.fields.iter().map(|f| f.offset).collect();
    assert_eq!(at, [0, 24, 48, 56]);
    // In order of names for ToDyn.
    let names: Vec<&str> = body
        .by_name
        .iter()
        .map(|&i| body.fields[i as usize].name.as_str())
        .collect();
    assert_eq!(names, ["col", "kind", "line", "text"]);
    // parsed: 73 bytes of fields, kept in place (spec/typed.md §6.32),
    // its text's pointers and its records' `extra` words flattened into
    // its own map; edge: exactly the limit; over: a byte more, boxed.
    let Kind::Record { body, boxed } = &l.get(t.id("parsed")).kind else {
        panic!()
    };
    assert!(!boxed);
    assert_eq!(body.field_bytes, 73);
    assert_eq!(size("parsed"), 88);
    let ptrs = &l.get(t.id("parsed")).pointers;
    assert_eq!(ptrs.iter().filter(|p| matches!(p, Ptr::Text(_))).count(), 1);
    assert_eq!(
        ptrs.iter().filter(|p| matches!(p, Ptr::Extra(_))).count(),
        3
    );
    let Kind::Record { body, boxed } = &l.get(t.id("edge")).kind else {
        panic!()
    };
    assert!(!boxed);
    assert_eq!(body.field_bytes, IN_PLACE_BYTES);
    // stmt holds itself: boxed; big and over are too large: boxed.
    for n in ["stmt", "big", "over"] {
        assert!(matches!(
            l.get(t.id(n)).kind,
            Kind::Record { boxed: true, .. }
        ));
        assert_eq!(size(n), 8);
        assert_eq!(l.get(t.id(n)).pointers[..], [Ptr::Block(0, t.id(n))]);
    }
    // The niches of optional values.
    let niche = |id: TypeId| match &l.get(id).kind {
        Kind::Optional { niche, .. } => *niche,
        _ => panic!(),
    };
    let opt_int = t.id("optional integer");
    assert_eq!(niche(opt_int), Niche::Flag { flag: 0, at: 8 });
    assert_eq!(l.get(opt_int).size, 16);
    let opt_token = t.id("optional token");
    assert_eq!(niche(opt_token), Niche::Flag { flag: 72, at: 0 });
    assert_eq!(l.get(opt_token).size, 80);
    assert!(matches!(
        l.get(opt_token).pointers[..],
        [Ptr::Guarded {
            flag: 72,
            at: 0,
            ..
        }]
    ));
    let Kind::Record { body, .. } = &l.get(t.id("ticket")).kind else {
        panic!()
    };
    let kinds: Vec<(String, Niche, usize)> = body
        .fields
        .iter()
        .filter(|f| f.bit.is_some())
        .map(|f| (f.name.to_string(), niche(f.ty), l.get(f.ty).size))
        .collect();
    assert_eq!(
        kinds,
        [
            ("due".into(), Niche::Text, 24),
            ("count".into(), Niche::Flag { flag: 0, at: 8 }, 16),
            ("price".into(), Niche::Byte(2), 16),
            ("urgent".into(), Niche::Byte(2), 1),
            ("category".into(), Niche::Null, 8),
        ]
    );
    // Five optional fields: one byte of bits after the extra word.
    assert_eq!(Some(body.absent), body.extra.map(|e| e + 8));
    // A choice with fields: `line` at the same offset in every option
    // that has it, which is every option but `none`: so not shared.
    let Kind::Variant(v) = &l.get(t.id("expr")).kind else {
        panic!()
    };
    let line: Vec<Option<usize>> = v
        .options
        .iter()
        .map(|o| o.body.field("line").map(|f| f.offset))
        .collect();
    assert_eq!(line.len(), 3);
    assert!(v.options[2].fixed.is_some());
    // A choice with fields of integers, numbers and yes/no: in place, its
    // option word and `extra` word its only pointers, a field every option
    // has at one offset, every option the size of the largest.
    let Kind::Variant(v) = &l.get(t.id("shape")).kind else {
        panic!()
    };
    assert!(v.in_place && !expr_in_place(&l, t.id("expr")));
    let shape = l.get(t.id("shape"));
    assert_eq!(shape.pointers[..], [Ptr::Choice(0), Ptr::Extra(8)]);
    assert!(v.options.iter().all(|o| o.body.size == shape.size
        && o.body.extra == Some(layout::VARIANT_EXTRA)
        && o.fixed.is_none()));
    let z: Vec<usize> = v.options[..2]
        .iter()
        .map(|o| o.body.field("z").unwrap().offset)
        .collect();
    assert!(z[0] == z[1] && z[0] > layout::VARIANT_IN_PLACE_FIELDS);
    assert!(matches!(
        l.get(t.id("optional shape")).kind,
        Kind::Optional {
            niche: Niche::Flag { at: 0, .. },
            ..
        }
    ));
    // Lists, tables and choices with fields are a pointer.
    for (n, id) in &t.ids {
        if n.starts_with("list") || n.starts_with("table") {
            assert_eq!(l.get(*id).size, 8);
            assert_eq!(l.get(*id).pointers[..], [Ptr::Block(0, *id)]);
        }
    }
    // A record of only scalars and short texts still has its extra word.
    assert!(!layout::describe(l.get(t.id("token"))).is_empty());
}

fn expr_in_place(l: &Layouts, t: TypeId) -> bool {
    matches!(&l.get(t).kind, Kind::Variant(v) if v.in_place)
}

/// A field every option has with the same type sits at one offset.
#[test]
fn a_field_of_every_option_is_at_one_offset() {
    let mut t = Types::default();
    let int = t.intern(Type::Integer);
    let text = t.intern(Type::Text);
    let c = t.intern(Type::Choice {
        decl: Some((0, 0)),
        options: ["a", "b"].map(String::from).into(),
    });
    t.set_variant(
        c,
        vec![
            (
                "a".into(),
                vec![field("x", text), field("line", int)].into(),
            ),
            (
                "b".into(),
                vec![field("y", int), field("z", text), field("line", int)].into(),
            ),
        ],
    );
    let l = Layouts::new(&t);
    let Kind::Variant(v) = &l.get(c).kind else {
        panic!()
    };
    let a = v.options[0].body.field("line").unwrap().offset;
    let b = v.options[1].body.field("line").unwrap().offset;
    assert_eq!(a, b);
    assert_eq!(a, mem::VARIANT_FIELDS);
}

/// `FromDyn(ToDyn(x))` is `x`, `ToDyn(FromDyn(v))` is `v`, a copy is the
/// same value, and `is` on typed values is `==` on their `Value`s.
#[test]
fn values_round_trip_and_compare_as_today() {
    let t = table();
    let l = Layouts::new(&t.types);
    let mut g = Gen::new(&l, 7);
    if cfg!(miri) {
        g.depth = 2;
    }
    for (n, id) in &t.ids {
        let mut last: Option<Value> = None;
        for _ in 0..rounds() {
            let v = g.value(&l, *id);
            let x = l
                .adopt(*id, &v)
                .unwrap_or_else(|e| panic!("{n}: {e}: {v:?}"));
            let back = x.to_dyn();
            assert!(same_value(&back, &v), "{n}: {v:?} came back as {back:?}");
            let y = l
                .adopt(*id, &back)
                .expect("ToDyn gives a value of the type");
            assert!(x.same(&y), "{n}: {v:?}");
            let z = x.clone();
            drop(x);
            assert!(z.same(&y) && z.is(&y) == (v == v), "{n}: {v:?}");
            if let Some(w) = last.take() {
                let tw = l.adopt(*id, &w).unwrap();
                assert_eq!(tw.is(&z), w == v, "{n}: {w:?} is {v:?}");
                assert_eq!(tw.same(&z), same_value(&w, &v), "{n}: {w:?} same {v:?}");
            }
            last = Some(v);
        }
    }
}

/// Values of a type made in small ways, so that equal ones meet often.
#[test]
fn equal_values_are_equal() {
    let t = table();
    let l = Layouts::new(&t.types);
    let mut g = Gen::new(&l, 11);
    g.depth = 1;
    let mut equal = 0;
    for (n, id) in &t.ids {
        let values: Vec<Value> = (0..rounds().min(40)).map(|_| g.value(&l, *id)).collect();
        let typed: Vec<Typed> = values.iter().map(|v| l.adopt(*id, v).unwrap()).collect();
        for i in 0..values.len() {
            for j in 0..values.len() {
                let want = values[i] == values[j];
                equal += usize::from(want && i != j);
                assert_eq!(
                    typed[i].is(&typed[j]),
                    want,
                    "{n}: {:?} is {:?}",
                    values[i],
                    values[j]
                );
            }
        }
    }
    assert!(equal > 0);
}

/// `62` and `62.0` are equal and not the same; an optional field left out
/// is neither the same as nor equal to one that is `missing`.
#[test]
fn the_edges_of_equality() {
    let t = table();
    let l = Layouts::new(&t.types);
    let num = t.id("number");
    let (a, b) = (
        l.adopt(num, &Value::Int(62)).unwrap(),
        l.adopt(num, &Value::Num(62.0)).unwrap(),
    );
    assert!(a.is(&b) && !a.same(&b));
    assert!(same_value(&b.to_dyn(), &Value::Num(62.0)));
    let int = t.id("integer");
    // As today: integers compare as numbers.
    let (a, b) = (
        l.adopt(int, &Value::Int(i64::MAX)).unwrap(),
        l.adopt(int, &Value::Int(i64::MAX - 1)).unwrap(),
    );
    assert_eq!(a.is(&b), Value::Int(i64::MAX) == Value::Int(i64::MAX - 1));
    assert!(!a.same(&b));
    let ticket = t.id("ticket");
    let rec = |due: Option<Value>| {
        let mut f = vec![
            (crate::value::name("n"), Value::Int(2)),
            (crate::value::name("title"), Value::text("x")),
        ];
        if let Some(d) = due {
            f.insert(0, (crate::value::name("due"), d));
        }
        Value::sorted_record(f)
    };
    let left_out = l.adopt(ticket, &rec(None)).unwrap();
    let missing = l.adopt(ticket, &rec(Some(Value::Missing))).unwrap();
    assert_eq!(
        left_out.is(&missing),
        rec(None) == rec(Some(Value::Missing))
    );
    assert!(!left_out.is(&missing));
    assert!(same_value(&left_out.to_dyn(), &rec(None)));
    assert!(same_value(&missing.to_dyn(), &rec(Some(Value::Missing))));
    // An answer outside the list stays one, kept as its text.
    let choice = t.id("choice");
    let out = l
        .adopt(choice, &Value::Choice(Text::from("other thing entirely")))
        .unwrap();
    assert!(same_value(
        &out.to_dyn(),
        &Value::Choice(Text::from("other thing entirely"))
    ));
    let opt = l.adopt(choice, &Value::Choice(Text::from("bug"))).unwrap();
    assert_eq!(opt.bytes(), &3u64.to_ne_bytes());
}

/// Values of another shape are errors, never undefined behaviour, and
/// whatever was made before the error is freed (Miri finds leaks).
#[test]
fn values_of_another_shape_are_refused() {
    let t = table();
    let l = Layouts::new(&t.types);
    let mut g = Gen::new(&l, 3);
    if cfg!(miri) {
        g.depth = 2;
    }
    let mut refused = 0;
    for (_, id) in &t.ids {
        for _ in 0..rounds() {
            let v = g.bad(&l, *id);
            match l.adopt(*id, &v) {
                Ok(x) => {
                    assert!(same_value(&x.to_dyn(), &v) || matches!(l.get(*id).kind, Kind::Dyn))
                }
                Err(_) => refused += 1,
            }
        }
    }
    assert!(refused > 0);
}

/// `FromDyn` of an outside value makes today's check, with its message,
/// and gives the value that check gives, typed.
#[test]
fn from_dyn_checks_as_today() {
    let t = table();
    let l = Layouts::new(&t.types);
    let token = Schema::record(
        "token",
        vec![
            FieldSchema::new("kind", Schema::Text, false, None),
            FieldSchema::new("text", Schema::Text, false, None),
            FieldSchema::new("line", Schema::Integer, false, None),
            FieldSchema::new("col", Schema::Integer, false, None),
        ],
    );
    let choice = Schema::Choice {
        name: None,
        options: ["billing", "bug", "needs reply"]
            .map(|o| (o.to_string(), None))
            .into(),
    };
    let ticket = Schema::record(
        "ticket",
        vec![
            FieldSchema::new("title", Schema::Text, false, None),
            FieldSchema::new("due", Schema::Text, true, None),
            FieldSchema::new("count", Schema::Integer, true, None),
            FieldSchema::new("price", Schema::Number, true, None),
            FieldSchema::new("urgent", Schema::Bool, true, None),
            FieldSchema::new("category", choice.clone(), true, None),
            FieldSchema::new("n", Schema::Number, false, None),
        ],
    );
    let cases = [
        ("integer", Schema::Integer),
        ("number", Schema::Number),
        ("text", Schema::Text),
        ("yes/no", Schema::Bool),
        ("choice", choice),
        ("token", token),
        ("ticket", ticket.clone()),
    ];
    let mut g = Gen::new(&l, 5);
    g.outside = false;
    let (mut ok, mut failed) = (0, 0);
    for (n, schema) in cases {
        let id = t.id(n);
        for k in 0..rounds() {
            let v = if k % 2 == 0 {
                g.value(&l, id)
            } else {
                g.bad(&l, id)
            };
            match (l.from_dyn(id, &v, Some(&schema)), schema.conform(&v)) {
                (Ok(x), Ok(want)) => {
                    ok += 1;
                    assert!(same_value(&x.to_dyn(), &want), "{n}: {v:?}");
                }
                (Err(e), Err(want)) => {
                    failed += 1;
                    assert_eq!(e, want, "{n}: {v:?}");
                }
                (got, want) => panic!("{n}: {v:?}: {got:?} against {want:?}"),
            }
        }
    }
    assert!(ok > 0 && failed > 0);
    // A list of tickets given where one is expected.
    let list = t
        .ids
        .iter()
        .find(|(n, id)| {
            *n == "list of" && matches!(t.types.get(*id), Type::List(x) if *x == t.id("ticket"))
        })
        .unwrap()
        .1;
    let e = l
        .from_dyn_input(
            "tickets",
            list,
            &Value::list(vec![Value::Int(3)]),
            Some(&Schema::List(Box::new(ticket))),
        )
        .unwrap_err();
    assert_eq!(e, "input `tickets`: expected ticket, got 3");
}

/// Copies share blocks and texts; dropping every copy frees them (Miri
/// checks), and the empty list and options without fields are never
/// allocated.
#[test]
fn copies_share_and_drops_free() {
    let t = table();
    let l = Layouts::new(&t.types);
    let expr = t.id("expr");
    let none = Value::sorted_record(vec![(
        crate::value::name("kind"),
        Value::Choice(Text::from("none")),
    )]);
    let a = l.adopt(expr, &none).unwrap();
    let b = l.adopt(expr, &none).unwrap();
    // The same block, made once with the layouts.
    assert_eq!(a.bytes(), b.bytes());
    let list = t.ids.iter().find(|(n, _)| *n == "list of").unwrap().1;
    let e1 = l.adopt(list, &Value::list(vec![])).unwrap();
    let e2 = l.adopt(list, &Value::list(vec![])).unwrap();
    assert_eq!(e1.bytes(), e2.bytes());
    let long = Value::text("a text long enough to be shared, not kept in place");
    let text = t.id("text");
    let x = l.adopt(text, &long).unwrap();
    let copies: Vec<Typed> = (0..4).map(|_| x.clone()).collect();
    assert!(copies.iter().all(|c| c.bytes() == x.bytes()));
    drop(x);
    assert!(copies.iter().all(|c| same_value(&c.to_dyn(), &long)));
}

/// The fixed layout of `Text` (spec/typed.md §3.3).
#[test]
fn texts_have_a_fixed_layout() {
    let short = Text::from("abc");
    let words = |t: &Text| {
        // SAFETY: a text is 24 bytes, aligned to 8.
        unsafe { std::slice::from_raw_parts(t as *const Text as *const u8, 24) }.to_vec()
    };
    let w = words(&short);
    assert_eq!(&w[..5], &[3, 3, b'a', b'b', b'c']);
    assert!(w[5..].iter().all(|b| *b == 0));
    let long = Text::from("a text long enough to be shared, not kept in place");
    let w = words(&long);
    assert_ne!(&w[crate::value::TEXT_DATA_AT..], &[0u8; 8]);
    let part = long.chars_range(2, 30);
    let w = words(&part);
    assert_eq!(u32::from_ne_bytes(w[0..4].try_into().unwrap()), 2);
    assert_eq!(u32::from_ne_bytes(w[4..8].try_into().unwrap()), 30);
    assert_eq!(part.as_str(), &long.as_str()[2..30]);
    // All zero bytes are the empty text, and so the `Value` `Text("")`.
    // SAFETY: zeroes are a text kept in place, of length 0.
    let z: Text = unsafe { std::mem::zeroed() };
    assert_eq!(z.as_str(), "");
    // SAFETY: `Value` is `repr(u8)` with `Text` first: tag 0, then a text.
    let v: Value = unsafe { std::mem::zeroed() };
    assert!(matches!(&v, Value::Text(t) if t.is_empty()));
}

/// Values marked shared between threads (spec/typed.md §4.5): copied and
/// dropped on several threads at once, their counts changed atomically,
/// each block freed with its last copy, on whichever thread that is.
/// Constant texts are never counted.
#[test]
fn shared_values_are_counted_on_any_thread() {
    /// What the threads are lent: the layouts (never changed) and a value
    /// marked shared.
    struct Lent<'a>(&'a Layouts, TypeId, *const u8);
    // SAFETY: the layouts are not changed while lent, and the value is
    // marked shared before it is.
    unsafe impl Send for Lent<'_> {}
    unsafe impl Sync for Lent<'_> {}
    /// Copies made on one thread, dropped on another.
    struct Copies<'a>(Vec<Typed<'a>>);
    // SAFETY: copies of a shared value: their blocks are shared.
    unsafe impl Send for Copies<'_> {}
    let t = table();
    let l = Layouts::new(&t.types);
    let mut g = Gen::new(&l, 11);
    if cfg!(miri) {
        g.depth = 2;
    }
    let threads = if cfg!(miri) { 2 } else { 4 };
    for (n, id) in &t.ids {
        for _ in 0..rounds().min(20) {
            let v = g.value(&l, *id);
            let x = l
                .adopt(*id, &v)
                .unwrap_or_else(|e| panic!("{n}: {e}: {v:?}"));
            // SAFETY: a value of `id` no other thread sees yet; marked twice
            // is marked once.
            unsafe {
                l.share_value(*id, x.as_ptr());
                l.share_value(*id, x.as_ptr());
            }
            let lent = Lent(&l, *id, x.as_ptr());
            let copies: Vec<Copies> = std::thread::scope(|s| {
                let hs: Vec<_> = (0..threads)
                    .map(|_| {
                        let lent = &lent;
                        s.spawn(move || {
                            let (l, id, at) = (lent.0, lent.1, lent.2);
                            Copies(
                                (0..3)
                                    .map(|_| {
                                        let mut c = Typed::zeroed(l, id);
                                        // SAFETY: a copy of the shared value.
                                        unsafe { l.copy(id, at, c.mem.as_mut_ptr() as *mut u8) };
                                        c
                                    })
                                    .collect(),
                            )
                        })
                    })
                    .collect();
                hs.into_iter().map(|h| h.join().unwrap()).collect()
            });
            drop(x);
            // Dropped on threads other than the ones that made them: the
            // last copy frees.
            std::thread::scope(|s| {
                for c in copies {
                    let v = &v;
                    s.spawn(move || {
                        for c in &c.0 {
                            assert!(same_value(&c.to_dyn(), v), "{n}: {v:?}");
                        }
                        drop(c);
                    });
                }
            });
        }
    }
    // A constant text is never counted, and stays.
    let k = Text::constant("a constant text long enough not to be kept in place");
    assert!(k.is_uncounted() && k.is_shared());
    let copies: Vec<Text> = (0..4).map(|_| k.clone()).collect();
    drop(copies);
    assert_eq!(
        k.as_str(),
        "a constant text long enough not to be kept in place"
    );
    assert!(Text::from("short").is_uncounted());
    assert!(!Text::from("a text long enough not to be kept in place").is_uncounted());
}

/// Blocks freed are kept for the next block of their size on the same
/// thread (spec/typed.md §4.8): what is made again is zeroed and counted
/// once, whatever was in it; blocks of other sizes, and large ones, are not
/// mixed up; a list's block grown keeps its bytes. Under Miri with
/// `PROM_BLOCK_CACHE=1` (and `-Zmiri-disable-isolation`), the cache itself
/// runs there.
#[test]
fn blocks_freed_are_made_again_zeroed() {
    let sizes = [8usize, 16, 24, 64, 72, 248, 256, 512, 520, 4096];
    for _ in 0..3 {
        let mut made = vec![];
        for (k, &size) in sizes.iter().enumerate() {
            // SAFETY: new blocks of the sizes asked, written within them,
            // freed once with their size.
            unsafe {
                let b = Layouts::new_block(size);
                assert_eq!((b as *const isize).read(), 1, "counted once");
                for at in 8..size {
                    assert_eq!(*b.add(at), 0, "zeroed at {at} of {size}");
                }
                std::ptr::write_bytes(b.add(8), 0xA5 ^ k as u8, size - 8);
                made.push((b, size));
            }
        }
        for (b, size) in made {
            // SAFETY: made above, with this size, and held by nothing else.
            unsafe { Layouts::free_raw(b, size) };
        }
    }
    // SAFETY: a block grown, its bytes kept, freed with its new size.
    unsafe {
        let b = Layouts::new_block(24 + 4 * 8);
        for k in 0..4u64 {
            (b.add(24 + 8 * k as usize) as *mut u64).write(k + 7);
        }
        let g = Layouts::grow_block(b, 24 + 4 * 8, 24 + 64 * 8);
        for k in 0..4u64 {
            assert_eq!((g.add(24 + 8 * k as usize) as *const u64).read(), k + 7);
        }
        Layouts::free_raw(g, 24 + 64 * 8);
    }
}

/// The arena of small blocks (spec/typed.md §6.17) across threads: blocks
/// made on one thread are freed on another; the blocks a thread kept when
/// it ends, and the room left in its chunk, are made again by others,
/// zeroed and counted once; a block of the arena grown on another thread
/// keeps its bytes. Runs under Miri too, with `PROM_BLOCK_CACHE=1`.
#[test]
fn blocks_go_from_thread_to_thread_in_the_arena() {
    struct Blocks(Vec<(*mut u8, usize)>);
    // SAFETY: blocks nothing else holds, handed from a thread to another.
    unsafe impl Send for Blocks {}
    let sizes = [8usize, 16, 72, 248, 512, 520];
    let make = move || {
        Blocks(
            sizes
                .iter()
                .map(|&size| {
                    // SAFETY: a new block, written within it.
                    unsafe {
                        let b = Layouts::new_block(size);
                        assert_eq!((b as *const isize).read(), 1, "counted once");
                        for at in 8..size {
                            assert_eq!(*b.add(at), 0, "zeroed at {at} of {size}");
                        }
                        std::ptr::write_bytes(b.add(8), 0x5A, size - 8);
                        (b, size)
                    }
                })
                .collect(),
        )
    };
    let free = |blocks: Blocks| {
        for (b, size) in blocks.0 {
            // SAFETY: made with this size, held by nothing else.
            unsafe { Layouts::free_raw(b, size) };
        }
    };
    for _ in 0..3 {
        // Made on a thread, freed on this one.
        let made = std::thread::spawn(make).join().expect("made");
        free(made);
        // Made and freed on a thread that ends; made again on another.
        std::thread::spawn(move || free(make()))
            .join()
            .expect("freed");
        let again = std::thread::spawn(make).join().expect("made again");
        free(again);
    }
    // A block grown on a thread other than the one that made it.
    let made = std::thread::spawn(move || {
        // SAFETY: a new block, written within it.
        unsafe {
            let b = Layouts::new_block(24 + 4 * 8);
            for k in 0..4u64 {
                (b.add(24 + 8 * k as usize) as *mut u64).write(k + 7);
            }
            Blocks(vec![(b, 24 + 4 * 8)])
        }
    })
    .join()
    .expect("made");
    let (b, size) = made.0[0];
    // SAFETY: the block made above, grown, its bytes kept, freed with its
    // new size.
    unsafe {
        let g = Layouts::grow_block(b, size, 24 + 32 * 8);
        for k in 0..4u64 {
            assert_eq!((g.add(24 + 8 * k as usize) as *const u64).read(), k + 7);
        }
        Layouts::free_raw(g, 24 + 32 * 8);
    }
}

/// Blocks made on one thread and freed on another, round after round, come
/// back through the arena's shared pool: the blocks carved stay bounded by
/// the most held at once and the lists of the two threads, however many
/// rounds run (spec/typed.md §6.17). Runs under Miri too, with
/// `PROM_BLOCK_CACHE=1`.
#[test]
fn blocks_made_here_and_freed_there_stay_bounded() {
    struct Blocks(Vec<*mut u8>);
    // SAFETY: blocks nothing else holds, handed from a thread to another.
    unsafe impl Send for Blocks {}
    // A size no other test makes: 37 words.
    const SIZE: usize = 37 * 8;
    let (per_round, rounds) = if cfg!(miri) { (100, 12) } else { (500, 200) };
    let before = mem::blocks_carved(SIZE);
    let (to_free, freeing) = std::sync::mpsc::sync_channel::<Blocks>(0);
    let (to_make, made) = std::sync::mpsc::sync_channel::<()>(0);
    let consumer = std::thread::spawn(move || {
        while let Ok(blocks) = freeing.recv() {
            for b in blocks.0 {
                // SAFETY: made with this size, held by nothing else.
                unsafe { Layouts::free_raw(b, SIZE) };
            }
            if to_make.send(()).is_err() {
                break;
            }
        }
    });
    let producer = std::thread::spawn(move || {
        for _ in 0..rounds {
            // SAFETY: new blocks of the size asked.
            let blocks = (0..per_round)
                .map(|_| unsafe { Layouts::new_block(SIZE) })
                .collect();
            to_free.send(Blocks(blocks)).expect("the consumer runs");
            made.recv().expect("the consumer freed them");
        }
    });
    producer.join().expect("the producer");
    consumer.join().expect("the consumer");
    let carved = mem::blocks_carved(SIZE) - before;
    // At most the blocks held at once, and 64 on each thread's list. The
    // count is the process's: tests running at the same time may carve
    // blocks of this size too, so the bound allows twice the blocks held at
    // once. Blocks never reused would be `per_round * rounds` (100 000).
    assert!(
        carved <= 2 * per_round + 2 * 64,
        "{carved} blocks carved for {rounds} rounds of {per_round}"
    );
}

/// A value written as an image (spec/typed.md §6.11) and loaded back is
/// the value, for every type an image holds; one holding a `dyn` value or
/// a table is not written. An image is loaded only with layouts of its
/// fingerprint, and a copy of what is loaded is counted as any value
/// (its blocks are immortal: dropping it frees nothing).
#[test]
fn images_load_back_the_value() {
    let t = table();
    let l = Layouts::new(&t.types);
    let mut g = Gen::new(&l, 11);
    if cfg!(miri) {
        g.depth = 2;
    }
    let (mut written, mut not) = (0, 0);
    for (n, id) in &t.ids {
        let fp = image::fingerprint(&l, *id);
        for _ in 0..rounds() {
            let v = g.value(&l, *id);
            let Some(bytes) = image::encode_value(&l, *id, fp, &v) else {
                not += 1;
                continue;
            };
            written += 1;
            let x = image::load(&l, *id, fp, &bytes).unwrap_or_else(|| panic!("{n}: {v:?}"));
            assert_eq!(x.ty(), *id);
            // SAFETY: a value of `id` made with `l`.
            let back = unsafe { l.to_dyn(*id, x.as_ptr()) };
            assert!(same_value(&back, &v), "{n}: {v:?} came back as {back:?}");
            let mut room = vec![0u64; l.get(*id).size.div_ceil(8).max(1)];
            let p = room.as_mut_ptr() as *mut u8;
            // SAFETY: room for a value of `id`; the copy is dropped.
            unsafe {
                l.copy(*id, x.as_ptr(), p);
                assert!(same_value(&l.to_dyn(*id, p), &v), "{n}: a copy");
                l.drop_value(*id, p);
            }
            assert!(
                image::load(&l, *id, fp ^ 1, &bytes).is_none(),
                "{n}: another fingerprint"
            );
        }
    }
    assert!(written > 0 && not > 0, "{written} written, {not} not");
}

/// Two places that hold one block hold one block of the image, loaded once.
#[test]
fn an_image_keeps_a_shared_block_once() {
    let mut types = table().types;
    let int = types.intern(Type::Integer);
    let ints = types.intern(Type::List(int));
    let lists = types.intern(Type::List(ints));
    let l = Layouts::new(&types);
    let v = Value::list(vec![
        Value::list(vec![Value::Int(1), Value::Int(2), Value::Int(3)]),
        Value::list(vec![Value::Int(4)]),
    ]);
    let x = l.adopt(lists, &v).unwrap();
    let mut room = [0u64; 1];
    let p = room.as_mut_ptr() as *mut u8;
    let fp = image::fingerprint(&l, lists);
    // SAFETY: a list of lists at `p`, item 1 made to hold item 0's block.
    let bytes = unsafe {
        l.copy(lists, x.as_ptr(), p);
        drop(x);
        let b = (p as *const *mut u8).read();
        let (i0, i1) = (b.add(mem::LIST_ITEMS), b.add(mem::LIST_ITEMS + 8));
        l.drop_value(ints, i1);
        l.copy(ints, i0, i1);
        let bytes = image::encode(&l, lists, fp, p).unwrap();
        l.drop_value(lists, p);
        bytes
    };
    let y = image::load(&l, lists, fp, &bytes).unwrap();
    // SAFETY: a list of two lists.
    unsafe {
        let b = (y.as_ptr() as *const *const u8).read();
        let i0 = (b.add(mem::LIST_ITEMS) as *const *const u8).read();
        let i1 = (b.add(mem::LIST_ITEMS + 8) as *const *const u8).read();
        assert_eq!(i0, i1);
        let three = Value::list(vec![Value::Int(1), Value::Int(2), Value::Int(3)]);
        assert!(same_value(
            &l.to_dyn(lists, y.as_ptr()),
            &Value::list(vec![three.clone(), three])
        ));
    }
}

/// An image cut, lengthened or with any byte changed is not loaded, or
/// loads as a sound value of its type: loading never panics, nor does
/// using what it loads.
#[test]
fn a_bad_image_is_not_loaded() {
    let t = table();
    let l = Layouts::new(&t.types);
    let mut g = Gen::new(&l, 5);
    g.depth = 2;
    let mut seen = 0;
    for name in ["ticket", "stmt", "expr", "token", "structural", "choice"] {
        let id = t.id(name);
        let fp = image::fingerprint(&l, id);
        let mut tried = 0;
        while tried < if cfg!(miri) { 1 } else { 4 } {
            let v = g.value(&l, id);
            let Some(bytes) = image::encode_value(&l, id, fp, &v) else {
                continue;
            };
            tried += 1;
            for cut in 0..bytes.len() {
                assert!(
                    image::load(&l, id, fp, &bytes[..cut]).is_none(),
                    "{name}: cut"
                );
            }
            let mut longer = bytes.clone();
            longer.extend_from_slice(&[0; 8]);
            assert!(image::load(&l, id, fp, &longer).is_none(), "{name}: longer");
            let step = if cfg!(miri) { 7 } else { 1 };
            for at in (0..bytes.len()).step_by(step) {
                for flip in [1u8, 0x80, 0xff] {
                    let mut bad = bytes.clone();
                    bad[at] ^= flip;
                    if let Some(x) = image::load(&l, id, fp, &bad) {
                        // SAFETY: loaded, so a sound value of `id`.
                        let _ = unsafe { l.to_dyn(id, x.as_ptr()) };
                        seen += 1;
                    }
                }
            }
        }
    }
    assert!(seen > 0, "some changes are values of the type");
}

/// A table of at most a few keys keeps them in a list, a larger one hashes
/// them (spec/typed.md §6.13): set, read, set again, remove, copy, give
/// back and drop the same either way, across the change from one to the
/// other.
#[test]
fn tables_of_a_few_keys_and_of_many() {
    let mut types = Types::default();
    let int = types.intern(Type::Integer);
    let tab = types.intern(Type::Table(int, crate::types::Keys::Text));
    let l = Layouts::new(&types);
    let key = |i: usize| {
        Text::from(if i.is_multiple_of(2) {
            format!("k{i}")
        } else {
            format!("a key longer than fourteen bytes, {i}")
        })
    };
    let item = |b: *mut u8, k: &str| {
        // SAFETY: a table of integers.
        unsafe {
            l.table_item(int, b, TKey::Text(&Text::from(k)))
                .map(|p| (p as *const i64).read())
        }
    };
    for n in [0usize, 3, 8, 9, 20] {
        let want: std::collections::BTreeMap<String, Value> = (0..n)
            .map(|i| (key(i).as_str().to_string(), Value::Int(10 * i as i64)))
            .collect();
        // SAFETY: tables of integers, each value an `i64`.
        unsafe {
            let b = Layouts::table_new();
            for i in 0..n {
                let k = key(i);
                l.table_set(
                    int,
                    b,
                    TKey::Text(&k),
                    &(i as i64) as *const i64 as *const u8,
                );
            }
            for i in 0..n {
                let v = 10 * i as i64;
                let k = key(i);
                l.table_set(int, b, TKey::Text(&k), &v as *const i64 as *const u8);
            }
            assert_eq!(Layouts::table_len(b), n);
            for i in 0..n {
                assert_eq!(item(b, key(i).as_str()), Some(10 * i as i64));
            }
            assert_eq!(item(b, "not a key"), None);
            let c = l.table_copy(int, b);
            let back = l.to_dyn(tab, &c as *const *mut u8 as *const u8);
            assert!(
                same_value(&back, &Value::table(want.clone())),
                "{n}: {back:?}"
            );
            let typed = l.adopt(tab, &Value::table(want.clone())).unwrap();
            assert!(same_value(&typed.to_dyn(), &back));
            if n > 0 {
                l.table_remove(int, b, TKey::Text(&key(0)));
                l.table_remove(int, b, TKey::Text(&key(0)));
                assert_eq!(item(b, key(0).as_str()), None);
                assert_eq!(Layouts::table_len(b), n - 1);
                assert_eq!(item(c, key(0).as_str()), Some(0));
            }
            let mut keys = Layouts::table_keys(c);
            keys.sort();
            assert_eq!(keys, want.keys().cloned().collect::<Vec<_>>());
            l.release_block(tab, b);
            l.release_block(tab, c);
        }
    }
}

/// A table keyed by integers (`table of integer by integer`): set,
/// replaced, read, removed, copied, and to `Value` and back, with its keys
/// in the order of their integers.
#[test]
fn tables_keyed_by_integers() {
    let mut types = Types::default();
    let int = types.intern(Type::Integer);
    let tab = types.intern(Type::Table(int, crate::types::Keys::Integer));
    let l = Layouts::new(&types);
    let key = |i: usize| (i as i64 - 10) * 7919;
    let item = |b: *mut u8, k: i64| {
        // SAFETY: a table of integers.
        unsafe {
            l.table_item(int, b, TKey::Int(k))
                .map(|p| (p as *const i64).read())
        }
    };
    for n in [0usize, 1, 9, 40] {
        // SAFETY: tables of integers, each value an `i64`.
        unsafe {
            let b = Layouts::table_new();
            for i in 0..n {
                l.table_set(
                    int,
                    b,
                    TKey::Int(key(i)),
                    &(i as i64) as *const i64 as *const u8,
                );
            }
            for i in 0..n {
                let v = 10 * i as i64;
                l.table_set(int, b, TKey::Int(key(i)), &v as *const i64 as *const u8);
            }
            assert_eq!(Layouts::table_len(b), n);
            for i in 0..n {
                assert_eq!(item(b, key(i)), Some(10 * i as i64));
            }
            assert_eq!(item(b, 1), None);
            let c = l.table_copy(int, b);
            let back = l.to_dyn(tab, &c as *const *mut u8 as *const u8);
            let Value::Table(e) = &back else {
                panic!("a table: {back:?}")
            };
            assert!(e.is_ints());
            let mut want: Vec<i64> = (0..n).map(key).collect();
            want.sort_unstable();
            let got: Vec<i64> = e.keys().map(crate::value::Entries::key_int).collect();
            assert_eq!(got, want);
            let typed = l.adopt(tab, &back).unwrap();
            assert!(same_value(&typed.to_dyn(), &back));
            if n > 0 {
                l.table_remove(int, b, TKey::Int(key(0)));
                l.table_remove(int, b, TKey::Int(key(0)));
                assert_eq!(item(b, key(0)), None);
                assert_eq!(Layouts::table_len(b), n - 1);
                assert_eq!(item(c, key(0)), Some(0));
            }
            let mut keys = Layouts::table_key_ints(c);
            keys.sort_unstable();
            assert_eq!(keys, want);
            l.release_block(tab, b);
            l.release_block(tab, c);
        }
    }
}

/// A list's block of a size the arena does not make, let go, is kept for
/// the next list of the thread that grows to at least a quarter of it, with
/// items of a size that fills it exactly: that list gets it, its items
/// kept and its room the block's (spec/typed.md §6.21). A list of items of
/// another size, or one that asks for much less, does not. Runs under Miri
/// too, with `PROM_BLOCK_CACHE=1` (and without, when nothing is kept).
#[test]
fn a_list_let_go_is_taken_by_the_next_that_grows() {
    let kept = match std::env::var("PROM_BLOCK_CACHE").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => !cfg!(miri),
    };
    // A list of `n` items of `size` bytes, room for `cap`, each item's
    // first word `k + 7`.
    let list = |n: usize, cap: usize, size: usize| {
        // SAFETY: a new block, written within it.
        unsafe {
            let b = Layouts::new_block(24 + cap * size);
            Layouts::set_list_len_cap(b, n, cap);
            for k in 0..n {
                (b.add(24 + k * size) as *mut u64).write(k as u64 + 7);
            }
            b
        }
    };
    let check = |b: *mut u8, n: usize, size: usize| {
        for k in 0..n {
            // SAFETY: a list of at least `n` items of `size` bytes.
            assert_eq!(
                unsafe { (b.add(24 + k * size) as *const u64).read() },
                k as u64 + 7
            );
        }
    };
    // SAFETY: each block made above with the sizes given, held by nothing
    // else, freed with the size it has.
    unsafe {
        // Let go: 1,024 items of 8 bytes.
        let big = list(1024, 1024, 8);
        Layouts::free_raw(big, 24 + 1024 * 8);
        // Items of 24 bytes do not fill it exactly: grown as any.
        let other = list(100, 100, 24);
        let (g, cap) = Layouts::grow_list(other, 100, 100, 24, 200, 200);
        assert_eq!(cap, 200);
        check(g, 100, 24);
        Layouts::free_raw(g, 24 + 200 * 24);
        // Far less than a quarter of it: grown as any.
        let small = list(70, 70, 8);
        let (g, cap) = Layouts::grow_list(small, 70, 70, 8, 140, 140);
        assert_eq!(cap, 140);
        check(g, 70, 8);
        Layouts::free_raw(g, 24 + 140 * 8);
        // Let go again (the one kept may have been replaced by a larger
        // one only), then grown to a quarter of it: the block let go.
        let big = list(1024, 1024, 8);
        Layouts::free_raw(big, 24 + 1024 * 8);
        let half = list(256, 256, 8);
        let (g, cap) = Layouts::grow_list(half, 256, 256, 8, 512, 512);
        assert_eq!(cap, if kept { 1024 } else { 512 });
        check(g, 256, 8);
        // Written to its end.
        for k in 256..cap {
            (g.add(24 + k * 8) as *mut u64).write(k as u64 + 7);
        }
        check(g, cap, 8);
        Layouts::free_raw(g, 24 + cap * 8);
        // A larger list let go replaces it; a smaller one does not.
        let bigger = list(2048, 2048, 8);
        Layouts::free_raw(bigger, 24 + 2048 * 8);
        let less = list(600, 600, 8);
        Layouts::free_raw(less, 24 + 600 * 8);
        let q = list(512, 512, 8);
        let (g, cap) = Layouts::grow_list(q, 512, 512, 8, 1024, 1024);
        assert_eq!(cap, if kept { 2048 } else { 1024 });
        check(g, 512, 8);
        Layouts::free_raw(g, 24 + cap * 8);
    }
}

/// A large list's block (2 MB or more, on macOS with the arena on) grows
/// by a quarter of its room when that is enough, to what it needs when it
/// is not, and never past what it wants; its items stay where they were
/// written, and the room past them can be written to its end (its pages
/// faulted in ahead on another thread, or as they are written). Elsewhere,
/// under Miri and without the arena, every list grows to what it wants
/// (spec/typed.md §6.43).
#[test]
fn a_large_list_grows_by_a_step() {
    let large = cfg!(all(target_os = "macos", not(miri)))
        && std::env::var("PROM_BLOCK_CACHE").as_deref() != Ok("0");
    let size = 8;
    // Under Miri (no large blocks), a smaller list does as well.
    let cap = if cfg!(miri) { 1024 } else { (4 << 20) / size };
    // SAFETY: each block made here with the sizes given, written within
    // its room, held by nothing else, freed with the size it has.
    unsafe {
        let b = Layouts::new_block(24 + cap * size);
        Layouts::set_list_len_cap(b, cap, cap);
        for k in 0..cap {
            (b.add(24 + k * size) as *mut u64).write(k as u64 * 3);
        }
        // Wants twice the room, needs one more item: a quarter more, at
        // most 512 KB (spec/typed.md §6.44).
        let (b, room) = Layouts::grow_list(b, cap, cap, size, cap + 1, cap * 2);
        let step = (cap / 4).min((512 << 10) / size);
        assert_eq!(room, if large { cap + step } else { cap * 2 });
        // Needs more than a quarter: what it needs.
        let need = room + room / 2;
        let (b, room2) = Layouts::grow_list(b, cap, room, size, need, room * 2);
        assert_eq!(room2, if large { need } else { room * 2 });
        // Wants less than a quarter: what it wants.
        let want = room2 + 10;
        let (b, room3) = Layouts::grow_list(b, cap, room2, size, want, want);
        assert_eq!(room3, want);
        for k in cap..room3 {
            (b.add(24 + k * size) as *mut u64).write(k as u64 * 3);
        }
        for k in 0..room3 {
            assert_eq!((b.add(24 + k * size) as *const u64).read(), k as u64 * 3);
        }
        Layouts::free_raw(b, 24 + room3 * size);
    }
}
