//! `Convert` of a value to a wider type (`Conv::Widen`, spec/typed.md §3.5,
//! §2.7) on typed memory: a record's fields moved into the places of the
//! declared type, the fields it does not declare into its `extra` word, an
//! optional field left out marked so; lists, tables and optional values of
//! such item by item. It makes the very value `FromDyn(ToDyn(x))` makes,
//! without the `Value`s between. Types it does not handle (a choice with
//! fields, ...) go through `Value`s.

use super::*;
use crate::value::Name;

/// Whether [`widen_copy`] handles a value of type `a` given where `b` is
/// expected.
pub(super) fn widens_natively(l: &Layouts, a: TypeId, b: TypeId) -> bool {
    fits(l, a, b, &mut vec![])
}

fn fits(l: &Layouts, a: TypeId, b: TypeId, seen: &mut Vec<(TypeId, TypeId)>) -> bool {
    if a == b || seen.contains(&(a, b)) {
        return true;
    }
    seen.push((a, b));
    let ok = match (&l.get(a).kind, &l.get(b).kind) {
        (Kind::Integer, Kind::Number) => true,
        (Kind::Unit, Kind::Optional { .. }) => true,
        (Kind::Optional { inner: x, .. }, Kind::Optional { inner: y, .. }) => fits(l, *x, *y, seen),
        (_, Kind::Optional { inner, .. }) => fits(l, a, *inner, seen),
        // A list of `nothing` (`[]` written in a record) is empty.
        (Kind::List { item: x }, Kind::List { .. }) if matches!(l.get(*x).kind, Kind::Unit) => true,
        (Kind::List { item: x }, Kind::List { item: y }) => fits(l, *x, *y, seen),
        (Kind::Table { item: x, keys: kx }, Kind::Table { item: y, keys: ky }) => {
            kx == ky && fits(l, *x, *y, seen)
        }
        (Kind::Choice { options: x }, Kind::Choice { options: y }) => x == y,
        (Kind::Record { body: x, .. }, Kind::Record { body: y, .. }) => {
            y.fields.iter().all(|f| match x.field(f.name.as_str()) {
                Some(g) => {
                    // An optional field left out stays left out: only where
                    // the field it goes to is optional too.
                    (g.bit.is_none() || f.bit.is_some()) && fits(l, g.ty, f.ty, seen)
                }
                None => f.bit.is_some(),
            })
        }
        _ => false,
    };
    seen.pop();
    ok
}

