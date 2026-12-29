//! Typed images (spec/typed.md §6.11): a value of typed memory as bytes
//! that load straight back into typed memory, without a `Value` on the way.
//! `.prom-cache/selfhost-typed/` keeps what the prom parser gives for each
//! file this way.
//!
//! An image is the value's own bytes and those of every block it holds,
//! each block once, children before the blocks that hold them, with every
//! pointer written as the offset of its block in the image (and a text's
//! shared string as its number in a table of strings). Loading reads the
//! blocks into one allocation and walks the value by its layouts, turning
//! each offset back into an address in place. The blocks are immortal
//! (their count zero, spec/typed.md §4.5): never counted, never changed in
//! place, never freed, so one allocation holds them all and is kept for
//! the rest of the process; so are the strings.
//!
//! The walk is also the check that the image is a value of its type (what
//! the verifier is to a typed program kept in the user's cache, §6.10):
//! every offset is a block of the image, aligned, inside it and below the
//! block that holds it (so blocks never hold themselves), no two blocks
//! share a byte unless they are the same block of the same type, a list's
//! length is its room, every option of a choice is one of its options,
//! every byte of `yes/no` is 0 or 1, every text is UTF-8 with its length
//! and characters counted right, and nothing is there that an image does
//! not hold (`dyn` values, tables, extra fields). Anything else is not
//! loaded, and nothing of it is kept. What the walk cannot tell (a value of
//! the type that is not the one written) is what the entry's checksum and
//! key exclude, as for every entry of the cache.

use super::*;
use crate::typed::layout::Body;
use crate::value::{INLINE, KeptString};

/// The version of the format of images: the first word of every image.
const VERSION: u64 = 2;

/// How deeply blocks may be nested in an image: deeper values are neither
/// written nor loaded (as in `cache::value_codec`).
const MAX_DEPTH: u32 = 4_000;

/// The word of the empty list (a list's offset is never 2).
const EMPTY: u64 = 2;
/// The low three bits of the word of an option without fields of a choice
/// with fields, given as the block its layouts keep: `(k << 3) | FIXED`.
const FIXED: u64 = 4;
/// The low two bits of a text's [`TEXT_DATA_AT`] word in an image: `(n <<
/// 2) | SHARED` for string `n` of the table (never 0, a text kept in place,
/// nor 1, `missing`).
const SHARED: u64 = 2;

/// A fingerprint of the layouts of `t` and of every type it holds: two
/// tables give a type the same fingerprint exactly when values of it are
/// laid out the same, byte for byte, whatever their ids. An image is only
/// loaded with layouts of the fingerprint it was written with.
pub fn fingerprint(l: &Layouts, t: TypeId) -> u64 {
    let mut f = Print {
        d: vec![],
        order: vec![t],
        index: HashMap::from([(t.0, 0)]),
    };
    f.put(VERSION);
    f.put(u64::from(cfg!(target_endian = "little")));
    f.put(std::mem::size_of::<usize>() as u64);
    f.put(std::mem::size_of::<Text>() as u64);
    for n in [
        HEAD,
        LIST_LEN,
        LIST_CAP,
        LIST_ITEMS,
        OUTSIDE_TEXT,
        OUTSIDE_EXTRA,
        OUTSIDE_SIZE,
    ] {
        f.put(n as u64);
    }
    // Each type by the order it is first met in, from `t`.
    let mut k = 0;
    while k < f.order.len() {
        let layout = l.get(f.order[k]);
        k += 1;
        f.put(layout.size as u64);
        f.put(layout.align as u64);
        match &layout.kind {
            Kind::Integer => f.put(0),
            Kind::Number => f.put(1),
            Kind::YesNo => f.put(2),
            Kind::Text => f.put(3),
            Kind::Bytes => f.put(12),
            Kind::Unit => f.put(4),
            Kind::Dyn => f.put(5),
            Kind::Choice { options } => {
                f.put(6);
                f.put(options.len() as u64);
                for o in options.iter() {
                    f.text(o.as_str());
                }
            }
            Kind::List { item } => {
                f.put(7);
                f.ty(*item);
            }
            Kind::Table { item, keys } => {
                f.put(match keys {
                    crate::types::Keys::Text => 8,
                    crate::types::Keys::Integer => 13,
                });
                f.ty(*item);
            }
            Kind::Optional { inner, niche } => {
                f.put(9);
                f.ty(*inner);
                match *niche {
                    Niche::Same => f.put(0),
                    Niche::Null => f.put(1),
                    Niche::Text => f.put(2),
                    Niche::Byte(b) => {
                        f.put(3);
                        f.put(u64::from(b));
                    }
                    Niche::Flag { flag, at } => {
                        f.put(4);
                        f.put(flag as u64);
                        f.put(at as u64);
                    }
                }
            }
            Kind::Record { body, boxed } => {
                f.put(10);
                f.put(u64::from(*boxed));
                f.body(body);
            }
            Kind::Variant(v) => {
                f.put(11);
                f.put(u64::from(v.in_place));
                f.put(v.options.len() as u64);
                for o in v.options.iter() {
                    f.text(o.name.as_str());
                    f.put(u64::from(o.fixed.is_some()));
                    f.body(&o.body);
                }
            }
        }
    }
    crate::cache::hash128(&[&f.d]) as u64
}

