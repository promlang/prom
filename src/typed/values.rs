//! Values made from types, for the property tests of the conversions
//! (spec/typed.md §6.5, §9 T3): every value [`Gen::value`] makes has its
//! type, in the form today's runtime gives such values (records with
//! their fields in the order of their names, answers as answers), with
//! the edge cases on purpose: whole numbers kept as numbers with a
//! fraction (`2.0`), the extremes of `integer`, empty, short, long and
//! non-ASCII texts and views of longer ones, optional fields left out or
//! `missing`, records with extra fields, nested and recursive records,
//! and (when asked) answers outside the list. [`Gen::bad`] makes values
//! that mostly do not have the type, to compare the errors of `FromDyn`
//! with today's.
//!
//! Deterministic: the same seed gives the same values.

use super::layout::{Body, Kind, Layouts};
use crate::types::TypeId;
use crate::value::{Entries, Name, Text, Value, name, name_kind};

/// A maker of values (xorshift64*).
pub struct Gen {
    state: u64,
    /// Whether answers outside the list of a choice may be made (an
    /// `ask` whose `when` has `otherwise` gives them; an input never takes
    /// one).
    pub outside: bool,
    /// How deep lists, tables, optional values and extra fields go
    /// before they stay empty.
    pub depth: usize,
    /// For each type, how deep a value of it must at least go (records
    /// whose required fields hold records, choices with fields whose
    /// options do).
    need: Vec<u32>,
}

const NEVER: u32 = u32::MAX;

/// Texts with something to test: empty, the longest kept in place, one
/// byte more, non-ASCII ones (short and long), a long one.
const TEXTS: &[&str] = &[
    "",
    "a",
    "kind",
    "abcdefghijklmn",
    "abcdefghijklmno",
    "héllo",
    "日本語のテキスト",
    "🙂 smile",
    "ü",
    "Thanks for flagging this. I'm on it and will update you within two hours.",
    "Nội dung khách gửi, giữ nguyên văn — một đoạn dài hơn mười bốn byte",
];

const NUMBERS: &[f64] = &[
    0.5,
    -2.25,
    2.0,
    -0.0,
    0.0,
    1e300,
    -1e-300,
    f64::MAX,
    f64::MIN_POSITIVE,
    std::f64::consts::PI,
    62.0,
];

const INTEGERS: &[i64] = &[0, 1, -1, 2, 62, i64::MAX, i64::MIN, 1 << 53, (1 << 53) + 1];

/// Names of extra fields: none is declared by the programs of the
/// repository with these spellings.
const EXTRA_NAMES: &[&str] = &["aa_extra", "zz_more", "Ünïcode_field", "x9_extra"];

impl Gen {
    pub fn new(layouts: &Layouts, seed: u64) -> Gen {
        Gen {
            state: seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1,
            outside: true,
            depth: 3,
            need: needs(layouts),
        }
    }

    fn next(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// A number below `n` (`n` > 0).
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    /// Yes, one time in `n`.
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }

    pub fn text(&mut self) -> Text {
        match self.below(6) {
            // A view of a part of a longer string, shared with it.
            0 => {
                let long = *self.pick(&TEXTS[9..]);
                let t = Text::from(long);
                let from = self.below(4);
                t.chars_range(from, from + 15 + self.below(20))
            }
            1 => Text::from(format!("t{}", self.next() % 1000)),
            _ => Text::from(*self.pick(TEXTS)),
        }
    }

    fn integer(&mut self) -> i64 {
        if self.one_in(2) {
            *self.pick(INTEGERS)
        } else {
            (self.next() as i64) >> self.below(63)
        }
    }

    fn number(&mut self) -> Value {
        match self.below(4) {
            0 => Value::Int(self.integer()),
            1 => Value::Num(*self.pick(NUMBERS)),
            2 => Value::Num((self.next() % 100_000) as f64 / 64.0 - 700.0),
            _ => {
                let f = f64::from_bits(self.next());
                Value::Num(if f.is_finite() { f } else { 1.5 })
            }
        }
    }

    /// A value of type `t`.
    pub fn value(&mut self, l: &Layouts, t: TypeId) -> Value {
        self.at(l, t, 0)
    }

