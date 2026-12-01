//! Runtime values, answer schemas, and their JSON forms.

use serde_json::{Map, Value as Json, json};
use std::collections::BTreeMap;
use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

/// A value of a prom program.
///
/// Values are immutable from the program's point of view, so the payloads of
/// text, lists, records and tables are shared (`Arc`) and cloning a value is cheap:
/// reading a variable, passing an input to a flow or taking an item of a list
/// never copies the data. A change, like `add x to list`, first copies a
/// payload that is shared (`Arc::make_mut`), so it is never visible through
/// another name. `Arc` rather than `Rc`, because the branches of `together`
/// read the values from before the block on other threads.
#[derive(Clone, Debug)]
pub enum Value {
    Text(Text),
    Int(i64),
    Num(f64),
    Bool(bool),
    Missing,
    List(Arc<Vec<Value>>),
    Record(Arc<BTreeMap<String, Value>>),
    /// One answer of a choice, like `billing`.
    Choice(Text),
    /// A lookup table (`table of T`): text keys, kept sorted by Unicode code
    /// point (the byte order of UTF-8), so `keys(t)` and the JSON form are
    /// always in the same order. Never holds `missing`.
    Table(Arc<BTreeMap<String, Value>>),
}

/// A piece of text: a view of a shared, immutable string.
///
/// Taking a part of a text (`part`, `split`, `lines`, `characters`, `trim`)
/// makes a new view of the same string instead of copying it, and positions
/// are counted in characters in constant time: a string that is all ASCII
/// counts characters as bytes, any other string builds an index of its
/// characters the first time a position in it is needed. So a program that
/// walks a text character by character with `part(t, i, i)` takes time linear
/// in the length of the text, not quadratic.
///
/// A view keeps its whole string alive, like a slice does.
#[derive(Clone)]
pub struct Text {
    data: Arc<TextData>,
    /// The bytes of `data.s` this view covers.
    start: usize,
    end: usize,
    /// The same range, counted in characters.
    char_start: usize,
    char_end: usize,
}

struct TextData {
    s: String,
    ascii: bool,
    /// For a string that is not all ASCII: the byte offset of each character,
    /// then the length of the string. Built on first use.
    index: OnceLock<Box<[usize]>>,
}

impl TextData {
    /// The byte offset of character number `c` (counted from 0).
    fn byte_of(&self, c: usize) -> usize {
        if self.ascii {
            return c;
        }
        self.index.get_or_init(|| {
            self.s
                .char_indices()
                .map(|(i, _)| i)
                .chain(std::iter::once(self.s.len()))
                .collect()
        })[c]
    }
}

/// How many characters `s` has.
fn char_count(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.chars().count()
    }
}

impl Text {
    pub fn new(s: String) -> Text {
        let ascii = s.is_ascii();
        let (end, char_end) = (s.len(), if ascii { s.len() } else { char_count(&s) });
        Text {
            data: Arc::new(TextData {
                s,
                ascii,
                index: OnceLock::new(),
            }),
            start: 0,
            end,
            char_start: 0,
            char_end,
        }
    }

    pub fn as_str(&self) -> &str {
        &self.data.s[self.start..self.end]
    }

    /// How many characters the text has.
    pub fn char_len(&self) -> usize {
        self.char_end - self.char_start
    }

    /// Characters `from..to`, counted from 0 with `to` excluded, clamped to
    /// the text. Shares the string.
    pub fn chars_range(&self, from: usize, to: usize) -> Text {
        let to = to.min(self.char_len());
        let from = from.min(to);
        let (cs, ce) = (self.char_start + from, self.char_start + to);
        Text {
            data: self.data.clone(),
            start: self.data.byte_of(cs),
            end: self.data.byte_of(ce),
            char_start: cs,
            char_end: ce,
        }
    }

