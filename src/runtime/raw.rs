//! Raw memory and calls to C (spec/system.md §14): what the operations
//! written inside `unsafe:` do. One Rust function each, which the typed
//! virtual machine, native code (through the kernel, for what it does not
//! do inline) and the flows run with every value `dyn` all call, so that
//! every engine gives the same result, the same failure and the same
//! message, as for `bytes` (`runtime::bytes`).
//!
//! Nothing here is checked against the memory it reads or writes: the
//! checker keeps these operations in the modules the root project lists
//! under `[permissions] unsafe` (E0430, E0431), and their author answers
//! for them, as in Rust. What is checked is what prom checks of any value:
//! a value that does not fit the kind it is stored as, an unsigned 64-bit
//! value above the largest integer, an alignment that is not a power of
//! two, memory that cannot be had.

use super::bytes::IntKind;
use super::says;
use crate::value::{Bytes, Value};

/// The order an atomic operation or a fence is written with (spec/system.md
/// §14.3, `, release`): as Rust's [`std::sync::atomic::Ordering`], none
/// written being sequentially consistent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    SeqCst,
    Relaxed,
    Acquire,
    Release,
    AcqRel,
}

impl Order {
    /// The words of each order, as written after the comma, by code.
    const WORDS: [&'static str; 4] = ["relaxed", "acquire", "release", "acquire and release"];

    /// The order's number in [`Raw::code`] (its third byte).
    #[cfg(test)]
    pub fn code(self) -> u32 {
        match self {
            Order::SeqCst => 0,
            Order::Relaxed => 1,
            Order::Acquire => 2,
            Order::Release => 3,
            Order::AcqRel => 4,
        }
    }

    /// The order [`Order::code`] gives that number for.
    pub fn of_code(c: u32) -> Option<Order> {
        Some(match c {
            0 => Order::SeqCst,
            1 => Order::Relaxed,
            2 => Order::Acquire,
            3 => Order::Release,
            4 => Order::AcqRel,
            _ => return None,
        })
    }

    /// A built-in's name without the order it ends with (`, release`), and
    /// that order (sequentially consistent when none is written).
    pub fn split(name: &str) -> (&str, Order) {
        for (k, w) in Order::WORDS.iter().enumerate() {
            if let Some(base) = name.strip_suffix(w).and_then(|n| n.strip_suffix(", ")) {
                return (base, Order::of_code(k as u32 + 1).expect("an order"));
            }
        }
        (name, Order::SeqCst)
    }

    /// The order of a read, change and write (an `atomically` operation).
    pub fn rmw(self) -> std::sync::atomic::Ordering {
        use std::sync::atomic::Ordering as O;
        match self {
            Order::SeqCst => O::SeqCst,
            Order::Relaxed => O::Relaxed,
            Order::Acquire => O::Acquire,
            Order::Release => O::Release,
            Order::AcqRel => O::AcqRel,
        }
    }

    /// The order of the load of an exchange that fails: this one without
    /// its release (as Rust wants it).
    pub fn failure(self) -> std::sync::atomic::Ordering {
        use std::sync::atomic::Ordering as O;
        match self {
            Order::SeqCst => O::SeqCst,
            Order::Relaxed | Order::Release => O::Relaxed,
            Order::Acquire | Order::AcqRel => O::Acquire,
        }
    }
}

/// An operation of raw memory, as the TIR keeps it (`KFn::Raw`): the
/// operation in the low byte, then the kind of fixed width it reads or
/// writes (`IntKind::code`), or for a memory record its type; for an
/// atomic operation and a fence, the order in the third byte
/// ([`Order::code`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Raw {
    /// `<kind> at address a`, on the address: an integer, a number for
    /// `float`.
    Load(IntKind),
    /// `set <kind> at address a to n`, on the address and the value.
    Store(IntKind),
    /// `atomically add n to <kind> at address a`, on `n` and the address:
    /// the old value.
    AtomicAdd(IntKind, Order),
    /// `atomically swap n into <kind> at address a`: the old value.
    AtomicSwap(IntKind, Order),
    /// `atomically exchange <kind> at address a from x to y`, on the
    /// address, `x` and `y`: whether it held `x` (and now holds `y`).
    AtomicExchange(IntKind, Order),
    /// `fence` (never relaxed).
    Fence(Order),
    /// `allocate n bytes aligned to a`, on `n` and `a`: the address.
    Allocate,
    /// `free a`.
    Free,
    /// `copy n bytes from address a to address b`, on `n`, `a` and `b`.
    Copy,
    /// `address of v`, on a text or bytes: where its bytes start.
    AddressOf,
    /// `bytes at address a, n of them`, on the address and `n`.
    BytesAt,
    /// The end of an `unsafe:` block, on the values whose address was
    /// taken in it: they are held until here (nothing is done).
    Keep,
    /// `<record> at address a`, on the address and the record's layout
    /// ([`Layout`], a text): a value of the record type (its number).
    RecordLoad(u32),
    /// `set <record> at address a to r`, on the address, the record and
    /// its layout.
    RecordStore,
    /// The run of a `foreign` flow, on its signature ([`Signature`], a
    /// text) and its inputs: what the C function gives, as the number
    /// says: 0 nothing, 1 an integer, 2 a number.
    Foreign(u32),
}