    fn at(&mut self, l: &Layouts, t: TypeId, depth: usize) -> Value {
        assert!(depth < 64, "no finite value of this type");
        let deep = depth >= self.depth;
        match &l.get(t).kind {
            Kind::Integer => Value::Int(self.integer()),
            Kind::Number => self.number(),
            Kind::YesNo => Value::Bool(self.one_in(2)),
            Kind::Text => Value::Text(self.text()),
            Kind::Bytes => Value::Bytes(crate::value::Bytes::new(self.text().as_bytes().to_vec())),
            Kind::Unit => Value::Missing,
            Kind::Dyn => self.dynamic(depth),
            Kind::Choice { options } => {
                if options.is_empty() || (self.outside && self.one_in(6)) {
                    return Value::Choice(self.outside_answer(options));
                }
                Value::Choice(self.pick(options).clone())
            }
            Kind::List { item } => {
                let n = self.length(deep);
                Value::list((0..n).map(|_| self.at(l, *item, depth + 1)).collect())
            }
            Kind::Table { item, keys } => {
                let n = self.length(deep);
                let ints = *keys == crate::types::Keys::Integer;
                let mut e = Entries::new().keyed(ints);
                for _ in 0..n {
                    let k = match ints {
                        true => Entries::int_key(self.below(2000) as i64 - 1000),
                        false => self.text(),
                    };
                    let v = self.at(l, *item, depth + 1);
                    e.insert(k, v);
                }
                Value::table_of(e)
            }
            Kind::Optional { inner, .. } => {
                if deep || self.one_in(3) {
                    Value::Missing
                } else {
                    self.at(l, *inner, depth)
                }
            }
            Kind::Record { body, .. } => {
                let mut out = vec![];
                self.body(l, body, depth, &mut out);
                record(out)
            }
            Kind::Variant(v) => {
                let names: Vec<Text> = v.options.iter().map(|o| o.name.clone()).collect();
                if v.options.is_empty() || (self.outside && self.one_in(8)) {
                    let mut out = vec![(name_kind(), Value::Choice(self.outside_answer(&names)))];
                    self.extra(&[], depth, &mut out);
                    return record(out);
                }
                let k = if deep {
                    // The option that needs the least depth.
                    (0..v.options.len())
                        .min_by_key(|&k| need_body(&self.need, &v.options[k].body))
                        .expect("an option")
                } else {
                    self.below(v.options.len())
                };
                let o = &v.options[k];
                let mut out = vec![(name_kind(), Value::Choice(o.name.clone()))];
                self.body(l, &o.body, depth, &mut out);
                record(out)
            }
        }
    }

    fn length(&mut self, deep: bool) -> usize {
        if deep {
            return 0;
        }
        match self.below(8) {
            0 => 12,
            n => n % 4,
        }
    }

    /// An answer that is none of `options`.
    fn outside_answer(&mut self, options: &[Text]) -> Text {
        loop {
            let t = match self.below(3) {
                0 => Text::from("something else"),
                1 => Text::from(""),
                _ => self.text(),
            };
            if !options.iter().any(|o| o == &t) {
                return t;
            }
        }
    }

    /// The fields of `body`: the required ones, the optional ones there,
    /// `missing`, or left out; and maybe extra fields.
    fn body(&mut self, l: &Layouts, body: &Body, depth: usize, out: &mut Vec<(Name, Value)>) {
        let deep = depth >= self.depth;
        for f in body.fields.iter() {
            if f.bit.is_some() {
                match self.below(3) {
                    0 => continue,
                    1 => {
                        out.push((f.name.clone(), Value::Missing));
                        continue;
                    }
                    _ if deep => continue,
                    _ => {}
                }
            }
            let mut v = self.at(l, f.ty, depth + 1);
            // A required field held as `dyn` (a handle: a channel, a
            // listener) is never `missing`.
            while f.bit.is_none()
                && matches!(v, Value::Missing)
                && matches!(l.get(f.ty).kind, Kind::Dyn)
            {
                v = self.at(l, f.ty, depth + 1);
            }
            out.push((f.name.clone(), v));
        }
        let declared: Vec<&str> = body.fields.iter().map(|f| f.name.as_str()).collect();
        if !deep && self.one_in(4) {
            self.extra(&declared, depth, out);
        }
    }

    /// One or two extra fields, none of `declared`, nor `kind`.
    fn extra(&mut self, declared: &[&str], depth: usize, out: &mut Vec<(Name, Value)>) {
        for _ in 0..1 + self.below(2) {
            let n = *self.pick(EXTRA_NAMES);
            if declared.contains(&n) || out.iter().any(|(m, _)| m.as_str() == n) {
                continue;
            }
            let v = self.dynamic(depth + 1);
            out.push((name(n), v));
        }
    }

    /// Any value, as a `dyn` holds it.
    fn dynamic(&mut self, depth: usize) -> Value {
        let deep = depth >= self.depth;
        match self.below(if deep { 6 } else { 9 }) {
            0 => Value::Int(self.integer()),
            1 => self.number(),
            2 => Value::Text(self.text()),
            3 => Value::Bool(self.one_in(2)),
            4 => Value::Missing,
            5 => Value::Choice(self.text()),
            6 => Value::list(
                (0..self.below(3))
                    .map(|_| self.dynamic(depth + 1))
                    .collect(),
            ),
            7 => {
                let mut out = vec![];
                for n in ["a", "b", "kind"] {
                    if self.one_in(2) {
                        out.push((name(n), self.dynamic(depth + 1)));
                    }
                }
                record(out)
            }
            _ => {
                let mut e = Entries::new();
                for _ in 0..self.below(3) {
                    let k = self.text();
                    let v = self.dynamic(depth + 1);
                    e.insert(k, v);
                }
                Value::table_of(e)
            }
        }
    }

    /// A value that mostly is not of type `t`: one of the wrong kind, or
    /// a value of the type with one part of it made wrong (a field left
    /// out or of another kind, an item, an answer outside the list).
    pub fn bad(&mut self, l: &Layouts, t: TypeId) -> Value {
        self.bad_at(l, t, 0)
    }