    /// Views of `pieces`, which must be slices of `self.as_str()` that do not
    /// overlap, in order (as `split` or `lines` give them). The characters
    /// before each piece are counted once, so the whole call takes time
    /// linear in the length of the text.
    pub fn pieces<'a>(&'a self, pieces: impl IntoIterator<Item = &'a str>) -> Vec<Text> {
        let whole = self.as_str();
        let base = whole.as_ptr() as usize;
        let count = |from: usize, to: usize| {
            if self.data.ascii {
                to - from
            } else {
                char_count(&whole[from..to])
            }
        };
        // The byte and character offsets in `whole` reached so far.
        let (mut byte, mut chars) = (0, 0);
        pieces
            .into_iter()
            .map(|p| {
                let start = p.as_ptr() as usize - base;
                let end = start + p.len();
                assert!(byte <= start && end <= whole.len(), "not a piece in order");
                chars += count(byte, start);
                let char_start = chars;
                chars += count(start, end);
                byte = end;
                Text {
                    data: self.data.clone(),
                    start: self.start + start,
                    end: self.start + end,
                    char_start: self.char_start + char_start,
                    char_end: self.char_start + chars,
                }
            })
            .collect()
    }

    /// Appends `more`: in place when this view is the only one of its string
    /// and covers all of it, otherwise into a new string.
    pub fn push_str(&mut self, more: &str) {
        if more.is_empty() {
            return;
        }
        let whole = self.start == 0 && self.end == self.data.s.len();
        if whole && let Some(data) = Arc::get_mut(&mut self.data) {
            data.s.push_str(more);
            data.ascii &= more.is_ascii();
            data.index = OnceLock::new();
            self.end = data.s.len();
            self.char_end += char_count(more);
            return;
        }
        let mut s = String::with_capacity(self.len() + more.len());
        s.push_str(self);
        s.push_str(more);
        *self = Text::new(s);
    }
}

impl Deref for Text {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl From<String> for Text {
    fn from(s: String) -> Text {
        Text::new(s)
    }
}

impl From<&str> for Text {
    fn from(s: &str) -> Text {
        Text::new(s.to_string())
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Text) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for Text {}

impl PartialEq<str> for Text {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Value {
    pub fn text(s: impl Into<Text>) -> Value {
        Value::Text(s.into())
    }

    pub fn list(items: Vec<Value>) -> Value {
        Value::List(Arc::new(items))
    }

    pub fn record(fields: BTreeMap<String, Value>) -> Value {
        Value::Record(Arc::new(fields))
    }

    pub fn table(entries: BTreeMap<String, Value>) -> Value {
        Value::Table(Arc::new(entries))
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(n) => Some(*n as f64),
            Value::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Value::Text(_) => "text",
            Value::Int(_) => "integer",
            Value::Num(_) => "number",
            Value::Bool(_) => "yes/no",
            Value::Missing => "missing",
            Value::List(_) => "list",
            Value::Record(_) => "record",
            Value::Choice(_) => "answer",
            Value::Table(_) => "table",
        }
    }

    pub fn to_json(&self) -> Json {
        match self {
            Value::Text(s) | Value::Choice(s) => Json::String(s.to_string()),
            Value::Int(n) => json!(n),
            Value::Num(n) => json!(n),
            Value::Bool(b) => Json::Bool(*b),
            Value::Missing => Json::Null,
            Value::List(items) => Json::Array(items.iter().map(Value::to_json).collect()),
            Value::Record(fields) | Value::Table(fields) => Json::Object(
                fields
                    .iter()
                    .map(|(k, v)| (k.clone(), v.to_json()))
                    .collect(),
            ),
        }
    }

