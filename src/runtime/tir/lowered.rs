//! The lowered program as bytes (spec/tir-codec.md): everything a run
//! needs of a project once it is lowered, so that what carries it never
//! lowers, and needs no syntax tree. An executable made by `prom build`
//! carries one (spec/typed.md §6.79).
//!
//! It holds, after a header ([`MAGIC`], [`FORMAT`], a checksum of the rest):
//! each module's declarations ([`crate::decls::codec`]); the typed program
//! as the project's cache keeps it ([`super::keep::encode`]: the type
//! table, which record types are closed, and each flow's TIR with ownership
//! explicit, its signature and whether its types may not hold); and each
//! flow lowered with every value `dyn`, before ownership, for the flows
//! that run so ([`super::super::Runtime::tir_dynamic_from`]).
//!
//! Reading is in two steps: [`split`] checks the header and the checksum
//! and finds the parts, which are then read where they are needed, each
//! reader refusing what is not one ([`read_dynamic`], `keep`,
//! `decls::codec`). Nothing panics on bytes that are not a lowered program.
//!
//! Not in the browser playground, which runs no executable: the readers are
//! built there but never used.
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

use super::keep;
use super::*;
use crate::cache::bytes::{Reader, Writer};

/// What the bytes start with (a text: its length, then it).
pub(crate) const MAGIC: &str = "prom lowered program";

/// The version of the container ([`split`]); the parts carry the version
/// of the TIR's codec ([`keep::FORMAT`]) in the typed program.
pub(crate) const FORMAT: u64 = 1;

/// The parts of a lowered program ([`split`]), where they are in its
/// bytes.
pub(crate) struct Parts<'a> {
    /// Each module, in the project's order: its file (from the project's
    /// folder, with `/`) and the bytes of its declarations.
    pub modules: Vec<(&'a str, &'a [u8])>,
    /// The typed program ([`keep::encode`]).
    pub typed: &'a [u8],
    /// The flows lowered with every value `dyn` ([`encode_dynamic`]).
    pub dynamic: &'a [u8],
}

/// The bytes of a lowered program of `modules` (each one's file and the
/// bytes of its declarations), `typed` and `dynamic`.
pub(crate) fn encode(modules: &[(String, Vec<u8>)], typed: &[u8], dynamic: &[u8]) -> Vec<u8> {
    let mut body = Writer::default();
    body.len(modules.len());
    for (file, decls) in modules {
        body.str(file);
        body.len(decls.len());
        body.buf.extend_from_slice(decls);
    }
    for part in [typed, dynamic] {
        body.len(part.len());
        body.buf.extend_from_slice(part);
    }
    let mut w = Writer::default();
    w.str(MAGIC);
    w.uint(FORMAT);
    w.buf
        .extend_from_slice(&crate::cache::bytes::sum(&body.buf).to_le_bytes());
    w.buf.extend_from_slice(&body.buf);
    w.buf
}

/// The parts of the lowered program `bytes`, its header and checksum
/// checked; why not, when they are not one.
pub(crate) fn split(bytes: &[u8]) -> Result<Parts<'_>, &'static str> {
    let mut r = Reader::new(bytes);
    if r.str() != Some(MAGIC) {
        return Err("not a lowered program");
    }
    if r.uint() != Some(FORMAT) {
        return Err("a lowered program of another version");
    }
    let sum = r
        .bytes(8)
        .and_then(|b| b.try_into().ok())
        .map(u64::from_le_bytes)
        .ok_or("cut short")?;
    let body = r.rest();
    if crate::cache::bytes::sum(body) != sum {
        return Err("damaged (its checksum does not match)");
    }
    let mut r = Reader::new(body);
    let parts = (|| {
        let n = r.len()?;
        let mut modules = Vec::with_capacity(n.min(1 << 12));
        for _ in 0..n {
            let file = r.str()?;
            let k = r.len()?;
            modules.push((file, r.bytes(k)?));
        }
        let k = r.len()?;
        let typed = r.bytes(k)?;
        let k = r.len()?;
        let dynamic = r.bytes(k)?;
        r.at_end().then_some(Parts {
            modules,
            typed,
            dynamic,
        })
    })();
    parts.ok_or("its parts are not whole")
}

/// The bytes of flows lowered with every value `dyn`, before ownership:
/// how many, then for each its module, its place among the module's
/// declarations and its TIR ([`keep`]'s codec, ownership not explicit).
/// `None` when a constant cannot be written.
pub(crate) fn encode_dynamic(tirs: &[Tir]) -> Option<Vec<u8>> {
    let mut w = Writer::default();
    w.len(tirs.len());
    for t in tirs {
        w.len(t.module);
        w.len(t.decl);
        let bytes = keep::encode_any_tir(t)?;
        w.len(bytes.len());
        w.buf.extend_from_slice(&bytes);
    }
    Some(w.buf)
}

/// The flows [`encode_dynamic`] wrote, in a program of `types` types, not
/// verified (that is done once ownership is made explicit), each with
/// whether its inputs have shapes ([`keep::shapes_of_project`] makes them);
/// `None` when the bytes are not such, a flow's ownership is explicit or a
/// flow is there twice.
pub(crate) fn read_dynamic(types: usize, bytes: &[u8]) -> Option<Vec<(Tir, Box<[bool]>)>> {
    let mut r = Reader::new(bytes);
    let n = r.len()?;
    let mut out: Vec<(Tir, Box<[bool]>)> = Vec::with_capacity(n.min(1 << 12));
    let mut seen = std::collections::HashSet::new();
    for _ in 0..n {
        let m = usize::try_from(r.uint()?).ok()?;
        let d = usize::try_from(r.uint()?).ok()?;
        let k = r.len()?;
        let (t, shaped) = keep::read_any_tir(types, m, d, r.bytes(k)?)?;
        if t.owned || !seen.insert((m, d)) {
            return None;
        }
        out.push((t, shaped));
    }
    r.at_end().then_some(out)
}
