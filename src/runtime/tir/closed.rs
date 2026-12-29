//! Closed record types (spec/typed.md §3.5, §6.35): the record types no
//! value of which ever holds a field its type does not declare, the whole
//! program considered. Such a type needs no `extra` word.
//!
//! A typed value gets extra fields in two ways only, inside a typed
//! program: made of a `Value` (`FromDyn`, what a flow with every value `dyn`
//! gives), or widened from a value of another record type that has more
//! fields, or has extra fields itself (`Convert` with [`Conv::Widen`]).
//! Every other instruction makes a record of its declared fields (`Record`,
//! `extra` null), or keeps the value it was given at its very type (the
//! verifier checks that `Copy`, `Move`, `With`, `Push`, `List`, the fields
//! of `Record`, calls and `Ret` give each value at the type it is wanted
//! at; the kernel functions give values of their arguments' types).
//!
//! So a record type is open when a value made of a `Value` can be of it,
//! at any depth (the type of a `FromDyn`, or what a flow on the dynamic
//! engine gives, and every record type inside those: in fields, items,
//! optional values and the options of choices with fields), or when a
//! value of another record type that has a field it does not declare, or
//! that is open, is widened to it (at any depth of the widening: the
//! fields of the records widened, the items of lists and tables widened).
//! Every other record type is closed.
//!
//! The values a run is given from outside (its inputs: `prom run`, tests,
//! `prom serve`, a flow with every value `dyn` running a typed one, the
//! selfhost programs' trees) do not open a type: a value given there that
//! holds a field a closed type does not declare cannot be made typed
//! (`typed::mem::CLOSED`), and the run then runs with every value `dyn`,
//! which gives the same result (`Runtime::typed_run`).

use super::{Conv, Inst, Tir};
use crate::types::{Type, TypeId, Types};