/// What [`fingerprint`] hashes, as it is written.
struct Print {
    d: Vec<u8>,
    /// The types met, in order.
    order: Vec<TypeId>,
    /// Each type met: its place in `order`.
    index: HashMap<u32, u64>,
}

impl Print {
    fn put(&mut self, n: u64) {
        self.d.extend_from_slice(&n.to_le_bytes());
    }

    fn text(&mut self, s: &str) {
        self.put(s.len() as u64);
        self.d.extend_from_slice(s.as_bytes());
    }

    /// A type, by the order it was first met in.
    fn ty(&mut self, t: TypeId) {
        let n = self.order.len() as u64;
        let n = *self.index.entry(t.0).or_insert(n);
        if n == self.order.len() as u64 {
            self.order.push(t);
        }
        self.put(n);
    }

    fn body(&mut self, b: &Body) {
        self.put(b.fields.len() as u64);
        for f in b.fields.iter() {
            self.text(f.name.as_str());
            self.ty(f.ty);
            self.put(f.offset as u64);
            self.put(f.bit.map_or(u64::MAX, u64::from));
        }
        self.put(b.extra.map_or(u64::MAX, |e| e as u64));
        self.put(b.absent as u64);
        self.put(b.size as u64);
    }
}

/// The image of the value of type `t` at `p`, for layouts of fingerprint
/// `fp`; `None` when it holds what an image does not (a `dyn` value, a
/// table, extra fields) or is nested deeper than [`MAX_DEPTH`].
///
/// # Safety
///
/// `p` holds a value of `t` made with `l` ([module docs](super)).
pub unsafe fn encode(l: &Layouts, t: TypeId, fp: u64, p: *const u8) -> Option<Vec<u8>> {
    let size = l.get(t).size;
    let mut e = Enc {
        l,
        // Word 0 is no block: an offset is never 0.
        arena: vec![0],
        seen: HashMap::new(),
        strings: HashMap::new(),
        table: vec![],
        depth: 0,
    };
    let mut root = vec![0u64; size.div_ceil(8)];
    // SAFETY: `p` holds a value of `t`, `root` is room for its bytes.
    unsafe {
        ptr::copy_nonoverlapping(p, root.as_mut_ptr() as *mut u8, size);
        if !e.value(t, p, root.as_mut_ptr() as *mut u8) {
            return None;
        }
    }
    let mut out: Vec<u8> = vec![];
    let word = |out: &mut Vec<u8>, w: u64| out.extend_from_slice(&w.to_ne_bytes());
    word(&mut out, VERSION);
    word(&mut out, fp);
    word(&mut out, e.table.len() as u64);
    word(&mut out, root.len() as u64);
    word(&mut out, e.arena.len() as u64);
    for s in &e.table {
        word(&mut out, s.len() as u64);
        out.extend_from_slice(s.as_bytes());
        out.resize(out.len().next_multiple_of(8), 0);
    }
    for w in root.iter().chain(&e.arena) {
        word(&mut out, *w);
    }
    Some(out)
}

