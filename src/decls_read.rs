//! A module's declarations ([`ModuleDecls`]) read from the tree the
//! parser written in prom gives (`parser.read_of`, the `prom ast` format of
//! spec/ast.md): what run time takes of a file (spec/typed.md §6.78,
//! §6.97). The flows' bodies are not read but for the names of the
//! questions they ask, and no place is: lowering is `selfhost/lower.prom`'s,
//! which reads the parser's trees itself.

use crate::decls::*;
use crate::types::Keys;
use crate::value::Value;

type R<T> = Result<T, String>;

/// The declarations of the file whose tree is `tree` (a `file` node), one
/// for each of its declarations, in order; why not, when it is not such a
/// tree (never for a tree of the prom parser, but for a file with syntax
/// errors it could not read whole).
pub fn read(tree: &Value) -> R<ModuleDecls> {
    let decls = list(tree, "declarations")?
        .iter()
        .enumerate()
        .map(|(at, d)| decl(at, d))
        .collect::<R<Vec<_>>>()?;
    Ok(ModuleDecls { decls })
}

fn decl(at: usize, n: &Value) -> R<Decl> {
    Ok(match str_field(n, "kind")? {
        "use" => {
            let path = str_field(n, "path")?;
            let last = path.rsplit('/').next().unwrap_or(path);
            Decl::Use(UseLink {
                path: path.to_string(),
                local: opt_str(n, "alias")?.unwrap_or(last).to_string(),
            })
        }
        "record_type" => Decl::Record(RecordShape {
            name: str_field(n, "name")?.to_string(),
            fields: fields(list(n, "fields")?)?,
        }),
        "choice_type" => Decl::Choice(ChoiceShape {
            name: str_field(n, "name")?.to_string(),
            options: list(n, "options")?
                .iter()
                .map(|o| {
                    Ok(OptionShape {
                        name: str_field(o, "name")?.to_string(),
                        desc: opt_str(o, "description")?.map(String::from),
                        fields: match field(o, "fields")? {
                            Value::Missing => None,
                            f => Some(fields(as_list(f)?)?),
                        },
                    })
                })
                .collect::<R<_>>()?,
        }),
        "knowledge" => Decl::Knowledge(KnowledgeLink {
            name: str_field(n, "name")?.to_string(),
            path: str_field(n, "path")?.to_string(),
        }),
        "flow" => {
            let inputs = list(n, "inputs")?
                .iter()
                .map(|i| {
                    let name = str_field(i, "name")?.to_string();
                    // An input without a type has the type of its name.
                    let ty = match field(i, "type")? {
                        Value::Missing => TypeName::Named(vec![name.clone()]),
                        t => type_name(t)?,
                    };
                    Ok(InputSig { name, ty })
                })
                .collect::<R<_>>()?;
            let mut asks = vec![];
            ask_names(as_list(field(n, "body")?)?, &mut asks)?;
            Decl::Flow(FlowSig {
                decl: at,
                name: str_field(n, "name")?.to_string(),
                inputs,
                gives: match field(n, "gives")? {
                    Value::Missing => None,
                    t => Some(type_name(t)?),
                },
                gives_optional: bool_field(n, "gives_optional")?,
                asks,
            })
        }
        "test" => Decl::Test(test(n)?),
        k => return Err(format!("a declaration of an unknown kind `{k}`")),
    })
}

fn fields(fields: &[Value]) -> R<Vec<FieldShape>> {
    fields
        .iter()
        .map(|f| {
            Ok(FieldShape {
                name: str_field(f, "name")?.to_string(),
                ty: type_name(field(f, "type")?)?,
                optional: bool_field(f, "optional")?,
                desc: opt_str(f, "description")?.map(String::from),
            })
        })
        .collect()
}

/// The type a type node names, its names as dotted parts.
pub fn type_name(t: &Value) -> R<TypeName> {
    Ok(match str_field(t, "kind")? {
        "named_type" => TypeName::Named(dotted(str_field(t, "name")?)),
        "yes_no_type" => TypeName::YesNo,
        "list_type" => TypeName::List(Box::new(type_name(field(t, "item")?)?)),
        "table_type" => TypeName::Table(Box::new(type_name(field(t, "item")?)?), keys_of(t)),
        "outcome_type" => TypeName::Outcome(Box::new(type_name(field(t, "item")?)?)),
        // `channel of X`, `task of X`, `shared cell of X` (spec/system.md
        // §12): `dyn` values, whose item the checker alone looks at.
        "handle_type" => TypeName::Named(vec![format!("{} of", str_field(t, "handle")?)]),
        "one_of_type" => TypeName::OneOf(
            list(t, "options")?
                .iter()
                .map(|o| as_str(o).map(String::from).ok_or("an option is not a text"))
                .collect::<Result<_, _>>()?,
        ),
        k => return Err(format!("a type of an unknown kind `{k}`")),
    })
}

/// The names of the questions `stmts` ask, in the order they are written:
/// in the blocks of `if`, `when`, the loops and `together` too.
fn ask_names(stmts: &[Value], out: &mut Vec<String>) -> R<()> {
    for s in stmts {
        let block = |name: &str, out: &mut Vec<String>| -> R<()> {
            match field(s, name)? {
                Value::Missing => Ok(()),
                b => ask_names(as_list(b)?, out),
            }
        };
        match str_field(s, "kind")? {
            "ask" => out.push(str_field(s, "name")?.to_string()),
            "if" => {
                block("body", out)?;
                block("else_body", out)?;
            }
            "when" => {
                for arm in list(s, "arms")? {
                    ask_names(list(arm, "body")?, out)?;
                }
                block("otherwise_body", out)?;
            }
            "for_each" | "for_range" | "repeat_while" => block("body", out)?,
            "together" => block("branches", out)?,
            _ => {}
        }
    }
    Ok(())
}