impl Raw {
    /// The operation as a number, kept in the TIR (lower.prom writes it;
    /// here for the tests).
    #[cfg(test)]
    pub fn code(self) -> u32 {
        let (op, more) = match self {
            Raw::Load(k) => (1, k.code()),
            Raw::Store(k) => (2, k.code()),
            Raw::AtomicAdd(k, o) => (3, k.code() | (o.code() << 8)),
            Raw::AtomicSwap(k, o) => (4, k.code() | (o.code() << 8)),
            Raw::AtomicExchange(k, o) => (5, k.code() | (o.code() << 8)),
            Raw::Fence(o) => (6, o.code() << 8),
            Raw::Allocate => (7, 0),
            Raw::Free => (8, 0),
            Raw::Copy => (9, 0),
            Raw::AddressOf => (10, 0),
            Raw::BytesAt => (11, 0),
            Raw::Keep => (12, 0),
            Raw::RecordLoad(t) => (13, t),
            Raw::RecordStore => (14, 0),
            Raw::Foreign(g) => (15, g),
        };
        op | (more << 8)
    }

    /// The operation [`Raw::code`] gives that number for.
    pub fn of_code(c: u32) -> Option<Raw> {
        let more = c >> 8;
        let kind_in = |m: u32| {
            IntKind::of_code(m)
                .filter(|k| !k.ordered)
                .filter(|_| m < 256)
        };
        let kind = || kind_in(more);
        let none = || (more == 0).then_some(());
        // An atomic's kind (never a float) and order.
        let atomic = || {
            let k = kind_in(more & 0xff).filter(|k| !k.float)?;
            Some((k, Order::of_code(more >> 8)?))
        };
        Some(match c & 0xff {
            1 => Raw::Load(kind()?),
            2 => Raw::Store(kind()?),
            3 => atomic().map(|(k, o)| Raw::AtomicAdd(k, o))?,
            4 => atomic().map(|(k, o)| Raw::AtomicSwap(k, o))?,
            5 => atomic().map(|(k, o)| Raw::AtomicExchange(k, o))?,
            6 if more & 0xff == 0 => match Order::of_code(more >> 8)? {
                Order::Relaxed => return None,
                o => Raw::Fence(o),
            },
            7 => none().map(|_| Raw::Allocate)?,
            8 => none().map(|_| Raw::Free)?,
            9 => none().map(|_| Raw::Copy)?,
            10 => none().map(|_| Raw::AddressOf)?,
            11 => none().map(|_| Raw::BytesAt)?,
            12 => none().map(|_| Raw::Keep)?,
            13 => Raw::RecordLoad(more),
            14 => none().map(|_| Raw::RecordStore)?,
            15 if more <= 2 => Raw::Foreign(more),
            _ => return None,
        })
    }

    /// The operation a built-in's name names (the parser's words, spec/
    /// ast.md), with the number of values it takes; `address of` is a
    /// field, and a memory record's operations are named by its name, so
    /// neither is here.
    pub fn of_name(whole: &str) -> Option<(Raw, usize)> {
        let kind = |w: &str| raw_kind(w);
        let (name, order) = Order::split(whole);
        let atomic = name.starts_with("atomically ") && name.ends_with(" at address");
        if order != Order::SeqCst && name != "fence" && !atomic {
            return None;
        }
        Some(match name {
            "fence" if order == Order::Relaxed => return None,
            "fence" => (Raw::Fence(order), 0),
            "allocate bytes aligned to" => (Raw::Allocate, 2),
            "free" => (Raw::Free, 1),
            "copy bytes from address to address" => (Raw::Copy, 3),
            "bytes at address" => (Raw::BytesAt, 2),
            "keep alive" => (Raw::Keep, usize::MAX),
            "foreign" => (Raw::Foreign(0), usize::MAX),
            _ => {
                let w = name.strip_suffix(" at address")?;
                if let Some(w) = w.strip_prefix("atomically add to ") {
                    (Raw::AtomicAdd(kind(w).filter(|k| !k.float)?, order), 2)
                } else if let Some(w) = w.strip_prefix("atomically swap into ") {
                    (Raw::AtomicSwap(kind(w).filter(|k| !k.float)?, order), 2)
                } else if let Some(w) = w.strip_prefix("atomically exchange ") {
                    (Raw::AtomicExchange(kind(w).filter(|k| !k.float)?, order), 3)
                } else if let Some(w) = w.strip_prefix("set ") {
                    (Raw::Store(kind(w)?), 2)
                } else {
                    (Raw::Load(kind(w)?), 1)
                }
            }
        })
    }
}