/// [`encode`] of `v`, a value of type `t`, made typed first; `None` also
/// when `v` does not have the type.
pub fn encode_value(l: &Layouts, t: TypeId, fp: u64, v: &Value) -> Option<Vec<u8>> {
    let mut room = vec![0u64; l.get(t).size.div_ceil(8).max(1)];
    let p = room.as_mut_ptr() as *mut u8;
    // SAFETY: zeroed room for a value of `t`; what is made there is
    // dropped after.
    unsafe {
        let made = l.adopt_at(t, v, p);
        let out = match made {
            Ok(()) => encode(l, t, fp, p),
            Err(_) => None,
        };
        l.drop_value(t, p);
        out
    }
}

struct Enc<'l> {
    l: &'l Layouts,
    arena: Vec<u64>,
    /// Each block written, by its address: its offset.
    seen: HashMap<usize, u64>,
    /// Each shared string, by its address: its number in `table`.
    strings: HashMap<usize, u64>,
    table: Vec<String>,
    depth: u32,
}

impl Enc<'_> {
    /// Writes at `dst` (a copy of the bytes at `src`) the image of the
    /// value of type `t` at `src`: its pointers made offsets.
    unsafe fn value(&mut self, t: TypeId, src: *const u8, dst: *mut u8) -> bool {
        if self.depth >= MAX_DEPTH {
            return false;
        }
        self.depth += 1;
        // SAFETY: as the caller promises.
        let ok = unsafe { self.value_in(t, src, dst) };
        self.depth -= 1;
        ok
    }

    unsafe fn value_in(&mut self, t: TypeId, src: *const u8, dst: *mut u8) -> bool {
        let l = self.l;
        // SAFETY: a value of `t` at `src`, its bytes at `dst`.
        unsafe {
            match &l.get(t).kind {
                Kind::Integer | Kind::Number | Kind::YesNo | Kind::Unit => true,
                Kind::Text => self.text(src, dst),
                // Not kept in images: nothing that is kept holds bytes.
                Kind::Bytes | Kind::Dyn | Kind::Table { .. } => false,
                Kind::Choice { .. } => {
                    let w = rd_ptr(src);
                    if w.is_null() {
                        return false;
                    }
                    if w.addr() & 1 == 1 {
                        return true;
                    }
                    let off = self.block(w, HEAD + 24, |e, s, d| e.text(s.add(HEAD), d.add(HEAD)));
                    self.put(dst, off)
                }
                Kind::List { item } => {
                    let b = rd_ptr(src);
                    if b.is_null() {
                        return false;
                    }
                    let (len, _) = list_len_cap(b);
                    if b == empty_list() || len == 0 {
                        (dst as *mut u64).write(EMPTY);
                        return true;
                    }
                    let size = l.get(*item).size;
                    let off = self.block(b, LIST_ITEMS + len * size, |e, s, d| {
                        (d.add(LIST_CAP) as *mut u64).write(len as u64);
                        (0..len).all(|i| {
                            let at = LIST_ITEMS + i * size;
                            e.value(*item, s.add(at), d.add(at))
                        })
                    });
                    self.put(dst, off)
                }
                Kind::Optional { inner, niche } => {
                    if *niche != Niche::Same && l.is_missing(t, src) {
                        if let Niche::Flag { at, .. } = niche {
                            ptr::write_bytes(dst.add(*at), 0, l.get(*inner).size);
                        }
                        return true;
                    }
                    let at = match niche {
                        Niche::Flag { at, .. } => *at,
                        _ => 0,
                    };
                    self.value(*inner, src.add(at), dst.add(at))
                }
                Kind::Record { body, boxed: false } => self.body(body, src, dst),
                Kind::Record { body, boxed: true } => {
                    let b = rd_ptr(src);
                    if b.is_null() {
                        return false;
                    }
                    let off = self.block(b, HEAD + body.size, |e, s, d| {
                        e.body(body, s.add(HEAD), d.add(HEAD))
                    });
                    self.put(dst, off)
                }
                Kind::Variant(v) if v.in_place => {
                    // The option word and the body in place; an answer
                    // outside the list, the block of its text (as a
                    // choice's), with no extra fields.
                    let w = rd_ptr(src);
                    if w.is_null() {
                        return false;
                    }
                    if w.addr() & 1 == 1 {
                        return match v.options.get(w.addr() >> 1) {
                            Some(o) => self.body(&o.body, src, dst),
                            None => false,
                        };
                    }
                    if !rd_ptr(src.add(crate::typed::layout::VARIANT_EXTRA)).is_null() {
                        return false;
                    }
                    let off = self.block(w, HEAD + 24, |e, s, d| e.text(s.add(HEAD), d.add(HEAD)));
                    self.put(dst, off)
                }
                Kind::Variant(v) => {
                    let b = rd_ptr(src);
                    if b.is_null() {
                        return false;
                    }
                    if let Some(k) = v
                        .options
                        .iter()
                        .position(|o| o.fixed.as_ref().is_some_and(|f| f.block() == b))
                    {
                        (dst as *mut u64).write(((k as u64) << 3) | FIXED);
                        return true;
                    }
                    let option = (b.add(HEAD) as *const u64).read();
                    let off = if option == OUTSIDE {
                        self.block(b, HEAD + OUTSIDE_SIZE, |e, s, d| {
                            rd_ptr(s.add(HEAD + OUTSIDE_EXTRA)).is_null()
                                && e.text(s.add(HEAD + OUTSIDE_TEXT), d.add(HEAD + OUTSIDE_TEXT))
                        })
                    } else {
                        let Some(o) = v.options.get(option as usize) else {
                            return false;
                        };
                        self.block(b, HEAD + o.body.size, |e, s, d| {
                            e.body(&o.body, s.add(HEAD), d.add(HEAD))
                        })
                    };
                    self.put(dst, off)
                }
            }
        }
    }

    /// Writes offset `off` at `dst`, when the block was written.
    unsafe fn put(&mut self, dst: *mut u8, off: Option<u64>) -> bool {
        match off {
            // SAFETY: a pointer word.
            Some(off) => unsafe {
                (dst as *mut u64).write(off);
                true
            },
            None => false,
        }
    }

    unsafe fn body(&mut self, body: &Body, src: *const u8, dst: *mut u8) -> bool {
        // SAFETY: a body of `body` at `src`, its bytes at `dst`.
        unsafe {
            body.extra.is_none_or(|e| rd_ptr(src.add(e)).is_null())
                && body
                    .fields
                    .iter()
                    .all(|f| self.value(f.ty, src.add(f.offset), dst.add(f.offset)))
        }
    }

    unsafe fn text(&mut self, src: *const u8, dst: *mut u8) -> bool {
        // SAFETY: a text at `src`.
        unsafe {
            let data = rd_ptr(src.add(TEXT_DATA_AT)).addr();
            if data == 0 {
                return true;
            }
            if data == 1 {
                return false;
            }
            let Some((addr, whole)) = (*(src as *const Text)).shared_whole() else {
                return false;
            };
            let n = match self.strings.get(&addr) {
                Some(&n) => n,
                None => {
                    let n = self.table.len() as u64;
                    self.table.push(whole.to_string());
                    self.strings.insert(addr, n);
                    n
                }
            };
            (dst.add(TEXT_DATA_AT) as *mut u64).write((n << 2) | SHARED);
            true
        }
    }

    /// The offset of block `b` (`size` bytes) in the image: written once,
    /// after the blocks it holds, its count zero; `fill` makes the image of
    /// what it holds from the block (`s`) into its copy (`d`).
    unsafe fn block(
        &mut self,
        b: *mut u8,
        size: usize,
        fill: impl FnOnce(&mut Self, *const u8, *mut u8) -> bool,
    ) -> Option<u64> {
        if let Some(&off) = self.seen.get(&b.addr()) {
            return Some(off);
        }
        let mut copy = vec![0u64; size.div_ceil(8)];
        let d = copy.as_mut_ptr() as *mut u8;
        // SAFETY: a block of `size` bytes, and room for them.
        unsafe { ptr::copy_nonoverlapping(b, d, size) };
        copy[0] = 0;
        if !fill(self, b, d) {
            return None;
        }
        let off = (self.arena.len() * 8) as u64;
        self.arena.extend_from_slice(&copy);
        self.seen.insert(b.addr(), off);
        Some(off)
    }
}