fn test(n: &Value) -> R<TestCase> {
    let named = |n: &Value| -> R<(String, Lit)> {
        Ok((str_field(n, "name")?.to_string(), lit(field(n, "value")?)?))
    };
    let expect = match field(n, "expectation")? {
        Value::Missing => None,
        x => Some(match str_field(x, "kind")? {
            "expect_steps" => Expect::Steps(
                list(x, "steps")?
                    .iter()
                    .map(|s| as_str(s).map(dotted).ok_or("a step is not a text"))
                    .collect::<Result<_, _>>()?,
            ),
            "expect_stop" => Expect::Stop(lit(field(x, "message")?)?),
            k => return Err(format!("an expectation of an unknown kind `{k}`")),
        }),
    };
    Ok(TestCase {
        name: str_field(n, "name")?.to_string(),
        flow: opt_str(n, "flow_name")?.map(String::from),
        inputs: list(n, "inputs")?.iter().map(named).collect::<R<_>>()?,
        pretends: list(n, "pretends")?
            .iter()
            .map(|p| {
                Ok(PretendLine {
                    target: dotted(str_field(p, "target")?),
                    values: list(p, "values")?.iter().map(lit).collect::<R<_>>()?,
                })
            })
            .collect::<R<_>>()?,
        expect,
        expect_result: match field(n, "result")? {
            Value::Missing => None,
            r => Some(lit(field(r, "value")?)?),
        },
    })
}

/// A value written in a test, as written: tests hold plain values only.
fn lit(e: &Value) -> R<Lit> {
    Ok(match str_field(e, "kind")? {
        "integer" => match field(e, "value")? {
            Value::Int(n) => Lit::Int(*n),
            _ => return Err("an integer that is not one".into()),
        },
        "number" => Lit::Float(
            field(e, "value")?
                .as_f64()
                .ok_or("a number that is not one")?,
        ),
        "text" => Lit::Str(str_field(e, "value")?.to_string()),
        "yes_no" => Lit::Bool(bool_field(e, "value")?),
        "missing" => Lit::Missing,
        "name" => Lit::Name(str_field(e, "name")?.to_string()),
        "unary" if str_field(e, "op")? == "-" => Lit::Neg(Box::new(lit(field(e, "value")?)?)),
        "list" => Lit::List(list(e, "items")?.iter().map(lit).collect::<R<_>>()?),
        "record" => Lit::Record {
            ty: opt_str(e, "type")?.map(dotted),
            fields: list(e, "fields")?
                .iter()
                .map(|f| Ok((str_field(f, "name")?.to_string(), lit(field(f, "value")?)?)))
                .collect::<R<_>>()?,
        },
        // `node.done`: a name and its fields, as dotted parts.
        "field" => match path(e)? {
            Some(parts) => Lit::Path(parts),
            None => Lit::Other,
        },
        _ => Lit::Other,
    })
}

/// `a.b.c` (or `c of b of a`) as its names, when the value is only a name
/// and fields of it.
fn path(e: &Value) -> R<Option<Vec<String>>> {
    Ok(match str_field(e, "kind")? {
        "name" => Some(vec![str_field(e, "name")?.to_string()]),
        "field" => match path(field(e, "value")?)? {
            Some(mut parts) => {
                parts.push(str_field(e, "name")?.to_string());
                Some(parts)
            }
            None => None,
        },
        _ => None,
    })
}

fn dotted(name: &str) -> Vec<String> {
    name.split('.').map(String::from).collect()
}

/// What a `table_type` is keyed by: `by_integer`, which a tree read by a
/// parser older than it (a seed's) does not have.
fn keys_of(n: &Value) -> Keys {
    match get(n, "by_integer") {
        Some(Value::Bool(true)) => Keys::Integer,
        _ => Keys::Text,
    }
}

fn get<'v>(n: &'v Value, name: &str) -> Option<&'v Value> {
    match n {
        Value::Record(r) => r.get(name),
        _ => None,
    }
}

fn as_str(v: &Value) -> Option<&str> {
    match v {
        Value::Text(t) | Value::Choice(t) => Some(t.as_str()),
        _ => None,
    }
}

fn field<'v>(n: &'v Value, name: &str) -> R<&'v Value> {
    get(n, name).ok_or_else(|| {
        format!(
            "a `{}` node has no `{name}`",
            get(n, "kind").and_then(as_str).unwrap_or("?")
        )
    })
}

fn str_field<'v>(n: &'v Value, name: &str) -> R<&'v str> {
    as_str(field(n, name)?).ok_or_else(|| format!("`{name}` is not a text"))
}

fn opt_str<'v>(n: &'v Value, name: &str) -> R<Option<&'v str>> {
    match field(n, name)? {
        Value::Missing => Ok(None),
        v => as_str(v)
            .map(Some)
            .ok_or_else(|| format!("`{name}` is not a text")),
    }
}

fn bool_field(n: &Value, name: &str) -> R<bool> {
    match field(n, name)? {
        Value::Bool(b) => Ok(*b),
        _ => Err(format!("`{name}` is not yes or no")),
    }
}

fn as_list(v: &Value) -> R<&[Value]> {
    match v {
        Value::List(items) => Ok(&items[..]),
        _ => Err("a list was expected".to_string()),
    }
}

fn list<'v>(n: &'v Value, name: &str) -> R<&'v [Value]> {
    as_list(field(n, name)?)
}