/// The kind of fixed width a machine type names (spec/system.md §14.3):
/// `address` is a signed 64-bit integer; no order is written.
pub fn raw_kind(words: &str) -> Option<IntKind> {
    match words {
        "address" => IntKind::of_words("signed 64 bit"),
        w => IntKind::of_words(w).filter(|k| !k.ordered),
    }
}

/// The words a message names a kind with (`address` for a signed 64-bit
/// one, which is what an address is held as).
fn kind_words(k: IntKind) -> String {
    k.words()
}

/// `<kind> at address a`: what is there, in the machine's order.
///
/// # Safety
/// `a` is the address of `k.width` readable bytes.
pub unsafe fn load(k: IntKind, a: i64) -> Result<Value, String> {
    let w = usize::from(k.width);
    let mut raw = [0u8; 8];
    // SAFETY: as the caller promises; read unaligned.
    unsafe { std::ptr::copy_nonoverlapping(a as usize as *const u8, raw.as_mut_ptr(), w) };
    let bits = u64::from_le_bytes(raw);
    let what = || format!("{} at address", kind_words(k));
    if k.float {
        let x = if w == 4 {
            f64::from(f32::from_bits(bits as u32))
        } else {
            f64::from_bits(bits)
        };
        if !x.is_finite() {
            return Err(says::not_a_float(&what()));
        }
        return Ok(Value::Num(x));
    }
    let shift = 64 - 8 * w as u32;
    Ok(Value::Int(if k.signed {
        ((bits << shift) as i64) >> shift
    } else if bits > i64::MAX as u64 {
        let signed = IntKind { signed: true, ..k };
        return Err(says::unsigned_too_large(&what(), &signed.words()));
    } else {
        bits as i64
    }))
}

/// The bytes `set <kind> at address a to n` writes, or the message that
/// `n` does not fit.
pub fn encode(k: IntKind, n: &Value) -> Result<[u8; 8], String> {
    k.encode(n)
}

/// `set <kind> at address a to n`, once [`encode`] gave `raw`.
///
/// # Safety
/// `a` is the address of `k.width` writable bytes.
pub unsafe fn store(k: IntKind, a: i64, raw: &[u8; 8]) {
    // SAFETY: as the caller promises; written unaligned.
    unsafe {
        std::ptr::copy_nonoverlapping(raw.as_ptr(), a as usize as *mut u8, usize::from(k.width))
    };
}

/// The message for an atomic operation at an address not aligned to its
/// width.
fn misaligned(k: IntKind, a: i64) -> String {
    format!(
        "an atomic operation on `{}` needs an address that is a multiple of {}; {a} is not",
        kind_words(k),
        k.width
    )
}

/// The atomics (`AtomicAdd`, `AtomicSwap`, `AtomicExchange`), in the order
/// each is written with: the old value, or for an exchange 1 when it held
/// `x`.
///
/// # Safety
/// `a` is the address of `k.width` bytes that every thread reaching them
/// reaches atomically.
pub unsafe fn atomic(op: Raw, k: IntKind, a: i64, x: i64, y: i64) -> Result<i64, String> {
    use std::sync::atomic::{AtomicI8, AtomicI16, AtomicI32, AtomicI64};
    let order = match op {
        Raw::AtomicAdd(_, o) | Raw::AtomicSwap(_, o) | Raw::AtomicExchange(_, o) => o,
        _ => Order::SeqCst,
    };
    let (rmw, failure) = (order.rmw(), order.failure());
    if a % i64::from(k.width) != 0 {
        return Err(misaligned(k, a));
    }
    // What `x` and `y` are as the kind keeps them: a value that does not
    // fit is refused, as a store refuses it.
    let fit = |n: i64| -> Result<i64, String> {
        let raw = k.encode(&Value::Int(n))?;
        let bits = u64::from_le_bytes(raw);
        let shift = 64 - 8 * u32::from(k.width);
        Ok(((bits << shift) as i64) >> shift)
    };
    let (x, y) = (
        fit(x)?,
        if matches!(op, Raw::AtomicExchange(..)) {
            fit(y)?
        } else {
            0
        },
    );
    let p = a as usize;
    // SAFETY (all below): aligned, as checked, and as the caller promises.
    let old: i64 = unsafe {
        macro_rules! on {
            ($at:ty, $t:ty) => {{
                let at = <$at>::from_ptr(p as *mut $t);
                match op {
                    Raw::AtomicAdd(..) => i64::from(at.fetch_add(x as $t, rmw)),
                    Raw::AtomicSwap(..) => i64::from(at.swap(x as $t, rmw)),
                    _ => i64::from(at.compare_exchange(x as $t, y as $t, rmw, failure).is_ok()),
                }
            }};
        }
        match k.width {
            1 => on!(AtomicI8, i8),
            2 => on!(AtomicI16, i16),
            4 => on!(AtomicI32, i32),
            _ => on!(AtomicI64, i64),
        }
    };
    if matches!(op, Raw::AtomicExchange(..)) {
        return Ok(old);
    }
    // The old value as the kind reads it: unsigned when the kind is.
    let w = 8 * u32::from(k.width);
    if !k.signed && w < 64 {
        return Ok(old & ((1i64 << w) - 1));
    }
    if !k.signed && old < 0 {
        let signed = IntKind { signed: true, ..k };
        return Err(says::unsigned_too_large(
            &format!("atomically ... {} at address", kind_words(k)),
            &signed.words(),
        ));
    }
    Ok(old)
}