/// A value loaded from an image: its bytes, which hold blocks and strings
/// kept for the rest of the process.
pub struct Loaded {
    ty: TypeId,
    root: Box<[u64]>,
}

// SAFETY: everything the value holds is immortal and never changed.
unsafe impl Send for Loaded {}
// SAFETY: as above.
unsafe impl Sync for Loaded {}

impl Loaded {
    pub fn ty(&self) -> TypeId {
        self.ty
    }

    /// The value, at its address: to be copied ([`Layouts::copy`]), never
    /// dropped.
    pub fn as_ptr(&self) -> *const u8 {
        self.root.as_ptr() as *const u8
    }
}

/// Loads `bytes`, an image of a value of type `t`, with layouts `l` of
/// fingerprint `fp` ([`fingerprint`]); `None` when it is not a sound image
/// of a value of `t` written for those layouts (then nothing is kept).
pub fn load(l: &Layouts, t: TypeId, fp: u64, bytes: &[u8]) -> Option<Loaded> {
    let mut at = 0usize;
    let mut word = || -> Option<u64> {
        let w = bytes.get(at..at.checked_add(8)?)?;
        at += 8;
        Some(u64::from_ne_bytes(w.try_into().ok()?))
    };
    if word()? != VERSION || word()? != fp {
        return None;
    }
    let (n_strings, root_words, arena_words) = (word()?, word()?, word()?);
    drop(word);
    let mut strings = Vec::with_capacity(usize::try_from(n_strings).ok()?.min(bytes.len() / 8));
    for _ in 0..n_strings {
        let n = usize::try_from(u64::from_ne_bytes(
            bytes.get(at..at.checked_add(8)?)?.try_into().ok()?,
        ))
        .ok()?;
        at += 8;
        let s = bytes.get(at..at.checked_add(n)?)?;
        strings.push(KeptString::new(String::from_utf8(s.to_vec()).ok()?));
        at = at.checked_add(n)?.next_multiple_of(8);
    }
    let size = l.get(t).size;
    let root_words = usize::try_from(root_words).ok()?;
    let arena_words = usize::try_from(arena_words).ok()?;
    if root_words != size.div_ceil(8) || arena_words == 0 {
        return None;
    }
    let rest = bytes.get(at..)?;
    if rest.len() != root_words.checked_add(arena_words)?.checked_mul(8)? {
        return None;
    }
    let mut root = vec![0u64; root_words.max(1)].into_boxed_slice();
    // Held as a raw pointer from here on, never as the box: the blocks'
    // addresses written into the value keep its provenance, which moving
    // the box would invalidate.
    let arena = Arena(Box::into_raw(vec![0u64; arena_words].into_boxed_slice()));
    let base = arena.0 as *mut u8;
    // SAFETY: the bytes are there (checked above), the room too.
    unsafe {
        ptr::copy_nonoverlapping(rest.as_ptr(), root.as_mut_ptr() as *mut u8, root_words * 8);
        ptr::copy_nonoverlapping(rest.as_ptr().add(root_words * 8), base, arena_words * 8);
    }
    let len = arena_words * 8;
    let mut f = Fix {
        l,
        base,
        len,
        owner: vec![FREE; arena_words],
        strings: &strings,
        depth: 0,
    };
    // SAFETY: `root` is room for a value of `t`; the walk checks every
    // part of it before it is read as such.
    let sound = unsafe { f.value(t, root.as_mut_ptr() as *mut u8, len) };
    if !sound {
        // SAFETY: made by `Box::into_raw` above; nothing points into it.
        drop(unsafe { Box::from_raw(arena.0) });
        return None;
    }
    // The blocks and strings the value holds live as long as the process.
    KEPT.lock().unwrap_or_else(|e| e.into_inner()).push(arena);
    for s in strings {
        s.keep();
    }
    Some(Loaded { ty: t, root })
}

