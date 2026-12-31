//! Bridges (spec/typed.md §3.9, §5.3): how a flow lowered to TIR is
//! called from a flow with every value `dyn`, and how it calls a flow that runs
//! there. One per flow, made from its signature: the conversions of T3
//! (`FromDyn`, `ToDyn`, `adopt`) at its inputs and its result.

use super::super::Runtime;
use crate::decls::FlowSig;
use crate::typed::{Layouts, Typed, schema_of};
use crate::types::{Type, TypeId};
use crate::value::{Schema, Value};

/// The signature of a flow, with what a dynamic caller's values are
/// checked against.
#[derive(Clone, Debug)]
pub struct Bridge {
    pub flow: String,
    /// Each input: its name, its type, and the shape today's runtime
    /// checks a value given to it against (`vm_start`; `None` for a type
    /// with no check, as today).
    pub inputs: Box<[(String, TypeId, Option<Schema>)]>,
    pub gives: TypeId,
}

impl Bridge {
    /// `dynamic`: of the flow lowered with every value `dyn`, which checks
    /// its inputs itself (`DynOp::Input`).
    pub(crate) fn new(
        rt: &Runtime,
        at: crate::types::FlowAt,
        flow: &FlowSig,
        dynamic: bool,
    ) -> Bridge {
        let types = rt.checked_types();
        let dyn_type = types.find(&Type::Dyn).expect("`dyn` is in every table");
        let (inputs, gives) = match types.flow(at).filter(|_| !dynamic) {
            Some(ft) => (
                ft.inputs
                    .iter()
                    .map(|(n, t)| (n.clone(), *t, schema_of(rt, rt.p, types, *t)))
                    .collect(),
                ft.gives.unwrap_or(dyn_type),
            ),
            None => (
                flow.inputs
                    .iter()
                    .map(|i| (i.name.clone(), dyn_type, None))
                    .collect(),
                dyn_type,
            ),
        };
        Bridge {
            flow: flow.name.clone(),
            inputs,
            gives,
        }
    }

    /// A dynamic caller runs the flow: the values it gives (by input, in
    /// order; `None` for an input given no value) are checked as
    /// `vm_start` checks them, with its messages, and made typed.
    pub fn enter<'l>(
        &self,
        layouts: &'l Layouts,
        given: &[Option<Value>],
    ) -> Result<Vec<Typed<'l>>, String> {
        for ((name, ..), v) in self.inputs.iter().zip(given) {
            if v.is_none() {
                return Err(format!("flow `{}` needs input `{name}`", self.flow));
            }
        }
        self.inputs
            .iter()
            .zip(given)
            .map(|((name, ty, schema), v)| {
                let v = v.as_ref().expect("checked above");
                layouts.from_dyn_input(name, *ty, v, schema.as_ref())
            })
            .collect()
    }

    /// What the flow gives, back to its dynamic caller.
    pub fn leave(&self, result: &Typed) -> Value {
        result.to_dyn()
    }

    /// A typed caller runs the flow with every value `dyn`: the values it
    /// gives, as `Value`s.
    pub fn call_out(&self, args: &[Typed]) -> Vec<Value> {
        args.iter().map(|a| a.to_dyn()).collect()
    }

    /// What the flow gave with every value `dyn`, typed: adopted (a value
    /// of another type is an error, never undefined behaviour).
    pub fn back<'l>(&self, layouts: &'l Layouts, v: &Value) -> Result<Typed<'l>, String> {
        layouts
            .adopt(self.gives, v)
            .map_err(|e| format!("flow `{}` gave a value of another type: {e}", self.flow))
    }
}