/// `fence`, in the order written (a full fence when none is; never
/// relaxed, which the checker refuses).
pub fn fence(order: Order) {
    match order {
        Order::Relaxed => {}
        o => std::sync::atomic::fence(o.rmw()),
    }
}

/// What [`allocate`] keeps before the memory it gives: its size and
/// alignment, so that [`free`] gives it back whole.
const HEADER: usize = 16;

/// `allocate n bytes aligned to a`: `n` bytes, zeroed. The run stops
/// when `n` is negative, `a` is not a power of two up to 4096, or there is
/// no memory.
pub fn allocate(n: i64, align: i64) -> Result<i64, String> {
    if n < 0 {
        return Err(format!("`allocate`: {n} bytes is fewer than none"));
    }
    if !(1..=4096).contains(&align) || align.count_ones() != 1 {
        return Err(format!(
            "`allocate`: aligned to {align}, which is not a power of two from 1 to 4096"
        ));
    }
    let align = (align as usize).max(HEADER);
    let size = (n as usize)
        .checked_add(align)
        .ok_or_else(|| format!("`allocate`: {n} bytes is more memory than there is"))?;
    let layout = std::alloc::Layout::from_size_align(size, align)
        .map_err(|_| format!("`allocate`: {n} bytes is more memory than there is"))?;
    // SAFETY: a layout of a size above 0.
    let base = unsafe { std::alloc::alloc_zeroed(layout) };
    if base.is_null() {
        return Err(format!("`allocate`: no memory for {n} bytes"));
    }
    // SAFETY: `align >= HEADER` bytes before the memory given are ours.
    unsafe {
        let at = base.add(align);
        (at.sub(HEADER) as *mut usize).write_unaligned(size);
        (at.sub(HEADER / 2) as *mut usize).write_unaligned(align);
        Ok(at as usize as i64)
    }
}

/// `free a`: memory from [`allocate`] given back; nothing for 0.
///
/// # Safety
/// `a` is 0, or an address [`allocate`] gave and not freed since.
pub unsafe fn free(a: i64) {
    if a == 0 {
        return;
    }
    let at = a as usize as *mut u8;
    // SAFETY: as the caller promises: the header `allocate` wrote.
    unsafe {
        let size = (at.sub(HEADER) as *const usize).read_unaligned();
        let align = (at.sub(HEADER / 2) as *const usize).read_unaligned();
        let layout = std::alloc::Layout::from_size_align_unchecked(size, align);
        std::alloc::dealloc(at.sub(align), layout);
    }
}

/// `copy n bytes from address a to address b`: as C's `memmove`.
///
/// # Safety
/// `a` and `b` are the addresses of `n` readable and writable bytes.
pub unsafe fn copy(n: i64, a: i64, b: i64) -> Result<(), String> {
    if n < 0 {
        return Err(format!("`copy`: {n} bytes is fewer than none"));
    }
    // SAFETY: as the caller promises.
    unsafe { std::ptr::copy(a as usize as *const u8, b as usize as *mut u8, n as usize) };
    Ok(())
}