/// The blocks of an image, as the pointer its box was turned into.
struct Arena(*mut [u64]);

// SAFETY: immortal blocks, never changed once loaded.
unsafe impl Send for Arena {}

/// The blocks of every image loaded, kept for the rest of the process.
static KEPT: std::sync::Mutex<Vec<Arena>> = std::sync::Mutex::new(vec![]);

/// What [`Fix::owner`] says of a word of the image.
const FREE: u32 = 0;
const INSIDE: u32 = 1;
/// The first word of the block of an answer outside the list of a choice;
/// the first word of a block of type `t` is `t + 3`.
const ANSWER: u32 = 2;

struct Fix<'l> {
    l: &'l Layouts,
    base: *mut u8,
    /// The bytes of the image's blocks.
    len: usize,
    /// For each word of the blocks: free, the start of a block (of which
    /// type), or inside one.
    owner: Vec<u32>,
    strings: &'l [KeptString],
    depth: u32,
}

/// What [`Fix::claim`] finds at an offset.
enum Claim {
    Bad,
    /// A block already loaded, as the same type: its address.
    Seen(*mut u8),
    /// A block to load now: its address.
    New(*mut u8),
}

impl Fix<'_> {
    /// Checks and loads the value of type `t` at `p`, every block it holds
    /// starting below offset `limit`: whether it is sound.
    unsafe fn value(&mut self, t: TypeId, p: *mut u8, limit: usize) -> bool {
        if self.depth >= MAX_DEPTH {
            return false;
        }
        self.depth += 1;
        // SAFETY: as the caller promises.
        let ok = unsafe { self.value_in(t, p, limit) };
        self.depth -= 1;
        ok
    }

    unsafe fn value_in(&mut self, t: TypeId, p: *mut u8, limit: usize) -> bool {
        let l = self.l;
        let tag = match t.0.checked_add(3) {
            Some(tag) => tag,
            None => return false,
        };
        // SAFETY: `p` is room for a value of `t` (the caller's promise);
        // each block is read only once `claim` found it inside the image.
        unsafe {
            match &l.get(t).kind {
                Kind::Integer | Kind::Unit => true,
                Kind::Number | Kind::YesNo => *p <= 1,
                Kind::Text => self.text(p),
                Kind::Bytes | Kind::Dyn | Kind::Table { .. } => false,
                Kind::Choice { options } => {
                    let w = (p as *const u64).read();
                    if w & 1 == 1 {
                        return (w >> 1) < options.len() as u64;
                    }
                    match self.claim(w, HEAD + 24, ANSWER, limit) {
                        Claim::Bad => false,
                        Claim::Seen(b) => {
                            wr_ptr(p, b);
                            true
                        }
                        Claim::New(b) => {
                            (b as *mut isize).write(IMMORTAL);
                            wr_ptr(p, b);
                            self.text(b.add(HEAD))
                        }
                    }
                }
                Kind::List { item } => {
                    let w = (p as *const u64).read();
                    if w == EMPTY {
                        wr_ptr(p, empty_list());
                        return true;
                    }
                    let Some(head) = self.at(w, LIST_ITEMS, limit) else {
                        return false;
                    };
                    let (len, cap) = list_len_cap(head);
                    let isz = l.get(*item).size;
                    let Some(size) = len.checked_mul(isz).and_then(|n| n.checked_add(LIST_ITEMS))
                    else {
                        return false;
                    };
                    if len != cap || len == 0 {
                        return false;
                    }
                    match self.claim(w, size, tag, limit) {
                        Claim::Bad => false,
                        Claim::Seen(b) => {
                            wr_ptr(p, b);
                            true
                        }
                        Claim::New(b) => {
                            (b as *mut isize).write(IMMORTAL);
                            wr_ptr(p, b);
                            let below = w as usize;
                            (0..len).all(|i| self.value(*item, b.add(LIST_ITEMS + i * isz), below))
                        }
                    }
                }
                Kind::Optional { inner, niche } => match *niche {
                    Niche::Same => self.value(*inner, p, limit),
                    Niche::Null => (p as *const u64).read() == 0 || self.value(*inner, p, limit),
                    Niche::Text => {
                        (p.add(TEXT_DATA_AT) as *const u64).read() == 1
                            || self.value(*inner, p, limit)
                    }
                    Niche::Byte(b) => *p == b || self.value(*inner, p, limit),
                    Niche::Flag { flag, at } => match *p.add(flag) {
                        1 => {
                            ptr::write_bytes(p.add(at), 0, l.get(*inner).size);
                            true
                        }
                        0 => self.value(*inner, p.add(at), limit),
                        _ => false,
                    },
                },
                Kind::Record { body, boxed: false } => self.body(body, p, limit),
                Kind::Record { body, boxed: true } => {
                    let w = (p as *const u64).read();
                    match self.claim(w, HEAD + body.size, tag, limit) {
                        Claim::Bad => false,
                        Claim::Seen(b) => {
                            wr_ptr(p, b);
                            true
                        }
                        Claim::New(b) => {
                            (b as *mut isize).write(IMMORTAL);
                            wr_ptr(p, b);
                            self.body(body, b.add(HEAD), w as usize)
                        }
                    }
                }
                Kind::Variant(v) if v.in_place => {
                    let w = (p as *const u64).read();
                    if w & 1 == 1 {
                        return match v.options.get((w >> 1) as usize) {
                            Some(o) => self.body(&o.body, p, limit),
                            None => false,
                        };
                    }
                    if !rd_ptr(p.add(crate::typed::layout::VARIANT_EXTRA)).is_null() {
                        return false;
                    }
                    match self.claim(w, HEAD + 24, ANSWER, limit) {
                        Claim::Bad => false,
                        Claim::Seen(b) => {
                            wr_ptr(p, b);
                            true
                        }
                        Claim::New(b) => {
                            (b as *mut isize).write(IMMORTAL);
                            wr_ptr(p, b);
                            self.text(b.add(HEAD))
                        }
                    }
                }
                Kind::Variant(v) => {
                    let w = (p as *const u64).read();
                    if w & 7 == FIXED {
                        return match v
                            .options
                            .get((w >> 3) as usize)
                            .and_then(|o| o.fixed.as_ref())
                        {
                            Some(f) => {
                                wr_ptr(p, f.block());
                                true
                            }
                            None => false,
                        };
                    }
                    let Some(head) = self.at(w, HEAD + 8, limit) else {
                        return false;
                    };
                    let option = (head.add(HEAD) as *const u64).read();
                    let (size, o) = if option == OUTSIDE {
                        (HEAD + OUTSIDE_SIZE, None)
                    } else {
                        match v.options.get(option as usize) {
                            Some(o) => (HEAD + o.body.size, Some(o)),
                            None => return false,
                        }
                    };
                    match self.claim(w, size, tag, limit) {
                        Claim::Bad => false,
                        Claim::Seen(b) => {
                            wr_ptr(p, b);
                            true
                        }
                        Claim::New(b) => {
                            (b as *mut isize).write(IMMORTAL);
                            wr_ptr(p, b);
                            match o {
                                Some(o) => self.body(&o.body, b.add(HEAD), w as usize),
                                None => {
                                    rd_ptr(b.add(HEAD + OUTSIDE_EXTRA)).is_null()
                                        && self.text(b.add(HEAD + OUTSIDE_TEXT))
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    unsafe fn body(&mut self, body: &Body, base: *mut u8, limit: usize) -> bool {
        let l = self.l;
        // SAFETY: room for a body of `body` at `base`.
        unsafe {
            body.extra.is_none_or(|e| rd_ptr(base.add(e)).is_null())
                && body.fields.iter().all(|f| {
                    self.value(f.ty, base.add(f.offset), limit)
                        && f.bit.is_none_or(|b| {
                            !bit(base.add(body.absent), b) || l.is_missing(f.ty, base.add(f.offset))
                        })
                })
        }
    }

    /// Checks and loads the text at `p`: kept in place, or a view of a
    /// string of the table.
    unsafe fn text(&mut self, p: *mut u8) -> bool {
        // SAFETY: room for a text at `p`.
        unsafe {
            let data = (p.add(TEXT_DATA_AT) as *const u64).read();
            let head: [u8; 16] = *(p as *const [u8; 16]);
            if data == 0 {
                let n = head[0] as usize;
                // The bytes after the text are zero (read as one number:
                // byte `i` is bits `8 i` to `8 i + 7`).
                let after = u128::from_le_bytes(head).checked_shr(8 * (2 + n as u32));
                if n > INLINE || after.is_some_and(|w| w != 0) {
                    return false;
                }
                let s = &head[2..2 + n];
                // Most are ASCII: a character a byte.
                if s.is_ascii() {
                    return head[1] as usize == n;
                }
                return std::str::from_utf8(s).is_ok_and(|s| s.chars().count() == head[1] as usize);
            }
            if data & 3 != SHARED {
                return false;
            }
            match self.strings.get((data >> 2) as usize) {
                Some(s) if s.fits(&head) => {
                    wr_ptr(p.add(TEXT_DATA_AT), s.data() as *mut u8);
                    true
                }
                _ => false,
            }
        }
    }

    /// The address of offset `w` when `bytes` from there are inside the
    /// image, aligned, and below `limit`.
    fn at(&self, w: u64, bytes: usize, limit: usize) -> Option<*mut u8> {
        let off = usize::try_from(w).ok()?;
        if off < 8 || !off.is_multiple_of(8) || off >= limit || off.checked_add(bytes)? > self.len {
            return None;
        }
        // SAFETY: inside the image (checked).
        Some(unsafe { self.base.add(off) })
    }

    /// Takes the `size` bytes at offset `w` as a block of `tag`: a block
    /// already taken as one of `tag` is seen again; a block taking a byte of
    /// another is bad.
    fn claim(&mut self, w: u64, size: usize, tag: u32, limit: usize) -> Claim {
        let Some(b) = self.at(w, size, limit) else {
            return Claim::Bad;
        };
        let first = w as usize / 8;
        let words = size.div_ceil(8).max(1);
        match self.owner[first] {
            FREE => {}
            t if t == tag => return Claim::Seen(b),
            _ => return Claim::Bad,
        }
        let rest = &mut self.owner[first..first + words];
        // No word taken (`FREE` is 0): or-ed together, which is quicker
        // than stopping at the first.
        if rest.iter().fold(FREE, |a, &o| a | o) != FREE {
            return Claim::Bad;
        }
        rest.fill(INSIDE);
        rest[0] = tag;
        Claim::New(b)
    }
}
