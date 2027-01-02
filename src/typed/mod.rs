//! Typed values (spec/typed.md §3, M9 T3): the layout of every type of a
//! project, and the two conversions between typed memory and today's
//! [`Value`]s.
//!
//! - [`Layouts`] gives each [`TypeId`] of a project's [`Types`] a fixed
//!   layout: its size, alignment, the offsets of its parts, where its
//!   counted pointers are, how `missing` is told apart in `T, optional`,
//!   and whether a record is kept in place or boxed ([`layout`]).
//! - Copy, drop and compare are driven by those tables (`mem`), the same
//!   for every type; generated code will do the same work at the same
//!   offsets.
//! - `ToDyn` ([`Typed::to_dyn`]) and `FromDyn` ([`Layouts::from_dyn`],
//!   with today's checks of outside values and their messages, and
//!   [`Layouts::adopt`], for values known to have the type) are the only
//!   code that knows both worlds (§3.9).
//!
//! Not used by any engine yet. Internal: nothing here is part of the
//! language or of `stability.md`.

pub mod layout;
mod mem;
pub mod values;

#[cfg(test)]
mod tests;

pub use layout::{Kind, Layout, Layouts, Niche, Ptr};
#[cfg(prom_native)]
pub(crate) use mem::Arena;
pub(crate) use mem::Made;
pub(crate) use mem::TKey;
pub(crate) use mem::image;
pub(crate) use mem::is_closed_error;
pub(crate) use mem::large_c;
pub use mem::track;
/// How every pointer word of typed memory is written (PROM-143).
pub(crate) use mem::wr_ptr;
pub use mem::{Crossings, same_value};
/// Offsets in blocks, for generated code (`runtime::tvm::tnative`).
#[cfg(prom_native)]
pub(crate) use mem::{HEAD, LIST_CAP, LIST_ITEMS, LIST_LEN, VARIANT_FIELDS};

use crate::decls::{Decl, TypeName};
use crate::project::Project;
use crate::runtime::Runtime;
use crate::types::{Type, TypeId, Types};
use crate::value::{Schema, Value};

/// A typed value that owns its memory: a value of one type, laid out as
/// [`Layouts`] says. Dropping it drops the value; cloning it copies it
/// (spec/typed.md §4.1: one more count per pointer).
pub struct Typed<'l> {
    layouts: &'l Layouts,
    ty: TypeId,
    /// Aligned to 8, at least one word (a value of no bytes has an address
    /// too).
    mem: Box<[u64]>,
}

impl<'l> Typed<'l> {
    /// Zeroed room for a value of `ty` (something [`Layouts::drop_value`]
    /// frees nothing for).
    fn zeroed(layouts: &'l Layouts, ty: TypeId) -> Typed<'l> {
        let words = layouts.get(ty).size.div_ceil(8).max(1);
        Typed {
            layouts,
            ty,
            mem: vec![0u64; words].into_boxed_slice(),
        }
    }

    pub fn ty(&self) -> TypeId {
        self.ty
    }

    /// The value's bytes, for tests and dumps.
    pub fn bytes(&self) -> &[u8] {
        let size = self.layouts.get(self.ty).size;
        // SAFETY: `mem` holds at least `size` bytes.
        unsafe { std::slice::from_raw_parts(self.mem.as_ptr() as *const u8, size) }
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.mem.as_ptr() as *const u8
    }

    /// `ToDyn`: the value as today's runtime has it (spec/typed.md §3.9).
    pub fn to_dyn(&self) -> Value {
        // SAFETY: `mem` holds a value of `ty`, made by `adopt_at`.
        unsafe { self.layouts.to_dyn(self.ty, self.as_ptr()) }
    }

    /// `is`, as today's runtime compares the two values.
    pub fn is(&self, other: &Typed) -> bool {
        assert_eq!(self.ty, other.ty, "values of one type");
        // SAFETY: both hold values of `ty`.
        unsafe {
            self.layouts
                .compare(self.ty, self.as_ptr(), other.as_ptr(), false)
        }
    }

    /// Whether the two are the same value (see [`same_value`]).
    pub fn same(&self, other: &Typed) -> bool {
        assert_eq!(self.ty, other.ty, "values of one type");
        // SAFETY: both hold values of `ty`.
        unsafe {
            self.layouts
                .compare(self.ty, self.as_ptr(), other.as_ptr(), true)
        }
    }
}

impl Clone for Typed<'_> {
    fn clone(&self) -> Self {
        let mut out = Typed::zeroed(self.layouts, self.ty);
        // SAFETY: `self` holds a value of `ty`; `out` is room for one.
        unsafe {
            self.layouts
                .copy(self.ty, self.as_ptr(), out.mem.as_mut_ptr() as *mut u8)
        };
        out
    }
}

