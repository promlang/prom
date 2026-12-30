//! A value of a prom program as bytes, exactly: unlike its JSON form, an
//! answer of a choice stays an answer, a table stays a table, a whole
//! number stays whole and `missing` stays `missing`. Used to keep what the
//! prom parser gives for a file (`parser.read_of`).
//!
//! A field name is written once per entry and then by its number, and read
//! back by [`crate::value::data_name`]: the shared name the interpreter
//! makes when the program knows it, without keeping every name of the
//! data for the rest of the process.

use super::bytes::{Reader, Writer};
use crate::value::{Entries, Name, Record, Text, Value, data_name};
use std::collections::HashMap;

/// The bytes of `v`; `None` when it is nested deeper than [`MAX_DEPTH`]
/// (it could not be read back).
pub fn encode(v: &Value) -> Option<Vec<u8>> {
    let mut e = Enc::default();
    e.value(v).then_some(e.w.buf)
}

pub fn decode(bytes: &[u8]) -> Option<Value> {
    let mut d = Dec {
        r: Reader::new(bytes),
        names: vec![],
    };
    let v = d.value()?;
    d.r.at_end().then_some(v)
}

#[derive(Default)]
struct Enc {
    w: Writer,
    names: HashMap<String, u64>,
    depth: u32,
}

impl Enc {
    /// Writes `v`: whether it is not nested too deeply to be read back.
    fn value(&mut self, v: &Value) -> bool {
        if self.depth >= MAX_DEPTH {
            return false;
        }
        self.depth += 1;
        let ok = self.value_in(v);
        self.depth -= 1;
        ok
    }

