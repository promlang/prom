//! The operations of the typed engine on `dyn` values (`Inst::Dyn`):
//! today's runtime operations on `Value`s, with today's messages, as the
//! dynamic virtual machine does them (`super::super::vm`).

use super::super::code::TextFn;
use super::*;
use crate::runtime::tir::DynOp;

impl<'p> Runtime<'p, '_> {
    /// `dst = op(lists[args])`. What is given to the operation (spec/typed.md
    /// §4.6: the values of a record or list, both values of `with`, the
    /// destination of `add`, `set t[k]` and `remove` and the value they
    /// keep) is taken from its register; the rest is lent.
    pub(super) fn t_dyn(
        &mut self,
        _prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        op: DynOp,
        dst: Reg,
        args: u32,
    ) -> Result<(), Halt> {
        let tir = &fl.tir;
        let a = &tir.lists[args as usize];
        let text = |k: u32| tir.texts[k as usize].as_str();
        let lent = |k: usize| fl.value(fr, a[k]);
        // SAFETY: a `dyn` register given to the operation: its value is
        // the operation's now.
        let take = |k: usize| unsafe { std::ptr::read(fl.at(fr, a[k]) as *const Value) };
        let out = fl.at(fr, dst) as *mut Value;
        // SAFETY: `dst` is a `dyn` register that holds nothing (or, for the
        // statements that change it, whose value was taken first).
        let put = |v: Value| unsafe { std::ptr::write(out, v) };
        match op {
            DynOp::Field(k) => {
                let name = text(k);
                let v = match lent(0) {
                    Value::Record(r) => r.get(name).cloned().unwrap_or(Value::Missing),
                    Value::Missing => {
                        return Err(Halt::Error(format!(
                            "cannot read `.{name}` of a missing value"
                        )));
                    }
                    other => {
                        return Err(Halt::Error(format!(
                            "{} has no field `{name}`",
                            other.kind()
                        )));
                    }
                };
                put(v);
            }
            DynOp::Index => {
                let v = match lent(0) {
                    Value::Table(t) => {
                        let key = text_ref("table[...]", lent(1))?;
                        t.get(key.as_str()).cloned().unwrap_or(Value::Missing)
                    }
                    base => item(base, lent(1))?,
                };
                put(v);
            }
            DynOp::Has => {
                let key = text_ref("has", lent(1))?;
                let v = match lent(0) {
                    Value::Table(t) => t.contains_key(key.as_str()),
                    other => {
                        return Err(Halt::Error(format!(
                            "`has` needs a table, got {}",
                            other.kind()
                        )));
                    }
                };
                fl.set_bool(fr, dst, v);
            }
            DynOp::Add => {
                let (x, y) = (lent(0), lent(1));
                let v = match (x, y) {
                    (Value::Int(x), Value::Int(y)) => x
                        .checked_add(*y)
                        .map(Value::Int)
                        .ok_or_else(|| Halt::Error("number too large".into()))?,
                    _ => add(x.clone(), y)?,
                };
                put(v);
            }
            DynOp::Arith(op) => put(binary(op, lent(0), lent(1))?),
            DynOp::Neg => {
                let v = match lent(0) {
                    // The least integer has no opposite: too large, as `-`
                    // of two integers says.
                    Value::Int(n) => n
                        .checked_neg()
                        .map(Value::Int)
                        .ok_or_else(|| Halt::Error("number too large".into()))?,
                    Value::Num(n) => Value::Num(-n),
                    other => {
                        return Err(Halt::Error(format!(
                            "`-` needs a number, got {}",
                            other.kind()
                        )));
                    }
                };
                put(v);
            }
            DynOp::Cmp(op) => {
                let v = compare(op, lent(0), lent(1))?;
                fl.set_bool(fr, dst, v);
            }
            DynOp::In => {
                let (v, b) = (lent(0), lent(1));
                let found = match b {
                    Value::List(list) if !matches!(v, Value::List(_)) => list.contains(v),
                    other => other == v,
                };
                fl.set_bool(fr, dst, found);
            }
            DynOp::IsText(k) => {
                let v = is_text_of(lent(0), &tir.texts[k as usize]);
                fl.set_bool(fr, dst, v);
            }
            DynOp::IsMissing => {
                let v = matches!(lent(0), Value::Missing);
                fl.set_bool(fr, dst, v);
            }
            DynOp::Builtin(k) => {
                let values: Vec<&Value> = (0..a.len()).map(lent).collect();
                let v = self.dyn_builtin(text(k), &values)?;
                put(v);
            }
            DynOp::Record(k) => {
                let mut fields = std::collections::BTreeMap::new();
                for (i, &n) in tir.lists[k as usize].iter().enumerate() {
                    fields.insert(text(n).to_string(), take(i));
                }
                put(Value::record(fields));
            }
            DynOp::List => {
                let items = (0..a.len()).map(take).collect();
                put(Value::list(items));
            }
            DynOp::With(k) => {
                let (base, v) = (take(0), take(1));
                match base {
                    Value::Record(mut r) => {
                        r.insert(crate::value::name(text(k)), v);
                        put(Value::Record(r));
                    }
                    _ => return Err(Halt::Error("`with` needs a record".into())),
                }
            }
            DynOp::Push(k) => {
                // SAFETY: `dst` is given to `add`: taken here.
                let list = unsafe { std::ptr::read(out) };
                let v = take(0);
                match list {
                    Value::List(mut items) => {
                        Arc::make_mut(&mut items).push(v);
                        put(Value::List(items));
                    }
                    _ => return Err(Halt::Error(format!("`{}` is not a list", text(k)))),
                }
            }
            DynOp::SetEntry(k) => {
                // SAFETY: `dst` is given to `set t[k]`: taken here.
                let table = unsafe { std::ptr::read(out) };
                let v = take(1);
                let name = text(k);
                let key = text_ref("set ...[...] to", lent(0))?.clone();
                if matches!(v, Value::Missing) {
                    return Err(Halt::Error(format!(
                        "cannot keep `missing` in table `{name}` (key \"{key}\"); use `remove` to take a key out"
                    )));
                }
                match table {
                    Value::Table(mut t) => {
                        Arc::make_mut(&mut t).insert(key.compact(), v);
                        put(Value::Table(t));
                    }
                    _ => return Err(Halt::Error(format!("`{name}` is not a table"))),
                }
            }
            DynOp::Remove(k) => {
                // SAFETY: `dst` is given to `remove`: taken here.
                let table = unsafe { std::ptr::read(out) };
                let key = text_ref("remove ... from", lent(0))?.clone();
                match table {
                    Value::Table(mut t) => {
                        if t.contains_key(key.as_str()) {
                            Arc::make_mut(&mut t).remove(key.as_str());
                        }
                        put(Value::Table(t));
                    }
                    _ => return Err(Halt::Error(format!("`{}` is not a table", text(k)))),
                }
            }
        }
        Ok(())
    }

    /// A built-in by its name on `dyn` values, as the dynamic virtual
    /// machine runs it (`vm_builtin`, `text_builtin`).
    fn dyn_builtin(&self, name: &str, args: &[&Value]) -> Result<Value, Halt> {
        match (name, args) {
            ("count", [x]) => match x {
                Value::List(items) => Ok(Value::Int(items.len() as i64)),
                Value::Text(s) => Ok(Value::Int(s.char_len() as i64)),
                Value::Table(t) => Ok(Value::Int(t.len() as i64)),
                other => Err(Halt::Error(format!(
                    "`count` needs a list, text or a table, got {}",
                    other.kind()
                ))),
            },
            ("keys", [x]) => match x {
                Value::Table(t) => Ok(Value::list(
                    t.keys().map(|k| Value::Text(k.clone())).collect(),
                )),
                other => Err(Halt::Error(format!(
                    "`keys` needs a table, got {}",
                    other.kind()
                ))),
            },
            ("sum", [list, field]) => {
                let Value::List(items) = list else {
                    return Err(Halt::Error("`sum` needs a list".into()));
                };
                let field = text_ref("sum", field)?.as_str();
                let mut total = Value::Int(0);
                for it in items.iter() {
                    let v = match it {
                        Value::Record(r) => r.get(field).unwrap_or(&MISSING),
                        other => other,
                    };
                    total = arith(BinOp::Add, &total, v)?;
                }
                Ok(total)
            }
            ("read_file", [x]) => {
                let path = text_ref("read_file", x)?;
                read_project_file(self.p, path).map(Value::text)
            }
            ("first" | "last", [x]) => match x {
                Value::List(items) => {
                    let pick = if name == "first" {
                        items.first()
                    } else {
                        items.last()
                    };
                    pick.cloned().ok_or_else(|| {
                        Halt::Error(format!("`{name}` of an empty list: the list has no items"))
                    })
                }
                other => Err(Halt::Error(format!(
                    "`{name}` needs a list, got {}",
                    other.kind()
                ))),
            },
            ("part", [v, from, to]) => {
                let from = int_ref("part", from)?;
                let to = int_ref("part", to)?;
                let (skip, take) = part_range(from, to);
                match v {
                    Value::List(items) => Ok(Value::list(
                        items.iter().skip(skip).take(take).cloned().collect(),
                    )),
                    other => {
                        let t = text_ref("part", other)?;
                        Ok(Value::Text(t.chars_range(skip, skip.saturating_add(take))))
                    }
                }
            }
            ("item", [list, i]) => item(list, i),
            ("sort", [list, rest @ ..]) if rest.len() <= 1 => {
                let Value::List(items) = list else {
                    return Err(Halt::Error("`sort` needs a list".into()));
                };
                let field = match rest {
                    [f] => Some(text_ref("sort", f)?.as_str()),
                    _ => None,
                };
                sort(items, field).map(Value::list)
            }
            ("div" | "rem", [x, y]) => {
                let x = int_ref(name, x)?;
                let y = int_ref(name, y)?;
                div_rem(name, x, y)
            }
            _ => text_builtin(name, TextFn::of(name), args),
        }
    }
}