/// `bytes at address a, n of them`: a copy.
///
/// # Safety
/// `a` is the address of `n` readable bytes.
pub unsafe fn bytes_at(a: i64, n: i64) -> Result<Bytes, String> {
    if n < 0 {
        return Err(format!("`bytes at address`: {n} bytes is fewer than none"));
    }
    if n == 0 {
        return Ok(Bytes::of(&[]));
    }
    // SAFETY: as the caller promises.
    let s = unsafe { std::slice::from_raw_parts(a as usize as *const u8, n as usize) };
    Ok(Bytes::of(s))
}

/// `n` rounded up to a multiple of `m` (both at least 0, `m` at least 1).
#[cfg(test)]
fn round_up(n: i64, m: i64) -> i64 {
    (n + m - 1) / m * m
}

/// The layout of a memory record (spec/system.md §14.3), as the TIR keeps
/// it, a text: each field as its name, its kind's words and its offset,
/// separated by `\u{1}`, the fields by `\u{2}`; the size after the last
/// `\u{3}`. Laid out as C lays out a struct: each field at the next
/// multiple of its width, the size a multiple of the widest.
pub struct Layout {
    pub fields: Vec<(String, IntKind, i64)>,
    /// What the text says the size is (lower.prom works it out).
    #[cfg_attr(not(test), allow(dead_code))]
    pub size: i64,
}

impl Layout {
    /// The layout of fields of these kinds, in this order, as lower.prom
    /// works it out (`lower.memory_layout`): for the tests.
    #[cfg(test)]
    pub fn of(fields: &[(String, IntKind)]) -> Layout {
        let mut at = 0i64;
        let mut widest = 1i64;
        let mut out = vec![];
        for (name, k) in fields {
            let w = i64::from(k.width);
            at = round_up(at, w);
            out.push((name.clone(), *k, at));
            at += w;
            widest = widest.max(w);
        }
        Layout {
            fields: out,
            size: round_up(at, widest),
        }
    }

    /// The text the TIR keeps.
    #[cfg(test)]
    pub fn text(&self) -> String {
        let fields: Vec<String> = self
            .fields
            .iter()
            .map(|(n, k, at)| format!("{n}\u{1}{}\u{1}{at}", k.words()))
            .collect();
        format!("{}\u{3}{}", fields.join("\u{2}"), self.size)
    }

    /// The layout [`Layout::text`] wrote.
    pub fn read(t: &str) -> Option<Layout> {
        let (fields, size) = t.rsplit_once('\u{3}')?;
        let mut out = vec![];
        if !fields.is_empty() {
            for f in fields.split('\u{2}') {
                let mut p = f.split('\u{1}');
                let (n, k, at) = (p.next()?, p.next()?, p.next()?);
                out.push((n.to_string(), IntKind::of_words(k)?, at.parse().ok()?));
            }
        }
        Some(Layout {
            fields: out,
            size: size.parse().ok()?,
        })
    }

    /// `<record> at address a`: the fields, by name.
    ///
    /// # Safety
    /// `a` is the address of `size` readable bytes.
    pub unsafe fn load(&self, a: i64) -> Result<Vec<(String, Value)>, String> {
        let mut out = Vec::with_capacity(self.fields.len());
        for (n, k, at) in &self.fields {
            // SAFETY: inside the record, as the caller promises.
            out.push((n.clone(), unsafe { load(*k, a + at)? }));
        }
        Ok(out)
    }

    /// `set <record> at address a to r`: each field of `r` (by name)
    /// stored; nothing is when one does not fit.
    ///
    /// # Safety
    /// `a` is the address of `size` writable bytes.
    pub unsafe fn store(&self, a: i64, get: impl Fn(&str) -> Value) -> Result<(), String> {
        let mut raws = Vec::with_capacity(self.fields.len());
        for (n, k, _) in &self.fields {
            raws.push(k.encode(&get(n))?);
        }
        for ((_, k, at), raw) in self.fields.iter().zip(&raws) {
            // SAFETY: inside the record, as the caller promises.
            unsafe { store(*k, a + at, raw) };
        }
        Ok(())
    }
}

/// The signature of a `foreign` flow, as the TIR keeps it, a text: the C
/// function's name, its library ("" for the C library), the kind of each
/// input and what it gives ("" for nothing), separated by `\u{1}`, the
/// inputs' kinds by `\u{2}`.
pub struct Signature {
    pub name: String,
    pub library: String,
    pub inputs: Vec<IntKind>,
    pub gives: Option<IntKind>,
}

impl Signature {
    /// The text [`Signature::read`] reads (the parser writes it, spec/
    /// ast.md).
    #[cfg(test)]
    pub fn text(&self) -> String {
        let inputs: Vec<String> = self.inputs.iter().map(|k| k.words()).collect();
        format!(
            "{}\u{1}{}\u{1}{}\u{1}{}",
            self.name,
            self.library,
            inputs.join("\u{2}"),
            self.gives.map(|k| k.words()).unwrap_or_default()
        )
    }