    fn value_in(&mut self, v: &Value) -> bool {
        match v {
            Value::Text(s) => {
                self.w.u8(0);
                self.w.str(s.as_str());
            }
            Value::Int(n) => {
                self.w.u8(1);
                self.w.int(*n);
            }
            Value::Num(f) => {
                self.w.u8(2);
                self.w.f64(*f);
            }
            Value::Bool(b) => self.w.u8(if *b { 4 } else { 3 }),
            Value::Missing => self.w.u8(5),
            Value::List(items) => {
                self.w.u8(6);
                self.w.len(items.len());
                for i in items.iter() {
                    if !self.value(i) {
                        return false;
                    }
                }
            }
            Value::Record(fields) => {
                self.w.u8(7);
                self.w.len(fields.len());
                for (k, v) in fields.iter() {
                    self.name(k);
                    if !self.value(v) {
                        return false;
                    }
                }
            }
            Value::Choice(s) => {
                self.w.u8(8);
                self.w.str(s.as_str());
            }
            Value::Bytes(b) => {
                self.w.u8(10);
                self.w.len(b.len());
                self.w.raw(b.as_slice());
            }
            // An open file is not data: what holds one is not kept.
            Value::Stream(_)
            | Value::Process(_)
            | Value::Channel(_)
            | Value::Task(_)
            | Value::Cell(_)
            | Value::Listener(_) => return false,
            // A table keyed by integers (its keys their decimal texts) has
            // a tag of its own.
            Value::Table(entries) => {
                self.w.u8(if entries.is_ints() { 11 } else { 9 });
                self.w.len(entries.len());
                for (k, v) in entries.iter() {
                    self.w.str(k);
                    if !self.value(v) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// A name met before is its number; a new one is the next number, then
    /// its text.
    fn name(&mut self, k: &str) {
        match self.names.get(k) {
            Some(&n) => self.w.uint(n),
            None => {
                let n = self.names.len() as u64;
                self.names.insert(k.to_string(), n);
                self.w.uint(n);
                self.w.str(k);
            }
        }
    }
}

/// How deeply lists and records may be nested in an entry. Deeper values
/// are neither written nor read (the prom parser runs again): they are
/// encoded and decoded on threads of a smaller stack than the prom
/// programs' (`super::on_threads`), and nothing real comes close.
const MAX_DEPTH: u32 = 4_000;

struct Dec<'a> {
    r: Reader<'a>,
    names: Vec<Name>,
}

impl Dec<'_> {
    fn value(&mut self) -> Option<Value> {
        if self.r.depth >= MAX_DEPTH {
            return None;
        }
        self.r.depth += 1;
        let out = self.value_in();
        self.r.depth -= 1;
        out
    }

    fn value_in(&mut self) -> Option<Value> {
        Some(match self.r.u8()? {
            0 => Value::text(self.r.str()?),
            1 => Value::Int(self.r.int()?),
            2 => Value::Num(self.r.f64()?),
            3 => Value::Bool(false),
            4 => Value::Bool(true),
            5 => Value::Missing,
            6 => {
                let n = self.r.len()?;
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    items.push(self.value()?);
                }
                Value::list(items)
            }
            7 => {
                let n = self.r.len()?;
                // Made in place: no list of the fields first.
                let mut fields = Record::with_capacity(n);
                for _ in 0..n {
                    let k = self.name()?;
                    // In order of their names, each once, as records keep
                    // them.
                    if fields
                        .as_slice()
                        .last()
                        .is_some_and(|(last, _)| **last >= *k)
                    {
                        return None;
                    }
                    fields.push_last(k, self.value()?);
                }
                Value::Record(fields)
            }
            8 => Value::Choice(self.r.str()?.into()),
            tag @ (9 | 11) => {
                let n = self.r.len()?;
                let mut entries = Entries::with_capacity(n).keyed(tag == 11);
                for _ in 0..n {
                    let k = self.r.str()?;
                    if tag == 11 && Entries::parse_int_key(k).is_none() {
                        return None;
                    }
                    let k = Text::from(k);
                    let v = self.value()?;
                    if entries.insert(k, v).is_some() {
                        return None;
                    }
                }
                Value::table_of(entries)
            }
            10 => {
                let n = self.r.len()?;
                Value::Bytes(crate::value::Bytes::of(self.r.bytes(n)?))
            }
            _ => return None,
        })
    }

    fn name(&mut self) -> Option<Name> {
        let n = usize::try_from(self.r.uint()?).ok()?;
        if n == self.names.len() {
            let k = data_name(self.r.str()?);
            self.names.push(k);
        }
        self.names.get(n).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn values_round_trip_exactly() {
        let mut fields = BTreeMap::new();
        fields.insert("kind".to_string(), Value::Choice("ask".into()));
        fields.insert("n".to_string(), Value::Int(-3));
        fields.insert("x".to_string(), Value::Num(2.0));
        fields.insert("gone".to_string(), Value::Missing);
        let mut table = BTreeMap::new();
        table.insert("b".to_string(), Value::Bool(true));
        table.insert("a".to_string(), Value::text("é"));
        fields.insert("t".to_string(), Value::table(table));
        let rec = Value::record(fields);
        let v = Value::list(vec![rec.clone(), rec, Value::Bool(false)]);
        let back = decode(&encode(&v).unwrap()).unwrap();
        // `==` is prom's equality (a choice equals its text): compare the
        // exact form too.
        assert_eq!(format!("{v:?}"), format!("{back:?}"));
        assert_eq!(encode(&v), encode(&back));
        assert!(
            matches!(&back, Value::List(l) if matches!(&l[0], Value::Record(r)
            if matches!(r.get("kind"), Some(Value::Choice(_)))))
        );
    }

    /// A table is written with its keys sorted, so the same table gives the
    /// same bytes whatever the order it was made in, and reads back equal.
    #[test]
    fn tables_are_written_in_the_order_of_their_keys() {
        use crate::value::tests::{table_made_in, table_orders};
        let mut first: Option<Vec<u8>> = None;
        for order in table_orders() {
            let t = Value::table_of(table_made_in(&order));
            let bytes = encode(&t).unwrap();
            let back = decode(&bytes).unwrap();
            assert_eq!(back, t);
            assert_eq!(encode(&back).unwrap(), bytes);
            match &first {
                None => first = Some(bytes),
                Some(f) => assert_eq!(f, &bytes),
            }
        }
        // A key written twice is refused.
        let mut w = Writer::default();
        w.u8(9);
        w.len(2);
        for _ in 0..2 {
            w.str("a");
            w.u8(5);
        }
        assert!(decode(&w.buf).is_none());
    }

    #[test]
    fn bad_bytes_give_none() {
        let v = Value::list(vec![Value::text("a"), Value::Int(1)]);
        let bytes = encode(&v).unwrap();
        for cut in 0..bytes.len() {
            assert!(decode(&bytes[..cut]).is_none());
        }
        assert!(decode(&[42]).is_none());
        // A record whose names are not in order.
        let mut w = Writer::default();
        w.u8(7);
        w.len(2);
        w.uint(0);
        w.str("b");
        w.u8(5);
        w.uint(1);
        w.str("a");
        w.u8(5);
        assert!(decode(&w.buf).is_none());
        // Nested deeper than anything real.
        let deep = [6, 1].repeat(5_000);
        let refused = crate::selfhost::on_large_stack(|| decode(&deep).is_none());
        assert!(refused);
    }

    /// A value nested deeper than an entry may be is not written (it could
    /// not be read back); one just shallow enough is, and reads back.
    #[test]
    fn values_too_deep_are_not_written() {
        let nested = |depth: u32| {
            let mut v = Value::Missing;
            for _ in 1..depth {
                v = Value::list(vec![v]);
            }
            v
        };
        let (deep, ok) = crate::selfhost::on_large_stack(|| {
            let deep = encode(&nested(MAX_DEPTH + 1)).is_none();
            let v = nested(MAX_DEPTH);
            let ok = encode(&v).and_then(|b| decode(&b)).is_some_and(|b| b == v);
            (deep, ok)
        });
        assert!(deep);
        assert!(ok);
    }
}