    /// Untyped conversion, used for `--input` before a schema is applied.
    pub fn from_json(j: &Json) -> Value {
        match j {
            Json::Null => Value::Missing,
            Json::Bool(b) => Value::Bool(*b),
            Json::Number(n) => n
                .as_i64()
                .map(Value::Int)
                .unwrap_or_else(|| Value::Num(n.as_f64().unwrap_or(0.0))),
            Json::String(s) => Value::text(s.as_str()),
            Json::Array(a) => Value::list(a.iter().map(Value::from_json).collect()),
            Json::Object(o) => Value::record(
                o.iter()
                    .map(|(k, v)| (k.clone(), Value::from_json(v)))
                    .collect(),
            ),
        }
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::text(s)
    }
}

impl From<String> for Value {
    fn from(s: String) -> Value {
        Value::text(s)
    }
}

/// Equality as prom sees it: numbers compare by value, and an answer of a
/// choice equals the text with the same spelling.
impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        use Value::*;
        match (self, other) {
            (Text(a) | Choice(a), Text(b) | Choice(b)) => a == b,
            (Int(_) | Num(_), Int(_) | Num(_)) => self.as_f64() == other.as_f64(),
            (Bool(a), Bool(b)) => a == b,
            (Missing, Missing) => true,
            (List(a), List(b)) => a == b,
            (Record(a), Record(b)) => a == b,
            (Table(a), Table(b)) => a == b,
            _ => false,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Value::Text(s) | Value::Choice(s) => write!(f, "{s}"),
            Value::Bool(true) => write!(f, "yes"),
            Value::Bool(false) => write!(f, "no"),
            Value::Missing => write!(f, "missing"),
            other => write!(f, "{}", other.to_json()),
        }
    }
}

/// The shape an answer must have.
#[derive(Clone, Debug)]
pub enum Schema {
    Text,
    Number,
    Integer,
    Bool,
    List(Box<Schema>),
    /// `table of T`: a JSON object whose values all have the shape T.
    Table(Box<Schema>),
    Choice {
        name: Option<String>,
        options: Vec<(String, Option<String>)>,
    },
    Record {
        name: String,
        fields: Vec<FieldSchema>,
    },
    /// Shape not known (only for values that never reach the AI).
    Any,
}

#[derive(Clone, Debug)]
pub struct FieldSchema {
    pub name: String,
    pub schema: Schema,
    pub optional: bool,
    pub desc: Option<String>,
}

impl Schema {
    /// JSON Schema for structured outputs: every object closed, every field
    /// listed as required, optional fields nullable.
    pub fn to_json_schema(&self) -> Json {
        match self {
            Schema::Text | Schema::Any => json!({"type": "string"}),
            Schema::Number => json!({"type": "number"}),
            Schema::Integer => json!({"type": "integer"}),
            Schema::Bool => json!({"type": "boolean"}),
            Schema::List(inner) => json!({"type": "array", "items": inner.to_json_schema()}),
            // Structured outputs only take `additionalProperties: false`, so
            // `prom check` never lets a table be (part of) an answer (E0257).
            // This form is for documentation and other readers.
            Schema::Table(inner) => {
                json!({"type": "object", "additionalProperties": inner.to_json_schema()})
            }
            Schema::Choice { options, .. } => {
                let names: Vec<&str> = options.iter().map(|(n, _)| n.as_str()).collect();
                let mut s = json!({"type": "string", "enum": names});
                let described: Vec<String> = options
                    .iter()
                    .filter_map(|(n, d)| d.as_ref().map(|d| format!("{n}: {d}")))
                    .collect();
                if !described.is_empty() {
                    s["description"] = Json::String(described.join("; "));
                }
                s
            }
            Schema::Record { fields, .. } => {
                let mut props = Map::new();
                for f in fields {
                    let mut fs = f.schema.to_json_schema();
                    if f.optional {
                        fs = json!({"anyOf": [fs, {"type": "null"}]});
                    }
                    if let Some(d) = &f.desc {
                        fs["description"] = Json::String(d.clone());
                    }
                    props.insert(f.name.clone(), fs);
                }
                let required: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
                json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
            }
        }
    }