impl Drop for Typed<'_> {
    fn drop(&mut self) {
        // SAFETY: `mem` holds a value of `ty`, or zeroes.
        unsafe {
            self.layouts
                .drop_value(self.ty, self.mem.as_mut_ptr() as *mut u8)
        }
    }
}

impl std::fmt::Debug for Typed<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Typed({:?}, {:?})", self.ty, self.to_dyn())
    }
}

impl Layouts {
    /// `FromDyn` of a value known to be of type `ty` (a value a typed flow
    /// made, an `ask`'s answer after today's check of it): no check of
    /// outside values. A value of another shape gives an error.
    pub fn adopt(&self, ty: TypeId, v: &Value) -> Result<Typed<'_>, String> {
        let mut out = Typed::zeroed(self, ty);
        // SAFETY: `out` is zeroed room for a value of `ty`; on an error,
        // dropping `out` drops what was made.
        unsafe { self.adopt_at(ty, v, out.mem.as_mut_ptr() as *mut u8) }?;
        Ok(out)
    }

    /// `FromDyn` of an outside value (the inputs of a run, `prom serve`,
    /// tests): exactly today's check of it (`Schema::conform`, as
    /// `vm_start` and the tree interpreter make it), with its message,
    /// then the value it gives made typed. `schema` is the shape of `ty`
    /// ([`schema_of`]); a type without one (`dyn`, a structural record,
    /// an optional value) has no check today, and is adopted as it is.
    pub fn from_dyn(
        &self,
        ty: TypeId,
        v: &Value,
        schema: Option<&Schema>,
    ) -> Result<Typed<'_>, String> {
        let Some(schema) = schema else {
            return self.adopt(ty, v);
        };
        let v = schema.conform(v)?;
        Ok(self
            .adopt(ty, &v)
            .unwrap_or_else(|e| panic!("a value that has the type ({e}): {v:?}")))
    }

    /// [`Layouts::from_dyn`] of input `name` of a flow, with today's
    /// message on failure.
    pub fn from_dyn_input(
        &self,
        name: &str,
        ty: TypeId,
        v: &Value,
        schema: Option<&Schema>,
    ) -> Result<Typed<'_>, String> {
        self.from_dyn(ty, v, schema)
            .map_err(|e| format!("input `{name}`: {e}"))
    }
}

/// The shape today's runtime checks outside values of type `ty` against
/// (the one `Runtime::schema` makes for the type as written); `None` for a
/// type no outside value is checked against (`dyn`, `missing`, `nothing`,
/// optional and structural types, and lists and tables of them).
pub fn schema_of(rt: &Runtime, p: &Project, types: &Types, ty: TypeId) -> Option<Schema> {
    Some(match types.get(ty) {
        Type::Integer => Schema::Integer,
        Type::Number => Schema::Number,
        Type::YesNo => Schema::Bool,
        Type::Text => Schema::Text,
        Type::List(i) => Schema::List(Box::new(schema_of(rt, p, types, *i)?)),
        Type::Table(i, keys) => Schema::Table(Box::new(schema_of(rt, p, types, *i)?), *keys),
        Type::Record { module, decl } => {
            let Decl::Record(r) = &p.modules[*module].decls().decls[*decl] else {
                return None;
            };
            rt.shared_schema(*module, &named(&r.name))
        }
        Type::Choice {
            decl: Some((module, decl)),
            ..
        } => {
            let Decl::Choice(c) = &p.modules[*module].decls().decls[*decl] else {
                return None;
            };
            rt.shared_schema(*module, &named(&c.name))
        }
        Type::Choice { options, .. } => Schema::Choice {
            name: None,
            options: options.iter().map(|o| (o.clone(), None)).collect(),
        },
        Type::Bytes => Schema::Bytes,
        Type::Outcome(v) if matches!(types.get(*v), Type::Nothing) => {
            crate::runtime::system::outcome_schema(None)
        }
        Type::Outcome(v) => {
            crate::runtime::system::outcome_schema(Some(schema_of(rt, p, types, *v)?))
        }
        Type::Builtin(b) => match b {
            crate::types::Builtin::Problem => crate::runtime::system::problem_schema(),
            crate::types::Builtin::Entry => crate::runtime::system::entry_schema(),
            crate::types::Builtin::Details => crate::runtime::system::details_schema(),
            crate::types::Builtin::Command => crate::runtime::process::command_schema(),
            crate::types::Builtin::Finished => crate::runtime::process::finished_schema(),
        },
        Type::Dyn | Type::Missing | Type::Nothing | Type::Optional(_) | Type::Structural(_) => {
            return None;
        }
    })
}

/// The type named `n`, as written in the module that declares it.
fn named(n: &str) -> TypeName {
    TypeName::Named(vec![n.to_string()])
}
