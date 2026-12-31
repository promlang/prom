//! The operations of the typed engine on `dyn` values (`Inst::Dyn`):
//! the runtime operations on `Value`s, with their messages, as the dynamic
//! virtual machine did them until prom 0.17; a flow lowered with every
//! value `dyn` (spec/typed.md §6.74) runs on these alone.

use super::super::text_fn::TextFn;
use super::*;
use crate::runtime::tir::DynOp;

impl<'p> Runtime<'p, '_> {
    /// `dst = op(lists[args])`. What is given to the operation (spec/typed.md
    /// §4.6: the values of a record or list, both values of `with`, the
    /// destination of `add`, `set t[k]` and `remove` and the value they
    /// keep) is taken from its register; the rest is lent. Never put in
    /// place in `t_exec`, which runs it (`Op::Dyn`): its size there would
    /// slow every typed flow (measured, spec/typed.md §6.74).
    #[inline(never)]
    pub(super) fn t_dyn(
        &mut self,
        prog: &'p Program,
        fl: &'p Flow,
        fr: *mut u8,
        op: DynOp,
        dst: Reg,
        args: u32,
    ) -> Result<(), Halt> {
        let a = &fl.lists()[args as usize];
        let text = |k: u32| fl.texts()[k as usize].as_str();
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
                    // `input of p`, `output of p`, `errors of p` (spec/
                    // system.md §10.2).
                    Value::Process(p) => match crate::runtime::process::field(p, name) {
                        Some(v) => v,
                        None => return Err(Halt::Error(says::no_field("process", name))),
                    },
                    Value::Missing => {
                        return Err(Halt::Error(says::field_of_missing(name)));
                    }
                    other => {
                        return Err(Halt::Error(says::no_field(other.kind(), name)));
                    }
                };
                put(v);
            }
            DynOp::Index => {
                let v = match lent(0) {
                    Value::Table(t) => {
                        let key = table_key_ref("table[...]", t, lent(1))?;
                        t.get(key.as_str()).cloned().unwrap_or(Value::Missing)
                    }
                    base => item(base, lent(1))?,
                };
                put(v);
            }
            DynOp::Has => {
                let v = match lent(0) {
                    Value::Table(t) => t.contains_key(table_key_ref("has", t, lent(1))?.as_str()),
                    other => {
                        return Err(Halt::Error(says::works_on("has", "a table", other.kind())));
                    }
                };
                fl.set_bool(fr, dst, v);
            }
            DynOp::Add => {
                let (x, y) = (lent(0), lent(1));
                let v = match (x, y) {
                    (Value::Int(x), Value::Int(y)) => {
                        x.checked_add(*y).map(Value::Int).ok_or_else(too_large)?
                    }
                    _ => add(x.clone(), y)?,
                };
                put(v);
            }
            DynOp::Arith(op) => put(binary(op, lent(0), lent(1))?),
            DynOp::Neg => {
                let v = match lent(0) {
                    // The least integer has no opposite: too large, as `-`
                    // of two integers says.
                    Value::Int(n) => n.checked_neg().map(Value::Int).ok_or_else(too_large)?,
                    Value::Num(n) => Value::Num(-n),
                    other => {
                        return Err(Halt::Error(says::works_on("-", "a number", other.kind())));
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
                let v = is_text_of(lent(0), &fl.texts()[k as usize]);
                fl.set_bool(fr, dst, v);
            }
            DynOp::IsMissing => {
                let v = matches!(lent(0), Value::Missing);
                fl.set_bool(fr, dst, v);
            }
            DynOp::Builtin(k) => {
                let values: Vec<&Value> = (0..a.len()).map(lent).collect();
                let v = match (text(k), values.as_slice()) {
                    // `start run f with ...` (spec/system.md §12.3): the
                    // flow, then its inputs; on a line of its own, the
                    // flow's tasks first.
                    ("start run", [target, inputs @ ..]) => self.start_task(None, target, inputs),
                    ("start run in", [group, target, inputs @ ..]) => {
                        self.start_task(Some(group), target, inputs)
                    }
                    (name, _) => self.dyn_builtin(name, &values),
                };
                self.trace.extend(crate::runtime::tasks::take_trace());
                put(v?);
            }
            DynOp::Record(k) => {
                // Each value straight to its field, the names in order,
                // made once (as the dynamic virtual machine did).
                let layout = record_layout(prog, fl, k);
                let mut r = crate::value::Record::with_capacity(layout.len());
                if layout.len() == a.len() {
                    for (name, i) in layout.iter() {
                        r.push_last(name.clone(), take(*i as usize));
                    }
                } else {
                    // A name given twice: the last value is kept.
                    let mut values: Vec<Option<Value>> =
                        (0..a.len()).map(|i| Some(take(i))).collect();
                    for (name, i) in layout.iter() {
                        let v = values[*i as usize].take().expect("a value once");
                        r.push_last(name.clone(), v);
                    }
                }
                put(Value::Record(r));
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
                    // `add b to buf` (spec/system.md §5.4): in place when
                    // `buf` is held once.
                    Value::Bytes(b) => match &v {
                        Value::Bytes(more) => put(Value::Bytes(b.concat_taken(more))),
                        other => {
                            return Err(Halt::Error(says::works_on(
                                "add ... to",
                                "bytes",
                                other.kind(),
                            )));
                        }
                    },
                    _ => return Err(Halt::Error(format!("`{}` is not a list", text(k)))),
                }
            }
            DynOp::SetEntry(k) => {
                // SAFETY: `dst` is given to `set t[k]`: taken here.
                let table = unsafe { std::ptr::read(out) };
                let v = take(1);
                let name = text(k);
                match table {
                    Value::Table(mut t) => {
                        let key = table_key_ref("set ...[...] to", &t, lent(0))?;
                        if matches!(v, Value::Missing) {
                            let shown = match t.is_ints() {
                                true => key.as_str().to_string(),
                                false => format!("\"{}\"", key.as_str()),
                            };
                            return Err(Halt::Error(says::missing_in_table(name, &shown)));
                        }
                        Arc::make_mut(&mut t).insert(key.compact(), v);
                        put(Value::Table(t));
                    }
                    _ => return Err(Halt::Error(format!("`{name}` is not a table"))),
                }
            }
            DynOp::Input(k) => {
                // SAFETY: `dst` is the input, given to the check: taken here.
                let v = unsafe { std::ptr::read(out) };
                let (name, schema, key) = &self.input_shapes(prog, fl)[k as usize];
                // A value of the input's shape as it is, or that remembers
                // having it, is kept as it is (what `conform` would give).
                let as_is = match (schema, &v) {
                    (Schema::Text, Value::Text(_))
                    | (Schema::Integer, Value::Int(_))
                    | (Schema::Bool, Value::Bool(_))
                    | (Schema::Bytes, Value::Bytes(_)) => true,
                    (_, v) => key.is_some_and(|k| v.has_shape(k)),
                };
                if as_is {
                    put(v);
                    return Ok(());
                }
                match schema.conform(&v) {
                    Ok(typed) => {
                        if let Some(k) = key {
                            typed.set_shape(*k);
                        }
                        put(typed);
                    }
                    Err(e) => return Err(Halt::Error(format!("input `{name}`: {e}"))),
                }
            }
            DynOp::Remove(k) => {
                // SAFETY: `dst` is given to `remove`: taken here.
                let table = unsafe { std::ptr::read(out) };
                match table {
                    Value::Table(mut t) => {
                        let key = table_key_ref("remove ... from", &t, lent(0))?;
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
        if let Some(r) = crate::runtime::system::dyn_call(self.p, name, args) {
            return r;
        }
        // Raw memory and calls to C (spec/system.md §14).
        if name.ends_with(" at address")
            || name == "address of"
            || crate::runtime::raw::Raw::of_name(name).is_some()
        {
            // Where the value in the register keeps its bytes: a copy of a
            // text or bytes kept in place would have them elsewhere.
            if let ("address of", [v]) = (name, args) {
                return crate::runtime::raw::dyn_call(name, std::slice::from_ref(*v))
                    .unwrap_or_else(|| Ok(Value::Missing))
                    .map_err(Halt::Error);
            }
            let owned: Vec<Value> = args.iter().map(|v| (*v).clone()).collect();
            if let Some(r) = crate::runtime::raw::dyn_call(name, &owned) {
                return r.map_err(Halt::Error);
            }
            if name.ends_with(" at address") && matches!(owned.last(), Some(Value::Text(_))) {
                let store = name.starts_with("set ");
                return crate::runtime::raw::dyn_record(store, &owned).map_err(Halt::Error);
            }
        }
        match (name, args) {
            ("count", [x]) => match x {
                Value::List(items) => Ok(Value::Int(items.len() as i64)),
                Value::Text(s) => Ok(Value::Int(s.char_len() as i64)),
                Value::Table(t) => Ok(Value::Int(t.len() as i64)),
                Value::Bytes(b) => Ok(Value::Int(b.len() as i64)),
                other => Err(Halt::Error(says::works_on(
                    "count",
                    "a list, text, bytes or a table",
                    other.kind(),
                ))),
            },
            // `set item i of xs to v` on a `dyn` list: a copy with item
            // `i` replaced, which the statement sets `xs` to.
            ("set item", [i, list, v]) => {
                let Value::List(items) = list else {
                    return Err(Halt::Error(says::works_on(
                        "set item i of",
                        "a list",
                        list.kind(),
                    )));
                };
                let i = crate::runtime::int_ref("set item i of", i)?;
                if i < 1 || i as u64 > items.len() as u64 {
                    return Err(Halt::Error(says::no_item(i, items.len())));
                }
                let mut items = items.clone();
                Arc::make_mut(&mut items)[(i - 1) as usize] = (*v).clone();
                Ok(Value::List(items))
            }
            ("keys", [x]) => match x {
                Value::Table(t) if t.is_ints() => Ok(Value::list(
                    t.keys()
                        .map(|k| Value::Int(crate::value::Entries::key_int(k)))
                        .collect(),
                )),
                Value::Table(t) => Ok(Value::list(
                    t.keys().map(|k| Value::Text(k.clone())).collect(),
                )),
                other => Err(Halt::Error(says::works_on("keys", "a table", other.kind()))),
            },
            ("sum", [list, field]) => {
                let Value::List(items) = list else {
                    return Err(Halt::Error(says::works_on("sum", "a list", list.kind())));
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
                text_ref("read_file", x)?;
                crate::runtime::system::call(
                    self.p,
                    crate::runtime::system::Op::ReadFile,
                    false,
                    &[(*x).clone()],
                )
            }
            ("first" | "last", [x]) => match x {
                Value::List(items) => {
                    let pick = if name == "first" {
                        items.first()
                    } else {
                        items.last()
                    };
                    pick.cloned()
                        .ok_or_else(|| Halt::Error(says::empty_list(name)))
                }
                other => Err(Halt::Error(says::works_on(name, "a list", other.kind()))),
            },
            ("part", [v, from, to]) => {
                let from = int_ref("part", from)?;
                let to = int_ref("part", to)?;
                let (skip, take) = part_range(from, to);
                match v {
                    Value::List(items) => Ok(Value::list(
                        items.iter().skip(skip).take(take).cloned().collect(),
                    )),
                    Value::Text(t) => {
                        Ok(Value::Text(t.chars_range(skip, skip.saturating_add(take))))
                    }
                    other => Err(not_part(other)),
                }
            }
            ("item", [list, i]) => item(list, i),
            ("sort", [list, rest @ ..]) if rest.len() <= 1 => {
                let Value::List(items) = list else {
                    return Err(Halt::Error(says::works_on("sort", "a list", list.kind())));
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
            _ => match crate::runtime::bytes::dyn_call(name, args) {
                Some(r) => r.map_err(Halt::Error),
                None => text_builtin(name, TextFn::of(name), args),
            },
        }
    }
}

/// The fields of the records `DynOp::Record(k)` of flow `fl` makes: each
/// name once, in order, with the place of its value among those given (the
/// last of a name given twice), made the first time
/// ([`super::DynParts::records`]).
fn record_layout<'f>(prog: &'f Program, fl: &Flow, k: u32) -> &'f [(crate::value::Name, u32)] {
    let all = prog.dyn_parts(fl).records.get_or_init(|| {
        let mut out: Vec<RecordLayout> = vec![];
        for b in fl.tir.blocks.iter() {
            for inst in b.code.iter() {
                let Inst::Dyn {
                    op: DynOp::Record(k),
                    ..
                } = inst
                else {
                    continue;
                };
                if out.iter().any(|(j, _)| j == k) {
                    continue;
                }
                let mut names = std::collections::BTreeMap::new();
                for (i, &n) in fl.lists()[*k as usize].iter().enumerate() {
                    names.insert(fl.texts()[n as usize].as_str(), i as u32);
                }
                let layout = names
                    .into_iter()
                    .map(|(n, i)| (crate::value::data_name(n), i))
                    .collect();
                out.push((*k, layout));
            }
        }
        out.sort_by_key(|(k, _)| *k);
        out.into()
    });
    let at = all
        .binary_search_by_key(&k, |(j, _)| *j)
        .expect("a record the flow makes");
    &all[at].1
}