/// Makes at `dst` (room for a value of type `b`) the value of type `a` at
/// `src`, widened; `src` is lent (its value is copied, one more count of
/// what it holds). Only for types [`widens_natively`] accepts.
///
/// # Safety
///
/// `src` holds a value of `a`; `dst` is room for one of `b`.
pub(super) unsafe fn widen_copy(l: &Layouts, a: TypeId, b: TypeId, src: *const u8, dst: *mut u8) {
    // SAFETY: as the caller promises, for each part below.
    unsafe {
        if a == b {
            l.copy(a, src, dst);
            return;
        }
        match (&l.get(a).kind, &l.get(b).kind) {
            (Kind::Integer, Kind::Number) => {
                *dst = crate::typed::layout::NUMBER_WHOLE;
                (dst.add(8) as *mut i64).write((src as *const i64).read());
            }
            (Kind::Unit, Kind::Optional { .. }) => l.missing_at(b, dst),
            (
                Kind::Optional {
                    inner: x,
                    niche: na,
                },
                Kind::Optional {
                    inner: y,
                    niche: nb,
                },
            ) => {
                if l.is_missing_at(a, src) {
                    l.missing_at(b, dst);
                    return;
                }
                let from = match na {
                    Niche::Flag { at, .. } => *at,
                    _ => 0,
                };
                match nb {
                    Niche::Flag { flag, at } => {
                        widen_copy(l, *x, *y, src.add(from), dst.add(*at));
                        *dst.add(*flag) = 0;
                    }
                    _ => widen_copy(l, *x, *y, src.add(from), dst),
                }
            }
            (_, Kind::Optional { inner, niche }) => match niche {
                Niche::Flag { flag, at } => {
                    widen_copy(l, a, *inner, src, dst.add(*at));
                    *dst.add(*flag) = 0;
                }
                _ => widen_copy(l, a, *inner, src, dst),
            },
            (Kind::List { item: x }, Kind::List { item: y }) => {
                let from = block_of(src);
                let n = list_len(from);
                let (sx, sy) = (l.get(*x).size, l.get(*y).size);
                let to = if n == 0 {
                    Layouts::empty_list_block()
                } else {
                    let to = Layouts::new_block(24 + n * sy);
                    Layouts::set_list_len_cap(to, n, n);
                    for k in 0..n {
                        widen_copy(l, *x, *y, from.add(24 + k * sx), to.add(24 + k * sy));
                    }
                    to
                };
                wr_ptr(dst, to);
            }
            (Kind::Table { item: x, .. }, Kind::Table { item: y, .. }) => {
                let from = block_of(src);
                let to = Layouts::table_new();
                wr_ptr(dst, to);
                let mut room = vec![0u64; l.get(*y).size.div_ceil(8).max(1)];
                let mut copy = |key: TKey| {
                    let item = l.table_item(*x, from, key).expect("a key of the table");
                    widen_copy(l, *x, *y, item, room.as_mut_ptr() as *mut u8);
                    l.table_set(*y, to, key, room.as_ptr() as *const u8);
                };
                for key in Layouts::table_key_texts(from) {
                    copy(TKey::Text(&key));
                }
                for key in Layouts::table_key_ints(from) {
                    copy(TKey::Int(key));
                }
            }
            (Kind::Choice { .. }, Kind::Choice { .. }) => l.copy(b, src, dst),
            (Kind::Record { body: x, boxed: bx }, Kind::Record { body: y, boxed: by }) => {
                let from = body_at(*bx, src as *mut u8) as *const u8;
                let to = if *by {
                    let blk = Layouts::new_block(8 + y.size);
                    wr_ptr(dst, blk);
                    blk.add(8)
                } else {
                    std::ptr::write_bytes(dst, 0, y.size);
                    dst
                };
                for f in y.fields.iter() {
                    let left_out = |to: *mut u8| {
                        l.missing_at(f.ty, to.add(f.offset));
                        Layouts::put_bit(to.add(y.absent), f.bit.expect("optional"), true);
                    };
                    match x.field(f.name.as_str()) {
                        Some(g)
                            if g.bit
                                .is_some_and(|k| Layouts::bit_at(from.add(x.absent), k)) =>
                        {
                            left_out(to)
                        }
                        Some(g) => widen_copy(l, g.ty, f.ty, from.add(g.offset), to.add(f.offset)),
                        None => left_out(to),
                    }
                }
                // The fields the type does not declare, with those the
                // record kept already, in the order of their names.
                let mut extra: Vec<(Name, Value)> = match x.extra {
                    Some(e) => Layouts::extra_pairs(from.add(e)).to_vec(),
                    None => vec![],
                };
                for g in x.fields.iter() {
                    if y.field(g.name.as_str()).is_some()
                        || g.bit
                            .is_some_and(|k| Layouts::bit_at(from.add(x.absent), k))
                    {
                        continue;
                    }
                    extra.push((g.name.clone(), l.to_dyn(g.ty, from.add(g.offset))));
                }
                extra.sort_by(|p, q| p.0.as_str().cmp(q.0.as_str()));
                match y.extra {
                    Some(e) => Layouts::set_extra(to.add(e), extra),
                    // A closed type is given no wider record (spec/typed.md
                    // §6.35, `tir::closed`).
                    None => assert!(extra.is_empty(), "a closed record type given more fields"),
                }
            }
            (ka, kb) => unreachable!("widening {ka:?} to {kb:?}"),
        }
    }
}