    pub fn read(t: &str) -> Option<Signature> {
        let mut p = t.split('\u{1}');
        let (name, library, inputs, gives) = (p.next()?, p.next()?, p.next()?, p.next()?);
        let inputs = match inputs {
            "" => vec![],
            i => i.split('\u{2}').map(raw_kind).collect::<Option<Vec<_>>>()?,
        };
        let gives = match gives {
            "" => None,
            g => Some(raw_kind(g)?),
        };
        Some(Signature {
            name: name.to_string(),
            library: library.to_string(),
            inputs,
            gives,
        })
    }
}

/// The run of a foreign flow: the C function of `sig` called with `args`
/// (one integer for each input), what it gives as `sig` says (an integer,
/// or `nothing`). Up to six inputs, none of them a float, and a result
/// that is not one: others are not available yet, nor are foreign calls
/// on Windows, in a statically linked prom (the musl builds: there is no
/// dynamic linker to find a C function by name) or in the browser.
pub fn call_foreign(sig: &Signature, args: &[Value]) -> Result<Value, String> {
    let name = &sig.name;
    if sig.inputs.len() > 6
        || sig.inputs.iter().any(|k| k.float)
        || sig.gives.is_some_and(|k| k.float)
    {
        return Err(format!(
            "foreign flow `{name}`: calls with more than six inputs, or with a float, are not available yet"
        ));
    }
    let mut ints = [0i64; 6];
    for (i, (k, v)) in sig.inputs.iter().zip(args).enumerate() {
        let Value::Int(n) = *v else {
            return Err(format!(
                "foreign flow `{name}`: input {} is not an integer",
                i + 1
            ));
        };
        // Passed as C takes the kind: a value that does not fit is refused.
        k.encode(v)?;
        ints[i] = n;
    }
    let f = symbol(&sig.library, name)?;
    // SAFETY: the foreign flow says this is a C function of these inputs,
    // each passed in a 64-bit register as the C calling convention passes
    // an integer of its width; its author answers for it (§14.5).
    let got = unsafe {
        let f: extern "C" fn(i64, i64, i64, i64, i64, i64) -> i64 = std::mem::transmute(f);
        f(ints[0], ints[1], ints[2], ints[3], ints[4], ints[5])
    };
    let Some(k) = sig.gives else {
        return Ok(Value::Missing);
    };
    // What C gives, as the kind holds it: the low bits, extended.
    let w = 8 * u32::from(k.width);
    let n = match (k.signed, w) {
        (_, 64) => got,
        (true, _) => (got << (64 - w)) >> (64 - w),
        (false, _) => got & ((1i64 << w) - 1),
    };
    if !k.signed && w == 64 && n < 0 {
        let signed = IntKind { signed: true, ..k };
        return Err(says::unsigned_too_large(
            &format!("run {name}"),
            &signed.words(),
        ));
    }
    Ok(Value::Int(n))
}

/// The address of C function `name` in `library` ("" for the C library
/// and the program itself), looked up once.
#[cfg(all(unix, not(target_env = "musl")))]
fn symbol(library: &str, name: &str) -> Result<*const u8, String> {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::sync::Mutex;
    static FOUND: Mutex<Option<HashMap<(String, String), usize>>> = Mutex::new(None);
    let key = (library.to_string(), name.to_string());
    let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&p) = found.get_or_insert_with(HashMap::new).get(&key) {
        return Ok(p as *const u8);
    }
    let c_name = CString::new(name).map_err(|_| format!("no C function `{name}`"))?;
    // SAFETY: C strings that live through the calls; a handle opened is
    // kept for the rest of the process.
    let p = unsafe {
        let handle = match library {
            "" => libc::RTLD_DEFAULT,
            lib => {
                let c_lib = CString::new(lib).map_err(|_| format!("no library `{lib}`"))?;
                let h = libc::dlopen(c_lib.as_ptr(), libc::RTLD_NOW);
                if h.is_null() {
                    return Err(format!("foreign flow `{name}`: no library `{lib}`"));
                }
                h
            }
        };
        libc::dlsym(handle, c_name.as_ptr())
    };
    if p.is_null() {
        let from = match library {
            "" => "the C library".to_string(),
            lib => format!("`{lib}`"),
        };
        return Err(format!("foreign flow: no C function `{name}` in {from}"));
    }
    found
        .get_or_insert_with(HashMap::new)
        .insert(key, p as usize);
    Ok(p as *const u8)
}