    /// Give a value of the program this shape, for an input of a flow
    /// (core.md §5.6). Like reading its JSON form with [`Schema::read`], but
    /// records are open: a record keeps the fields its type does not
    /// declare, as they are, and only the declared ones are checked. A value
    /// that already has the shape is kept as it is (shared, not copied).
    ///
    /// Answers of the AI are read with [`Schema::read`] instead, which keeps
    /// only the declared fields.
    pub fn conform(&self, v: &Value) -> Result<Value, String> {
        if self.fits(v) {
            return Ok(v.clone());
        }
        match (self, v) {
            (Schema::List(inner), Value::List(items)) => items
                .iter()
                .map(|i| inner.conform(i))
                .collect::<Result<_, _>>()
                .map(Value::list),
            // A JSON object (read as a record) given where a table is expected.
            (Schema::Table(inner), Value::Record(r) | Value::Table(r)) => r
                .iter()
                .map(|(k, v)| {
                    inner
                        .conform(v)
                        .map(|v| (k.clone(), v))
                        .map_err(|e| format!("`{k}`: {e}"))
                })
                .collect::<Result<_, _>>()
                .map(Value::table),
            (Schema::Record { name, fields }, Value::Record(r)) => {
                let mut out = (**r).clone();
                for f in fields {
                    match r.get(&f.name) {
                        None | Some(Value::Missing) if f.optional => {
                            out.insert(f.name.clone(), Value::Missing);
                        }
                        None | Some(Value::Missing) => {
                            return Err(format!("{name} is missing `{}`", f.name));
                        }
                        Some(v) => {
                            let v = f
                                .schema
                                .conform(v)
                                .map_err(|e| format!("{}: {e}", f.name))?;
                            out.insert(f.name.clone(), v);
                        }
                    }
                }
                Ok(Value::record(out))
            }
            _ => self.read(&v.to_json()),
        }
    }

    /// Whether `self.conform(v)` gives `v` back unchanged, down to the kind
    /// of every value inside. `false` when in doubt.
    fn fits(&self, v: &Value) -> bool {
        match (self, v) {
            // Untyped: JSON turns answers into text and numbers that are not
            // finite into `missing`.
            (Schema::Any, Value::Text(_) | Value::Int(_) | Value::Bool(_) | Value::Missing) => true,
            (Schema::Any, Value::Num(n)) => n.is_finite(),
            (Schema::Any, Value::List(items)) => items.iter().all(|i| self.fits(i)),
            (Schema::Any, Value::Record(r) | Value::Table(r)) => r.values().all(|i| self.fits(i)),
            (Schema::Text, Value::Text(_)) => true,
            (Schema::Integer, Value::Int(_)) => true,
            (Schema::Number, Value::Int(_)) => true,
            (Schema::Number, Value::Num(n)) => n.is_finite(),
            (Schema::Bool, Value::Bool(_)) => true,
            (Schema::List(inner), Value::List(items)) => items.iter().all(|i| inner.fits(i)),
            (Schema::Table(inner), Value::Table(t)) => t.values().all(|v| inner.fits(v)),
            (Schema::Choice { options, .. }, Value::Choice(s)) => {
                options.iter().any(|(n, _)| *s == **n)
            }
            // Fields the type does not declare are kept as they are.
            (Schema::Record { fields, .. }, Value::Record(r)) => {
                fields.iter().all(|f| match r.get(&f.name) {
                    Some(Value::Missing) => f.optional,
                    Some(v) => f.schema.fits(v),
                    None => false,
                })
            }
            _ => false,
        }
    }

