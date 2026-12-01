//! Runtime values, answer schemas, and their JSON forms.

use serde_json::{Map, Value as Json, json};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Clone, Debug)]
pub enum Value {
    Text(String),
    Int(i64),
    Num(f64),
    Bool(bool),
    Missing,
    List(Vec<Value>),
    Record(BTreeMap<String, Value>),
    /// One answer of a choice, like `billing`.
    Choice(String),
}

impl Value {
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
        }
    }

    pub fn to_json(&self) -> Json {
        match self {
            Value::Text(s) | Value::Choice(s) => Json::String(s.clone()),
            Value::Int(n) => json!(n),
            Value::Num(n) => json!(n),
            Value::Bool(b) => Json::Bool(*b),
            Value::Missing => Json::Null,
            Value::List(items) => Json::Array(items.iter().map(Value::to_json).collect()),
            Value::Record(fields) => Json::Object(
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
            Json::String(s) => Value::Text(s.clone()),
            Json::Array(a) => Value::List(a.iter().map(Value::from_json).collect()),
            Json::Object(o) => Value::Record(
                o.iter()
                    .map(|(k, v)| (k.clone(), Value::from_json(v)))
                    .collect(),
            ),
        }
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

    /// Read an answer in this shape, rejecting anything else.
    pub fn read(&self, j: &Json) -> Result<Value, String> {
        match (self, j) {
            (Schema::Any, _) => Ok(Value::from_json(j)),
            (Schema::Text, Json::String(s)) => Ok(Value::Text(s.clone())),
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
                .map(Value::List),
            (Schema::Choice { options, .. }, Json::String(s)) => {
                if options.iter().any(|(n, _)| n == s) {
                    Ok(Value::Choice(s.clone()))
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
                Ok(Value::Record(out))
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
}