#[cfg(any(not(unix), target_env = "musl"))]
fn symbol(_library: &str, name: &str) -> Result<*const u8, String> {
    Err(format!(
        "foreign flow `{name}`: calls to C are not available on this system yet"
    ))
}

/// The address of the bytes of a text or bytes value (`address of v`).
pub fn address_of(v: &Value) -> Option<i64> {
    match v {
        Value::Text(t) => Some(t.as_str().as_ptr() as usize as i64),
        Value::Bytes(b) => Some(b.as_slice().as_ptr() as usize as i64),
        _ => None,
    }
}

/// A raw operation run on `dyn` values (the flows run with every value
/// `dyn`, spec/typed.md §5.3), by the name the parser gives it; `None` for
/// a name that is not one.
pub fn dyn_call(name: &str, args: &[Value]) -> Option<Result<Value, String>> {
    if let ("address of", [v]) = (name, args) {
        return Some(
            address_of(v)
                .map(Value::Int)
                .ok_or_else(|| format!("`address of` takes a text or bytes, not {}", v.kind())),
        );
    }
    let (op, n) = Raw::of_name(name)?;
    if n != usize::MAX && args.len() != n {
        return None;
    }
    let int = |i: usize| -> Result<i64, String> {
        match args.get(i) {
            Some(Value::Int(n)) => Ok(*n),
            _ => Err(format!("`{name}` takes integers")),
        }
    };
    Some((|| -> Result<Value, String> {
        // SAFETY (all below): raw memory, as the program says (§14.5).
        unsafe {
            Ok(match op {
                Raw::Load(k) => load(k, int(0)?)?,
                Raw::Store(k) => {
                    let raw = k.encode(&number(k, &args[1])?)?;
                    store(k, int(0)?, &raw);
                    Value::Missing
                }
                Raw::AtomicAdd(k, _) | Raw::AtomicSwap(k, _) => {
                    Value::Int(atomic(op, k, int(1)?, int(0)?, 0)?)
                }
                Raw::AtomicExchange(k, _) => {
                    Value::Bool(atomic(op, k, int(0)?, int(1)?, int(2)?)? == 1)
                }
                Raw::Fence(o) => {
                    fence(o);
                    Value::Missing
                }
                Raw::Allocate => Value::Int(allocate(int(0)?, int(1)?)?),
                Raw::Free => {
                    free(int(0)?);
                    Value::Missing
                }
                Raw::Copy => {
                    copy(int(0)?, int(1)?, int(2)?)?;
                    Value::Missing
                }
                Raw::BytesAt => Value::Bytes(bytes_at(int(0)?, int(1)?)?),
                Raw::Keep => Value::Missing,
                Raw::Foreign(_) => {
                    let sig = match args.first() {
                        Some(Value::Text(t)) => Signature::read(t.as_str()),
                        _ => None,
                    }
                    .ok_or("a foreign flow without its signature")?;
                    call_foreign(&sig, &args[1..])?
                }
                Raw::AddressOf | Raw::RecordLoad(_) | Raw::RecordStore => {
                    return Err(format!("`{name}` on `dyn` values"));
                }
            })
        }
    })())
}

/// The memory record operations on `dyn` values: `<record> at address`
/// (`load`) and `set <record> at address`, on the address, the record
/// (to store) and the layout.
pub fn dyn_record(store: bool, args: &[Value]) -> Result<Value, String> {
    let (Some(Value::Int(a)), Some(Value::Text(layout))) = (args.first(), args.last()) else {
        return Err("a memory record's operation on values of other types".into());
    };
    let layout = Layout::read(layout.as_str()).ok_or("a memory record's layout is damaged")?;
    // SAFETY: raw memory, as the program says (§14.5).
    unsafe {
        if store {
            let Some(Value::Record(r)) = args.get(1) else {
                return Err("`set ... at address` stores a record".into());
            };
            layout.store(*a, |n| r.get(n).cloned().unwrap_or(Value::Int(0)))?;
            return Ok(Value::Missing);
        }
        let fields = layout.load(*a)?;
        Ok(Value::record(fields.into_iter().collect()))
    }
}