/// Which record types of `types` are closed, by [`TypeId`], for the
/// program of flows `tirs` (every flow of the project, flows run in place
/// already put in place); `dynamic` says which of them run on the dynamic
/// engine (in the order of `tirs`).
pub(crate) fn closed_records(types: &Types, tirs: &[Tir], dynamic: &[bool]) -> Vec<bool> {
    let mut a = Analysis {
        types,
        open: vec![false; types.len()],
    };
    let by_decl: std::collections::HashMap<(usize, usize), usize> = tirs
        .iter()
        .enumerate()
        .map(|(k, t)| ((t.module, t.decl), k))
        .collect();
    let mut widened: Vec<(TypeId, TypeId)> = vec![];
    for (t, &runs_dynamic) in tirs.iter().zip(dynamic) {
        if runs_dynamic {
            // What it gives its typed callers is made of a `Value`.
            a.open_all(t.gives);
        }
        for b in &t.blocks {
            for i in &b.code {
                match *i {
                    Inst::FromDyn { dst, .. } => a.open_all(t.ty(dst)),
                    Inst::Convert {
                        dst,
                        src,
                        how: Conv::Widen,
                        ..
                    } => widened.push((t.ty(src), t.ty(dst))),
                    Inst::Call { call, .. } => {
                        // A callee not of the project (never: the verifier
                        // and `keep` check calls) is taken as dynamic.
                        let c = &t.calls[call as usize];
                        let callee = by_decl.get(&(c.module, c.decl));
                        if callee.is_none_or(|&k| dynamic.get(k).copied().unwrap_or(true)) {
                            a.open_all(c.gives);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    widened.sort_unstable_by_key(|(x, y)| (x.0, y.0));
    widened.dedup();
    // Until nothing more is opened: a type opened may be widened to
    // another.
    loop {
        let before = a.open.iter().filter(|&&o| o).count();
        for &(x, y) in &widened {
            a.widen(x, y, &mut vec![]);
        }
        if a.open.iter().filter(|&&o| o).count() == before {
            break;
        }
    }
    (0..types.len())
        .map(|i| {
            let t = TypeId(i as u32);
            is_record(types, t) && !a.open[i]
        })
        .collect()
}

struct Analysis<'t> {
    types: &'t Types,
    open: Vec<bool>,
}

fn is_record(types: &Types, t: TypeId) -> bool {
    matches!(
        types.get(t),
        Type::Record { .. } | Type::Builtin(_) | Type::Structural(_)
    )
}

/// The fields of record type `t`: name and type.
fn fields(types: &Types, t: TypeId) -> Vec<(&str, TypeId)> {
    match types.get(t) {
        Type::Record { .. } | Type::Builtin(_) => types
            .fields(t)
            .map(|f| f.iter().map(|(n, t, _)| (n.as_str(), *t)).collect())
            .unwrap_or_default(),
        Type::Structural(f) => f.iter().map(|(n, t)| (n.as_str(), *t)).collect(),
        _ => vec![],
    }
}

impl Analysis<'_> {
    /// Opens every record type a value of `t` may hold, `t` too.
    fn open_all(&mut self, t: TypeId) {
        let mut seen = vec![false; self.types.len()];
        let mut todo = vec![t];
        while let Some(t) = todo.pop() {
            if std::mem::replace(&mut seen[t.0 as usize], true) {
                continue;
            }
            match self.types.get(t) {
                Type::Record { .. } | Type::Builtin(_) | Type::Structural(_) => {
                    self.open[t.0 as usize] = true;
                    todo.extend(fields(self.types, t).into_iter().map(|(_, f)| f));
                }
                Type::List(i) | Type::Table(i, _) | Type::Optional(i) => todo.push(*i),
                Type::Choice { .. } | Type::Outcome(_) => {
                    for (_, f) in self.types.variant(t).unwrap_or_default() {
                        todo.extend(f.iter().map(|(_, t, _)| *t));
                    }
                }
                Type::Dyn
                | Type::Integer
                | Type::Number
                | Type::YesNo
                | Type::Text
                | Type::Bytes
                | Type::Missing
                | Type::Nothing => {}
            }
        }
    }

    /// A value of `a` widened to `b` (as `widen_copy` and `FromDyn` of its
    /// `ToDyn` make it): opens the record types of `b` that may get extra
    /// fields from it.
    fn widen(&mut self, a: TypeId, b: TypeId, seen: &mut Vec<(TypeId, TypeId)>) {
        if a == b || seen.contains(&(a, b)) {
            return;
        }
        seen.push((a, b));
        match (self.types.get(a), self.types.get(b)) {
            // No value of it holds a record (`missing`, the items of `[]`).
            (Type::Missing | Type::Nothing, _) => {}
            (
                Type::Record { .. } | Type::Builtin(_) | Type::Structural(_),
                Type::Record { .. } | Type::Builtin(_) | Type::Structural(_),
            ) => {
                let (have, want) = (fields(self.types, a), fields(self.types, b));
                if self.open[a.0 as usize]
                    || have.iter().any(|(n, _)| !want.iter().any(|(m, _)| m == n))
                {
                    self.open[b.0 as usize] = true;
                }
                for (n, x) in have {
                    if let Some(&(_, y)) = want.iter().find(|(m, _)| *m == n) {
                        self.widen(x, y, seen);
                    }
                }
            }
            (Type::List(x), Type::List(y))
            | (Type::Table(x, _), Type::Table(y, _))
            | (Type::Optional(x), Type::Optional(y)) => self.widen(*x, *y, seen),
            (_, Type::Optional(y)) => self.widen(a, *y, seen),
            // No record inside: nothing to open.
            (
                _,
                Type::Dyn | Type::Integer | Type::Number | Type::YesNo | Type::Text | Type::Bytes,
            )
            | (_, Type::Missing | Type::Nothing) => {}
            (Type::Choice { .. }, Type::Choice { .. })
                if self.types.variant(a).is_none() && self.types.variant(b).is_none() => {}
            // Anything else (a choice with fields): whatever `b` holds may come from a `Value`.
            _ => self.open_all(b),
        }
    }
}