    fn bad_at(&mut self, l: &Layouts, t: TypeId, depth: usize) -> Value {
        if depth > 4 || self.one_in(3) {
            return self.wrong();
        }
        let outside = std::mem::replace(&mut self.outside, false);
        let out = match &l.get(t).kind {
            Kind::List { item } => {
                let mut items: Vec<Value> =
                    (0..self.below(3)).map(|_| self.at(l, *item, 1)).collect();
                let at = self.below(items.len() + 1);
                let bad = self.bad_at(l, *item, depth + 1);
                items.insert(at, bad);
                Value::list(items)
            }
            Kind::Table { item, keys } => {
                let ints = *keys == crate::types::Keys::Integer;
                let mut e = Entries::new().keyed(ints);
                for _ in 0..self.below(3) {
                    let k = match ints {
                        true => Entries::int_key(self.below(2000) as i64 - 1000),
                        false => self.text(),
                    };
                    let v = self.at(l, *item, 1);
                    e.insert(k, v);
                }
                let bad = self.bad_at(l, *item, depth + 1);
                let k = match ints {
                    true => Entries::int_key(-5000),
                    false => Text::from("bad key"),
                };
                e.insert(k, bad);
                Value::table_of(e)
            }
            Kind::Optional { inner, .. } => self.bad_at(l, *inner, depth),
            Kind::Record { body, .. } => {
                let mut out = vec![];
                self.body(l, body, 1, &mut out);
                self.spoil(l, body, depth, &mut out);
                record(out)
            }
            Kind::Variant(v) if !v.options.is_empty() => {
                let o = &v.options[self.below(v.options.len())];
                let mut out = vec![(name_kind(), Value::Choice(o.name.clone()))];
                self.body(l, &o.body, 1, &mut out);
                match self.below(4) {
                    0 => out[0].1 = Value::Choice(Text::from("no such option")),
                    1 => {
                        out.remove(0);
                    }
                    2 => out[0].1 = Value::Int(3),
                    _ => self.spoil(l, &o.body, depth, &mut out),
                }
                record(out)
            }
            Kind::Choice { .. } => Value::Choice(Text::from("no such answer")),
            _ => self.wrong(),
        };
        self.outside = outside;
        out
    }

    /// Makes one field of `out`, the fields of `body`, wrong.
    fn spoil(&mut self, l: &Layouts, body: &Body, depth: usize, out: &mut Vec<(Name, Value)>) {
        if body.fields.is_empty() {
            out.push((name("aa_extra"), Value::Int(1)));
            return;
        }
        let f = &body.fields[self.below(body.fields.len())];
        out.retain(|(n, _)| n.as_str() != f.name.as_str());
        match self.below(3) {
            0 => {}
            1 => out.push((f.name.clone(), Value::Missing)),
            _ => {
                let bad = self.bad_at(l, f.ty, depth + 1);
                out.push((f.name.clone(), bad));
            }
        }
    }

    /// A value of some kind, often not the one expected.
    fn wrong(&mut self) -> Value {
        match self.below(14) {
            0 => Value::Int(3),
            1 => Value::Num(2.5),
            2 => Value::Num(2.0),
            3 => Value::Num(f64::INFINITY),
            4 => Value::Text(Text::from("zz")),
            5 => Value::Bool(true),
            6 => Value::Missing,
            7 => Value::Choice(Text::from("zz")),
            8 => Value::list(vec![Value::Int(1)]),
            9 => Value::list(vec![]),
            10 => record(vec![(name("x"), Value::Int(1))]),
            11 => record(vec![(name_kind(), Value::Choice(Text::from("zz")))]),
            12 => Value::table_of(Entries::from([(Text::from("k"), Value::Int(1))])),
            _ => Value::Num(f64::NAN),
        }
    }
}

/// A record of `fields`, sorted by name.
fn record(mut fields: Vec<(Name, Value)>) -> Value {
    fields.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    fields.dedup_by(|a, b| a.0.as_str() == b.0.as_str());
    Value::sorted_record(fields)
}

/// How deep a value of each type must at least go: a fixed point, from
/// "never" down.
fn needs(l: &Layouts) -> Vec<u32> {
    let mut need = vec![NEVER; l.len()];
    loop {
        let mut changed = false;
        for i in 0..l.len() {
            let n = match &l.get(TypeId(i as u32)).kind {
                Kind::Record { body, .. } => need_body(&need, body),
                Kind::Variant(v) => v
                    .options
                    .iter()
                    .map(|o| need_body(&need, &o.body))
                    .min()
                    .unwrap_or(1),
                _ => 0,
            };
            if n < need[i] {
                need[i] = n;
                changed = true;
            }
        }
        if !changed {
            return need;
        }
    }
}

/// One more than the deepest required field of `body` needs.
fn need_body(need: &[u32], body: &Body) -> u32 {
    body.fields
        .iter()
        .filter(|f| f.bit.is_none())
        .map(|f| need[f.ty.0 as usize])
        .max()
        .unwrap_or(0)
        .saturating_add(1)
}
