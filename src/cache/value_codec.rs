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
use crate::value::{Entries, Name, Text, Value, data_name};
use std::collections::HashMap;

pub fn encode(v: &Value) -> Vec<u8> {
    let mut e = Enc::default();
    e.value(v);
    e.w.buf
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
}

impl Enc {
    fn value(&mut self, v: &Value) {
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
                    self.value(i);
                }
            }
            Value::Record(fields) => {
                self.w.u8(7);
                self.w.len(fields.len());
                for (k, v) in fields.iter() {
                    self.name(k);
                    self.value(v);
                }
            }
            Value::Choice(s) => {
                self.w.u8(8);
                self.w.str(s.as_str());
            }
            Value::Table(entries) => {
                self.w.u8(9);
                self.w.len(entries.len());
                for (k, v) in entries.iter() {
                    self.w.str(k);
                    self.value(v);
                }
            }
        }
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
/// are not read from the cache (the prom parser runs again): this runs on
/// the large stack of `crate::selfhost::on_large_stack`, but nothing real
/// comes close.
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
                let mut fields: Vec<(Name, Value)> = Vec::with_capacity(n);
                for _ in 0..n {
                    let k = self.name()?;
                    // In order of their names, each once, as records keep
                    // them.
                    if fields.last().is_some_and(|(last, _)| **last >= *k) {
                        return None;
                    }
                    fields.push((k, self.value()?));
                }
                Value::sorted_record(fields)
            }
            8 => Value::Choice(self.r.str()?.into()),
            9 => {
                let n = self.r.len()?;
                let mut entries = Entries::with_capacity(n);
                for _ in 0..n {
                    let k = Text::from(self.r.str()?);
                    let v = self.value()?;
                    if entries.insert(k, v).is_some() {
                        return None;
                    }
                }
                Value::table_of(entries)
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
        let back = decode(&encode(&v)).unwrap();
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
            let bytes = encode(&t);
            let back = decode(&bytes).unwrap();
            assert_eq!(back, t);
            assert_eq!(encode(&back), bytes);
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
        let bytes = encode(&v);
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
}