    /// Read an answer in this shape, rejecting anything else.
    pub fn read(&self, j: &Json) -> Result<Value, String> {
        match (self, j) {
            (Schema::Any, _) => Ok(Value::from_json(j)),
            (Schema::Text, Json::String(s)) => Ok(Value::text(s.as_str())),
            (Schema::Integer, Json::Number(n)) => n
                .as_i64()
                .map(Value::Int)
                .ok_or_else(|| format!("expected a whole number, got {n}")),
            (Schema::Number, Json::Number(n)) => Ok(n
                .as_i64()
                .map(Value::Int)
                .unwrap_or_else(|| Value::Num(n.as_f64().unwrap_or(0.0)))),
            (Schema::Bool, Json::Bool(b)) => Ok(Value::Bool(*b)),
            (Schema::List(inner), Json::Array(items)) => items
                .iter()
                .map(|i| inner.read(i))
                .collect::<Result<_, _>>()
                .map(Value::list),
            (Schema::Table(inner), Json::Object(o)) => o
                .iter()
                .map(|(k, v)| {
                    inner
                        .read(v)
                        .map(|v| (k.clone(), v))
                        .map_err(|e| format!("`{k}`: {e}"))
                })
                .collect::<Result<_, _>>()
                .map(Value::table),
            (Schema::Choice { options, .. }, Json::String(s)) => {
                if options.iter().any(|(n, _)| n == s) {
                    Ok(Value::Choice(s.as_str().into()))
                } else {
                    let names: Vec<&str> = options.iter().map(|(n, _)| n.as_str()).collect();
                    Err(format!("`{s}` is not one of: {}", names.join(", ")))
                }
            }
            (Schema::Record { name, fields }, Json::Object(o)) => {
                let mut out = BTreeMap::new();
                for f in fields {
                    match o.get(&f.name) {
                        None | Some(Json::Null) if f.optional => {
                            out.insert(f.name.clone(), Value::Missing);
                        }
                        None | Some(Json::Null) => {
                            return Err(format!("{name} is missing `{}`", f.name));
                        }
                        Some(v) => {
                            out.insert(
                                f.name.clone(),
                                f.schema.read(v).map_err(|e| format!("{}: {e}", f.name))?,
                            );
                        }
                    }
                }
                Ok(Value::record(out))
            }
            (s, other) => Err(format!("expected {}, got {other}", s.describe())),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Schema::Text => "text".into(),
            Schema::Number => "number".into(),
            Schema::Integer => "integer".into(),
            Schema::Bool => "yes/no".into(),
            Schema::List(i) => format!("list of {}", i.describe()),
            Schema::Table(i) => format!("table of {}", i.describe()),
            Schema::Choice { name: Some(n), .. } => n.clone(),
            Schema::Choice { options, .. } => format!(
                "one of {}",
                options
                    .iter()
                    .map(|(n, _)| n.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Schema::Record { name, .. } => name.clone(),
            Schema::Any => "any value".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_fields_are_nullable_and_required() {
        let s = Schema::Record {
            name: "assessment".into(),
            fields: vec![
                FieldSchema {
                    name: "eligible".into(),
                    schema: Schema::Bool,
                    optional: false,
                    desc: None,
                },
                FieldSchema {
                    name: "amount".into(),
                    schema: Schema::Number,
                    optional: true,
                    desc: Some("VND".into()),
                },
            ],
        };
        let j = s.to_json_schema();
        assert_eq!(j["required"], json!(["eligible", "amount"]));
        assert_eq!(
            j["properties"]["amount"]["anyOf"][1],
            json!({"type": "null"})
        );
        let v = s.read(&json!({"eligible": true, "amount": null})).unwrap();
        let Value::Record(r) = v else { panic!() };
        assert_eq!(r["amount"], Value::Missing);
    }

    #[test]
    fn choice_rejects_unknown_answers() {
        let s = Schema::Choice {
            name: None,
            options: vec![("a".into(), None), ("b".into(), None)],
        };
        assert_eq!(s.read(&json!("a")).unwrap(), Value::Choice("a".into()));
        assert!(s.read(&json!("c")).is_err());
    }

    fn field(name: &str, schema: Schema, optional: bool) -> FieldSchema {
        FieldSchema {
            name: name.into(),
            schema,
            optional,
            desc: None,
        }
    }

    /// `v` without the fields its records do not declare in `s`.
    fn declared_only(s: &Schema, v: &Value) -> Value {
        match (s, v) {
            (Schema::List(inner), Value::List(items)) => {
                Value::list(items.iter().map(|i| declared_only(inner, i)).collect())
            }
            (Schema::Record { fields, .. }, Value::Record(r)) => Value::record(
                fields
                    .iter()
                    .filter_map(|f| {
                        r.get(&f.name)
                            .map(|v| (f.name.clone(), declared_only(&f.schema, v)))
                    })
                    .collect(),
            ),
            _ => v.clone(),
        }
    }

    /// `conform` gives what reading the JSON form gives, the same kinds all
    /// the way down, or the same error; except that records keep the fields
    /// their type does not declare.
    #[test]
    fn conform_is_reading_the_json_form() {
        let choice = Schema::Choice {
            name: Some("kind".into()),
            options: vec![("a".into(), None), ("b".into(), None)],
        };
        let record = Schema::Record {
            name: "pair".into(),
            fields: vec![
                field("x", Schema::Integer, false),
                field("note", Schema::Text, true),
            ],
        };
        let schemas = [
            Schema::Any,
            Schema::Text,
            Schema::Number,
            Schema::Integer,
            Schema::Bool,
            Schema::List(Box::new(Schema::Integer)),
            Schema::List(Box::new(Schema::Any)),
            choice.clone(),
            Schema::List(Box::new(choice)),
            record.clone(),
            Schema::List(Box::new(record)),
        ];
        let rec = |pairs: &[(&str, Value)]| {
            Value::record(
                pairs
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.clone()))
                    .collect(),
            )
        };
        let values = [
            Value::text("a"),
            Value::text("c"),
            Value::Choice("a".into()),
            Value::Choice("z".into()),
            Value::Int(3),
            Value::Num(2.5),
            Value::Num(3.0),
            Value::Num(f64::NAN),
            Value::Num(f64::INFINITY),
            Value::Bool(true),
            Value::Missing,
            Value::list(vec![Value::Int(1), Value::Int(2)]),
            Value::list(vec![Value::Int(1), Value::Num(2.5)]),
            Value::list(vec![Value::text("a"), Value::Choice("b".into())]),
            Value::list(vec![Value::Choice("a".into())]),
            Value::list(vec![]),
            rec(&[("x", Value::Int(1)), ("note", Value::text("n"))]),
            rec(&[("x", Value::Int(1)), ("note", Value::Missing)]),
            rec(&[("x", Value::Int(1))]),
            rec(&[("x", Value::Missing), ("note", Value::text("n"))]),
            rec(&[
                ("x", Value::Int(1)),
                ("note", Value::text("n")),
                ("y", Value::Int(2)),
            ]),
            rec(&[("x", Value::Choice("a".into())), ("note", Value::Missing)]),
            Value::list(vec![rec(&[("x", Value::Int(1)), ("note", Value::Missing)])]),
        ];
        for s in &schemas {
            for v in &values {
                let fast = s.conform(v).map(|v| format!("{:?}", declared_only(s, &v)));
                let slow = s.read(&v.to_json()).map(|v| format!("{v:?}"));
                assert_eq!(fast, slow, "{} and {v:?}", s.describe());
            }
        }
    }

    #[test]
    fn conform_keeps_fields_the_type_does_not_declare() {
        let record = Schema::Record {
            name: "pair".into(),
            fields: vec![
                field("x", Schema::Integer, false),
                field("note", Schema::Text, true),
            ],
        };
        let extra = Value::list(vec![Value::Choice("a".into()), Value::Num(1.5)]);
        let v = Value::record(BTreeMap::from([
            ("x".to_string(), Value::Int(1)),
            ("extra".to_string(), extra.clone()),
        ]));
        let Value::Record(r) = record.conform(&v).unwrap() else {
            panic!()
        };
        assert_eq!(r.len(), 3);
        assert_eq!(r["note"], Value::Missing);
        assert!(matches!(&r["extra"], Value::List(l) if matches!(l[0], Value::Choice(_))));
        // A record that has every declared field is shared as it is.
        let full = Value::record(BTreeMap::from([
            ("x".to_string(), Value::Int(1)),
            ("note".to_string(), Value::Missing),
            ("extra".to_string(), extra),
        ]));
        let out = record.conform(&full).unwrap();
        let (Value::Record(a), Value::Record(b)) = (&full, &out) else {
            panic!()
        };
        assert!(Arc::ptr_eq(a, b));
        // The answers of the AI stay closed.
        let Value::Record(read) = record.read(&full.to_json()).unwrap() else {
            panic!()
        };
        assert_eq!(read.len(), 2);
    }

    #[test]
    fn conform_shares_a_value_that_has_the_shape() {
        let list = Value::list(vec![Value::Int(1), Value::Int(2)]);
        let out = Schema::List(Box::new(Schema::Integer))
            .conform(&list)
            .unwrap();
        let (Value::List(a), Value::List(b)) = (&list, &out) else {
            panic!()
        };
        assert!(Arc::ptr_eq(a, b));
    }

    #[test]
    fn tables_are_json_objects() {
        let s = Schema::Table(Box::new(Schema::List(Box::new(Schema::Integer))));
        assert_eq!(
            s.to_json_schema(),
            json!({"type": "object", "additionalProperties": {"type": "array", "items": {"type": "integer"}}})
        );
        let j = json!({"b": [2], "a": [1, 3]});
        let v = s.read(&j).unwrap();
        assert!(matches!(&v, Value::Table(t) if t.keys().eq(["a", "b"])));
        assert_eq!(v.to_json(), j);
        assert!(s.read(&json!({"a": ["x"]})).is_err());
        assert!(s.read(&json!([1])).is_err());
        // An object read without a type is a record; given to a flow where a
        // table is expected, it becomes one, and a table is kept as it is.
        let r = Value::from_json(&j);
        assert!(matches!(r, Value::Record(_)));
        let t = s.conform(&r).unwrap();
        assert!(matches!(t, Value::Table(_)));
        let again = s.conform(&t).unwrap();
        let (Value::Table(a), Value::Table(b)) = (&t, &again) else {
            panic!()
        };
        assert!(Arc::ptr_eq(a, b));
        // A table and a record with the same entries are not equal.
        assert_ne!(t, r);
    }

    #[test]
    fn parts_of_text_count_characters() {
        let t = Text::from("añb€c");
        assert_eq!(t.char_len(), 5);
        let p = t.chars_range(1, 4);
        assert_eq!((p.as_str(), p.char_len()), ("ñb€", 3));
        let q = p.chars_range(2, 9);
        assert_eq!((q.as_str(), q.char_len()), ("€", 1));
        assert_eq!(p.chars_range(3, 1).as_str(), "");
        let pieces = t.pieces(t.as_str().split('b'));
        let got: Vec<(&str, usize)> = pieces.iter().map(|x| (x.as_str(), x.char_len())).collect();
        assert_eq!(got, [("añ", 2), ("€c", 2)]);
        assert_eq!(pieces[1].chars_range(1, 2).as_str(), "c");
    }

    #[test]
    fn appending_never_changes_another_view() {
        let mut a = Text::from("ab");
        a.push_str("c");
        let b = a.clone();
        a.push_str("é");
        assert_eq!((a.as_str(), a.char_len()), ("abcé", 4));
        assert_eq!((b.as_str(), b.char_len()), ("abc", 3));
        let mut part = a.chars_range(1, 3);
        part.push_str("!");
        assert_eq!(part.as_str(), "bc!");
        assert_eq!(a.as_str(), "abcé");
        assert_eq!(a.chars_range(3, 4).as_str(), "é");
    }
}