/// A value stored as kind `k`: an integer, or a number for `float` (an
/// integer made one).
fn number(k: IntKind, v: &Value) -> Result<Value, String> {
    match (k.float, v) {
        (true, Value::Int(n)) => Ok(Value::Num(*n as f64)),
        (true, Value::Num(_)) | (false, Value::Int(_)) => Ok(v.clone()),
        _ => Err(format!("`set {} at address` stores a number", k.words())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(w: &str) -> IntKind {
        raw_kind(w).unwrap()
    }

    #[test]
    fn names_and_codes_round_trip() {
        for name in [
            "fence",
            "allocate bytes aligned to",
            "free",
            "copy bytes from address to address",
            "bytes at address",
            "keep alive",
            "signed 8 bit at address",
            "set unsigned 32 bit at address",
            "set address at address",
            "float 64 bit at address",
            "atomically add to signed 64 bit at address",
            "atomically swap into unsigned 32 bit at address",
            "atomically exchange address at address",
            "fence, acquire",
            "fence, release",
            "fence, acquire and release",
            "atomically add to signed 64 bit at address, relaxed",
            "atomically add to signed 64 bit at address, release",
            "atomically swap into unsigned 8 bit at address, acquire",
            "atomically exchange address at address, acquire and release",
        ] {
            let (op, _) = Raw::of_name(name).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(Raw::of_code(op.code()), Some(op), "{name}");
        }
        assert_eq!(
            Raw::of_name("atomically add to signed 64 bit at address, release"),
            Some((Raw::AtomicAdd(kind("signed 64 bit"), Order::Release), 2))
        );
        for name in [
            "atomically add to float 64 bit at address",
            "signed 32 bit little endian at address",
            "head at address",
            "fence, relaxed",
            "free, release",
            "signed 64 bit at address, acquire",
            "atomically add to signed 64 bit at address, sequentially",
        ] {
            assert!(Raw::of_name(name).is_none(), "{name}");
        }
        assert_eq!(
            Raw::of_code(Raw::RecordLoad(7).code()),
            Some(Raw::RecordLoad(7))
        );
        assert_eq!(Raw::of_code(16), None);
        assert_eq!(Raw::of_code(6 | (1 << 8)), None);
        // A fence is never relaxed; no order past acquire and release; no
        // order on anything but an atomic or a fence.
        assert_eq!(Raw::of_code(6 | (1 << 16)), None);
        assert_eq!(Raw::of_code(3 | (8 << 8) | (5 << 16)), None);
        assert_eq!(Raw::of_code(1 | (8 << 8) | (1 << 16)), None);
    }

    #[test]
    fn a_memory_record_is_laid_out_as_c_does() {
        let fields = [
            ("count".to_string(), kind("signed 64 bit")),
            ("size".to_string(), kind("unsigned 32 bit")),
            ("kind".to_string(), kind("unsigned 8 bit")),
        ];
        let l = Layout::of(&fields);
        assert_eq!(l.size, 16);
        assert_eq!(l.fields.iter().map(|f| f.2).collect::<Vec<_>>(), [0, 8, 12]);
        let back = Layout::read(&l.text()).unwrap();
        assert_eq!(back.size, 16);
        assert_eq!(back.fields.len(), 3);
        let small = Layout::of(&[
            ("a".to_string(), kind("unsigned 8 bit")),
            ("b".to_string(), kind("signed 16 bit")),
            ("c".to_string(), kind("unsigned 8 bit")),
        ]);
        assert_eq!(
            (small.size, small.fields[1].2, small.fields[2].2),
            (6, 2, 4)
        );
    }

    #[test]
    fn a_signature_round_trips() {
        let sig = Signature {
            name: "write".into(),
            library: String::new(),
            inputs: vec![
                kind("signed 32 bit"),
                kind("address"),
                kind("unsigned 64 bit"),
            ],
            gives: Some(kind("signed 64 bit")),
        };
        let back = Signature::read(&sig.text()).unwrap();
        assert_eq!(back.text(), sig.text());
        assert_eq!(back.inputs.len(), 3);
    }

    #[test]
    fn memory_is_read_and_written_and_checked() {
        let a = allocate(32, 8).unwrap();
        // SAFETY: inside the 32 bytes just allocated.
        unsafe {
            let k = kind("signed 16 bit");
            store(k, a, &encode(k, &Value::Int(-300)).unwrap());
            assert!(matches!(load(k, a), Ok(Value::Int(-300))));
            assert!(encode(kind("unsigned 8 bit"), &Value::Int(256)).is_err());
            let u = kind("unsigned 64 bit");
            store(u, a + 8, &(-1i64).to_ne_bytes());
            assert!(load(u, a + 8).is_err());
            let w = kind("signed 64 bit");
            assert_eq!(
                atomic(Raw::AtomicAdd(w, Order::SeqCst), w, a + 16, 5, 0),
                Ok(0)
            );
            assert_eq!(
                atomic(Raw::AtomicAdd(w, Order::SeqCst), w, a + 16, 1, 0),
                Ok(5)
            );
            assert!(atomic(Raw::AtomicAdd(w, Order::SeqCst), w, a + 17, 1, 0).is_err());
            free(a);
        }
        assert!(allocate(8, 3).is_err());
        assert!(allocate(-1, 8).is_err());
    }
}
