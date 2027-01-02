//! The unsafe core of typed values: counted blocks, and copy, drop,
//! compare, `ToDyn` and `FromDyn` driven by the layouts' tables
//! (spec/typed.md §3, §4.1). Generated code will do the same with the same
//! offsets; until then this is the reference, tested under Miri.
//!
//! Every function here takes the address of a value of a [`TypeId`]
//! (`p`, `src`, `dst`): memory at least `Layout::size` bytes long, aligned
//! to 8, holding a value of that type made by these functions. A value
//! must not outlive the [`Layouts`] it was made with (an option without
//! fields points at a block the layouts keep, [`Fixed`]).
//!
//! **Zero is safe to drop.** Memory of all zero bytes is, for every
//! layout, something [`Layouts::drop_value`] frees nothing for (a null
//! block, an empty text kept in place, the `Value` `Text("")`), so
//! `FromDyn` fills zeroed memory, links each block in as soon as it is
//! made, and on a failure the caller drops what is there.

use super::layout::{Direct, Kind, Layouts, Niche, Ptr, Variant};
use crate::types::TypeId;
use crate::value::count;
use crate::value::{Bytes, Entries, Name, TEXT_DATA_AT, TableHasher, Text, Value, name_kind};
use std::collections::HashMap;
use std::ptr;
use std::sync::atomic::AtomicIsize;

/// The count of a block: a word at its start.
pub const HEAD: usize = 8;
/// The most options of a choice whose items a list frees with their sizes
/// found once ([`Layouts::drop_variants`]).
const SIMPLE_OPTIONS: usize = 16;
/// A list's block: the count, the length, the room, then the items.
pub const LIST_LEN: usize = 8;
pub const LIST_CAP: usize = 16;
pub const LIST_ITEMS: usize = 24;
/// In a choice with fields' block, after the count: the option (a word),
/// then the option's fields ([`super::layout::VariantOption::body`]).
pub const VARIANT_FIELDS: usize = 8;
/// The option word of an answer outside the list of a choice with fields;
/// the answer's text follows, then the `extra` word.
pub const OUTSIDE: u64 = u64::MAX;
pub const OUTSIDE_TEXT: usize = 8;
pub const OUTSIDE_EXTRA: usize = 32;
pub const OUTSIDE_SIZE: usize = 40;
/// The count of a block that is never changed: the block lives as long as
/// whatever made it (the empty list, [`Fixed`] blocks). Counts are signed
/// ([`count`]): above zero, the block is one thread's; below, it is shared
/// between threads (spec/typed.md §4.5).
pub const IMMORTAL: isize = count::IMMORTAL;

/// A block made by Rust code: the count, then `data`.
#[repr(C)]
struct Boxed<T> {
    count: AtomicIsize,
    data: T,
}

// A text a block holds (an answer outside the list) is the word after the
// count, where generated code reads it.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::offset_of!(Boxed<Text>, data) == HEAD);

/// A table's block: where each key's item is, and the items in place,
/// `stride` bytes each (in words, so that they are aligned to 8).
struct TableData {
    index: TableIndex,
    items: Vec<u64>,
}

/// Where each key of a table has its item. A table of at most
/// [`SMALL_TABLE`] keys keeps them in a list, looked through in order: for
/// so few short keys, comparing them is quicker than hashing one with
/// SipHash (and no list is long enough for keys made to collide to cost
/// anything). A larger table hashes its keys ([`TableHasher`]). A table
/// keyed by integers (`table of X by integer`) hashes them with
/// [`IntHasher`], from its first key on: an empty table is `Small` until
/// a key says which it is. The maps are boxed, so that the index is three
/// words and a table's block stays small. Nothing depends on the order of
/// any (the ways through a table's entries sort them, spec/typed.md §6.13).
// The boxes keep the index three words (a block of 56 bytes for a table):
// unboxed, the two maps make it seven.
#[allow(clippy::box_collection)]
#[derive(Clone)]
enum TableIndex {
    Small(Vec<(Text, u32)>),
    Hashed(Box<HashMap<Text, u32, TableHasher>>),
    Ints(Box<HashMap<i64, u32, IntHasher>>),
}

/// A key of a table: a text, or an integer for a table keyed by integers.
#[derive(Clone, Copy, Debug)]
pub(crate) enum TKey<'a> {
    Text(&'a Text),
    Int(i64),
}

impl TKey<'_> {
    /// The key as a message shows it: a text in quotes, an integer as it
    /// is written.
    pub(crate) fn shown(self) -> String {
        match self {
            TKey::Text(t) => format!("\"{}\"", t.as_str()),
            TKey::Int(n) => n.to_string(),
        }
    }
}

/// The hasher of tables keyed by integers: a multiply folded to 64 bits
/// (the high and low halves of a 128-bit product xored), keyed with a
/// secret drawn at random for each table (from the bits of std's
/// `RandomState`, which the system gives), so that keys made to fall in
/// one bucket cannot be chosen without knowing it. Much quicker than
/// SipHash on one word.
#[derive(Clone)]
pub(crate) struct IntHasher {
    seed: u64,
}

impl Default for IntHasher {
    fn default() -> IntHasher {
        use std::cell::Cell;
        use std::hash::BuildHasher;
        thread_local! {
            static NEXT: Cell<u64> = Cell::new(std::hash::RandomState::new().hash_one(0x5eed_u64) | 1);
        }
        let seed = NEXT.with(|n| {
            let s = n.get();
            n.set(s.wrapping_add(0x9e37_79b9_7f4a_7c15));
            s
        });
        IntHasher { seed }
    }
}

impl std::hash::BuildHasher for IntHasher {
    type Hasher = IntHash;

    #[inline]
    fn build_hasher(&self) -> IntHash {
        IntHash {
            seed: self.seed,
            h: 0,
        }
    }
}

/// What [`IntHasher`] builds: it hashes one integer.
pub(crate) struct IntHash {
    seed: u64,
    h: u64,
}

impl std::hash::Hasher for IntHash {
    #[inline]
    fn finish(&self) -> u64 {
        self.h
    }

    #[inline]
    fn write_i64(&mut self, k: i64) {
        let p = u128::from((k as u64) ^ self.seed) * 0x2d35_8dcc_aa6c_78a5_u128;
        self.h = (p as u64) ^ ((p >> 64) as u64);
    }

    fn write(&mut self, bytes: &[u8]) {
        // Only integers are hashed with it; anything else, slowly.
        for &b in bytes {
            self.write_i64(i64::from(b) ^ (self.h as i64));
        }
    }
}

// Three words: a table's block is its count, its index and its items.
const _: () = assert!(std::mem::size_of::<TableIndex>() == 3 * std::mem::size_of::<usize>());

/// The keys of a [`TableIndex`] keyed by text and the places of their
/// items.
enum TableIter<'a> {
    Small(std::slice::Iter<'a, (Text, u32)>),
    Hashed(std::collections::hash_map::Iter<'a, Text, u32>),
    Ints,
}

impl<'a> Iterator for TableIter<'a> {
    type Item = (&'a Text, u32);

    #[inline]
    fn next(&mut self) -> Option<(&'a Text, u32)> {
        match self {
            TableIter::Small(it) => it.next().map(|(k, i)| (k, *i)),
            TableIter::Hashed(it) => it.next().map(|(k, i)| (k, *i)),
            TableIter::Ints => None,
        }
    }
}

/// The most keys a table keeps in a list ([`TableIndex::Small`]).
const SMALL_TABLE: usize = 8;

impl TableIndex {
    fn new() -> TableIndex {
        TableIndex::Small(Vec::new())
    }

    fn with_capacity(n: usize) -> TableIndex {
        if n <= SMALL_TABLE {
            TableIndex::Small(Vec::with_capacity(n))
        } else {
            TableIndex::Hashed(Box::new(HashMap::with_capacity_and_hasher(
                n,
                TableHasher::default(),
            )))
        }
    }

    fn with_capacity_ints(n: usize) -> TableIndex {
        TableIndex::Ints(Box::new(HashMap::with_capacity_and_hasher(
            n,
            IntHasher::default(),
        )))
    }

    fn len(&self) -> usize {
        match self {
            TableIndex::Small(v) => v.len(),
            TableIndex::Hashed(m) => m.len(),
            TableIndex::Ints(m) => m.len(),
        }
    }

    #[inline]
    fn get(&self, key: TKey) -> Option<u32> {
        match (self, key) {
            (TableIndex::Small(v), TKey::Text(key)) => {
                v.iter().find(|(k, _)| k.is(key.as_str())).map(|&(_, i)| i)
            }
            (TableIndex::Hashed(m), TKey::Text(key)) => m.get(key.as_str()).copied(),
            (TableIndex::Ints(m), TKey::Int(key)) => m.get(&key).copied(),
            // An empty table, or (never, the TIR being typed) a key of the
            // other kind.
            _ => None,
        }
    }

    /// The place of `key`, and whether it was there; a new key gets
    /// `next`.
    #[inline]
    fn find_or_insert(&mut self, key: TKey, next: u32) -> (u32, bool) {
        match (&mut *self, key) {
            (TableIndex::Small(v), TKey::Text(key)) => {
                if let Some(&(_, i)) = v.iter().find(|(k, _)| k.same(key)) {
                    return (i, true);
                }
                if v.len() < SMALL_TABLE {
                    v.push((key.clone().compact(), next));
                    return (next, false);
                }
                let mut m =
                    HashMap::with_capacity_and_hasher(2 * SMALL_TABLE, TableHasher::default());
                m.extend(v.drain(..));
                m.insert(key.clone().compact(), next);
                *self = TableIndex::Hashed(Box::new(m));
                (next, false)
            }
            (TableIndex::Hashed(m), TKey::Text(key)) => match m.entry(key.clone().compact()) {
                std::collections::hash_map::Entry::Occupied(e) => (*e.get(), true),
                std::collections::hash_map::Entry::Vacant(e) => (*e.insert(next), false),
            },
            (TableIndex::Ints(m), TKey::Int(key)) => match m.entry(key) {
                std::collections::hash_map::Entry::Occupied(e) => (*e.get(), true),
                std::collections::hash_map::Entry::Vacant(e) => (*e.insert(next), false),
            },
            (TableIndex::Small(v), TKey::Int(key)) if v.is_empty() => {
                let mut m = HashMap::with_capacity_and_hasher(4, IntHasher::default());
                m.insert(key, next);
                *self = TableIndex::Ints(Box::new(m));
                (next, false)
            }
            _ => unreachable!("a key of the kind of the table's"),
        }
    }

    /// Adds `key` (not there yet) at `i`.
    fn insert_new(&mut self, key: Text, i: u32) {
        match self {
            TableIndex::Small(v) if v.len() < SMALL_TABLE => v.push((key, i)),
            TableIndex::Small(v) => {
                let mut m =
                    HashMap::with_capacity_and_hasher(2 * SMALL_TABLE, TableHasher::default());
                m.extend(v.drain(..));
                m.insert(key, i);
                *self = TableIndex::Hashed(Box::new(m));
            }
            TableIndex::Hashed(m) => {
                m.insert(key, i);
            }
            TableIndex::Ints(_) => unreachable!("a text key in a table keyed by integers"),
        }
    }

    fn remove(&mut self, key: TKey) {
        match (self, key) {
            (TableIndex::Small(v), TKey::Text(key)) => {
                if let Some(at) = v.iter().position(|(k, _)| k.is(key.as_str())) {
                    v.swap_remove(at);
                }
            }
            (TableIndex::Hashed(m), TKey::Text(key)) => {
                m.remove(key.as_str());
            }
            (TableIndex::Ints(m), TKey::Int(key)) => {
                m.remove(&key);
            }
            _ => {}
        }
    }

    /// Each text key and the place of its item, in no order (none for a
    /// table keyed by integers).
    fn iter(&self) -> TableIter<'_> {
        match self {
            TableIndex::Small(v) => TableIter::Small(v.iter()),
            TableIndex::Hashed(m) => TableIter::Hashed(m.iter()),
            TableIndex::Ints(_) => TableIter::Ints,
        }
    }

    /// Each integer key and the place of its item, in no order (none for a
    /// table keyed by text).
    fn int_iter(&self) -> impl Iterator<Item = (i64, u32)> + '_ {
        let m = match self {
            TableIndex::Ints(m) => Some(m),
            _ => None,
        };
        m.into_iter().flat_map(|m| m.iter().map(|(&k, &i)| (k, i)))
    }

    fn keys(&self) -> impl Iterator<Item = &Text> + '_ {
        self.iter().map(|(k, _)| k)
    }

    fn values(&self) -> TableValues<'_> {
        match self {
            TableIndex::Ints(m) => TableValues::Ints(m.values()),
            _ => TableValues::Text(self.iter()),
        }
    }
}

/// The places of the items of a [`TableIndex`], in no order.
enum TableValues<'a> {
    Text(TableIter<'a>),
    Ints(std::collections::hash_map::Values<'a, i64, u32>),
}

impl Iterator for TableValues<'_> {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        match self {
            TableValues::Text(it) => it.next().map(|(_, i)| i),
            TableValues::Ints(it) => it.next().copied(),
        }
    }
}

/// The extra fields of an open record (spec/typed.md §3.5), sorted by
/// name.
type Extra = Vec<(Name, Value)>;

/// The block of the empty list: never freed, never changed. Its length
/// and room are words ([`LIST_LEN`], [`LIST_CAP`]) on every target.
#[repr(C)]
struct EmptyList {
    count: AtomicIsize,
    #[cfg(target_pointer_width = "32")]
    high: u32,
    len: u64,
    cap: u64,
}

const _: () = assert!(std::mem::offset_of!(EmptyList, len) == LIST_LEN);
const _: () = assert!(std::mem::offset_of!(EmptyList, cap) == LIST_CAP);

static EMPTY_LIST: EmptyList = EmptyList {
    count: AtomicIsize::new(IMMORTAL),
    #[cfg(target_pointer_width = "32")]
    high: 0,
    len: 0,
    cap: 0,
};

fn empty_list() -> *mut u8 {
    // Only ever read (its count is immortal), never written.
    ptr::addr_of!(EMPTY_LIST) as *mut u8
}

/// A block made once per option without fields of a choice with fields,
/// freed with the layouts: its count is immortal.
pub struct Fixed {
    block: *mut u8,
    size: usize,
}

impl std::fmt::Debug for Fixed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Fixed")
    }
}

impl Fixed {
    /// The block of option `k`, whose body is `size` bytes.
    pub(super) fn option(k: usize, size: usize) -> Fixed {
        // SAFETY: a new block of the size asked; the option word is in it.
        unsafe {
            let block = alloc_block(HEAD + size);
            (block as *mut isize).write(IMMORTAL);
            track::immortal(block, true);
            (block.add(HEAD) as *mut u64).write(k as u64);
            Fixed {
                block,
                size: HEAD + size,
            }
        }
    }

    pub(super) fn block(&self) -> *mut u8 {
        self.block
    }
}

impl Drop for Fixed {
    fn drop(&mut self) {
        track::immortal(self.block, false);
        // SAFETY: made by `alloc_block(self.size)`; the values pointing at
        // it are gone (they must not outlive the layouts).
        unsafe { free_block_raw(self.block, self.size) }
    }
}

fn raw_layout(size: usize) -> std::alloc::Layout {
    std::alloc::Layout::from_size_align(size.max(HEAD), 8).expect("a block of a sane size")
}

/// A new block of `size` bytes from the allocator (or, when it is large,
/// [`large`]), zeroed with `zero`; null when there is no memory left.
///
/// # Safety
/// The block is freed with [`sys_free`] and grown with [`sys_grow`], both
/// told its size.
unsafe fn sys_alloc(size: usize, zero: bool) -> *mut u8 {
    // SAFETY: as the caller promises.
    unsafe { sys_alloc_from(size, zero, 0) }
}

/// [`sys_alloc`] for a block whose first `from` bytes the caller writes at
/// once (a block it moves to): a large block's pages past them are faulted
/// in ahead.
///
/// # Safety
/// As [`sys_alloc`].
unsafe fn sys_alloc_from(size: usize, zero: bool, from: usize) -> *mut u8 {
    if large::is(size) {
        // SAFETY: a large block, freed by `sys_free` of a large size.
        return unsafe { large::alloc(size, zero, from) };
    }
    // SAFETY: the layout is never of size zero.
    unsafe {
        match zero {
            true => std::alloc::alloc_zeroed(raw_layout(size)),
            false => std::alloc::alloc(raw_layout(size)),
        }
    }
}

/// Frees block `b` of `size` bytes, made by [`sys_alloc`] (or grown to
/// that size by [`sys_grow`]).
///
/// # Safety
/// As said; nothing holds the block.
unsafe fn sys_free(b: *mut u8, size: usize) {
    // SAFETY: as the caller promises.
    unsafe {
        match large::is(size) {
            true => large::free(b),
            false => std::alloc::dealloc(b, raw_layout(size)),
        }
    }
}

/// Block `b` of `old` bytes, made by [`sys_alloc`], made `new` bytes long
/// (moved if it must be): its first `old.min(new)` bytes kept, the rest
/// not zeroed. Null when there is no memory left (`b` is then kept).
///
/// # Safety
/// As said; nothing else holds the block.
unsafe fn sys_grow(b: *mut u8, old: usize, new: usize) -> *mut u8 {
    // SAFETY: as the caller promises; a block moved is copied whole, then
    // freed once.
    unsafe {
        match (large::is(old), large::is(new)) {
            (false, false) => std::alloc::realloc(b, raw_layout(old), new.max(HEAD)),
            (true, true) => large::grow(b, old, new),
            _ => {
                let nb = sys_alloc_from(new, false, old.min(new));
                if !nb.is_null() {
                    ptr::copy_nonoverlapping(b, nb, old.min(new));
                    sys_free(b, old);
                }
                nb
            }
        }
    }
}

pub(crate) use large::c as large_c;

/// Large blocks (spec/typed.md §6.36): on macOS, a block of
/// [`large::LEAST`] bytes or more is a mapping of its own with room
/// reserved after it, so that a list that grows stays where it is. The
/// allocator's `realloc` moves a large block's pages to a new address
/// instead (without copying them), and each page faults again there when
/// it is next read: about 2,000 of `descend`'s 7,500 page faults. Untouched
/// room costs no memory, only addresses (a process has 128 TB of them). A
/// block freed is kept for the next large block (one, of at most
/// [`large::KEEP_MOST`] bytes, for the whole process), as the allocator
/// keeps its large blocks: unmapping its pages costs about as much as
/// a tenth of touching them. Elsewhere (Linux's `realloc` moves a large
/// block's pages with their mappings, `mremap`), under Miri and with the
/// arena off (`PROM_BLOCK_CACHE=0`, for tools that watch the allocator),
/// every block is the allocator's.
mod large {
    /// Blocks of this many bytes or more are large: more than the thread's
    /// spare block ([`super::spare::MOST`]) holds, so never kept there.
    #[cfg(all(target_os = "macos", not(miri)))]
    pub(super) const LEAST: usize = 2 << 20;
    #[cfg(all(target_os = "macos", not(miri)))]
    const _: () = assert!(LEAST > super::spare::MOST);

    /// Whether a block of `size` bytes is made here.
    #[cfg(all(target_os = "macos", not(miri)))]
    #[inline]
    pub(super) fn is(size: usize) -> bool {
        size >= LEAST && super::reuse::kept_any()
    }

    #[cfg(not(all(target_os = "macos", not(miri))))]
    #[inline]
    pub(super) fn is(_: usize) -> bool {
        false
    }

    /// A large list grows by `1 / STEP` of its room at a time, and by at
    /// most [`STEP_MOST`] bytes (see [`super::grow_list_raw`]).
    pub(super) const STEP: usize = 4;
    /// The most a large list grows by at a time (unless it needs more):
    /// with [`WINDOW`], what bounds the pages faulted in ahead that a list
    /// that stops growing never uses (spec/typed.md §6.44).
    pub(super) const STEP_MOST: usize = 512 << 10;
    /// How many bytes past its new end a large block that grows has
    /// faulted in ahead: the pages its next step will be written in, given
    /// to the thread while the step before is written.
    #[cfg(all(target_os = "macos", not(miri)))]
    const WINDOW: usize = 512 << 10;

    /// Where a block grown to `new` bytes has its pages faulted in ahead
    /// to, from the start of its mapping: [`WINDOW`] past its end.
    #[cfg(all(target_os = "macos", not(miri)))]
    fn ahead_to(new: usize) -> usize {
        new.saturating_add(FRONT + WINDOW)
    }

    #[cfg(all(target_os = "macos", not(miri)))]
    mod sys {
        use std::ffi::{c_int, c_void};
        pub const PROT_READ: c_int = 1;
        pub const PROT_WRITE: c_int = 2;
        pub const MAP_PRIVATE: c_int = 2;
        pub const MAP_ANON: c_int = 0x1000;
        pub const MAP_FAILED: *mut c_void = !0usize as *mut c_void;
        pub const MADV_WILLNEED: c_int = 3;
        unsafe extern "C" {
            pub fn mmap(
                addr: *mut c_void,
                len: usize,
                prot: c_int,
                flags: c_int,
                fd: c_int,
                offset: i64,
            ) -> *mut c_void;
            pub fn munmap(addr: *mut c_void, len: usize) -> c_int;
            pub fn madvise(addr: *mut c_void, len: usize, advice: c_int) -> c_int;
            static mach_task_self_: u32;
            fn mach_vm_remap(
                target_task: u32,
                target_address: *mut u64,
                size: u64,
                mask: u64,
                flags: c_int,
                src_task: u32,
                src_address: u64,
                copy: c_int,
                cur_protection: *mut c_int,
                max_protection: *mut c_int,
                inheritance: u32,
            ) -> c_int;
        }

        /// Maps the `len` bytes at `from` (pages) at `to` (pages of a
        /// mapping of this process, replaced) without copying them: the
        /// pages are shared until `from` is unmapped. Whether it was done.
        ///
        /// # Safety
        /// Both ranges are mappings of this process.
        pub unsafe fn move_pages(from: *mut u8, to: *mut u8, len: usize) -> bool {
            const VM_FLAGS_OVERWRITE: c_int = 0x4000;
            const VM_INHERIT_COPY: u32 = 1;
            let mut at = to as u64;
            let (mut cur, mut max) = (0, 0);
            // SAFETY: as the caller promises; `mach_task_self_` is set
            // before any code of the process runs.
            let r = unsafe {
                let me = mach_task_self_;
                mach_vm_remap(
                    me,
                    &mut at,
                    len as u64,
                    0,
                    VM_FLAGS_OVERWRITE,
                    me,
                    from as u64,
                    0,
                    &mut cur,
                    &mut max,
                    VM_INHERIT_COPY,
                )
            };
            r == 0 && at == to as u64
        }
    }

    /// Pages of large blocks faulted in ahead of the thread that writes
    /// them, on a thread of their own (spec/typed.md §6.43). A page of a
    /// new mapping costs about a microsecond the first time it is touched
    /// (the kernel finds it and zeroes it), most of what filling a large
    /// list costs; `madvise(MADV_WILLNEED)` has the kernel do that for a
    /// range, and done on another thread it overlaps with the writing. It
    /// only advises: the contents of the pages are not changed, and a range
    /// unmapped (or mapped again) meanwhile is no error.
    #[cfg(all(target_os = "macos", not(miri)))]
    mod ahead {
        use std::sync::{Condvar, Mutex, OnceLock};

        /// Ranges asked for, oldest first, and the thread's signal.
        struct Queue {
            ranges: Mutex<Vec<(usize, usize)>>,
            ready: Condvar,
        }

        /// How many bytes one call advises: the thread follows the writer
        /// by at most this many.
        const CHUNK: usize = 1 << 20;
        /// Ranges shorter than this are left to fault as they are written.
        const LEAST: usize = 256 << 10;

        /// The queue, and its thread started, when the first range is
        /// asked for (none when the thread cannot be started).
        static QUEUE: OnceLock<Option<&'static Queue>> = OnceLock::new();

        fn queue() -> Option<&'static Queue> {
            *QUEUE.get_or_init(|| {
                let q: &'static Queue = Box::leak(Box::new(Queue {
                    ranges: Mutex::new(Vec::new()),
                    ready: Condvar::new(),
                }));
                std::thread::Builder::new()
                    .name("prom-pages".into())
                    .stack_size(64 << 10)
                    .spawn(move || run(q))
                    .ok()
                    .map(|_| q)
            })
        }

        /// The thread: advises each range asked for, a chunk at a time.
        fn run(q: &'static Queue) {
            loop {
                let ranges = {
                    let mut r = q.ranges.lock().unwrap_or_else(|e| e.into_inner());
                    while r.is_empty() {
                        r = q.ready.wait(r).unwrap_or_else(|e| e.into_inner());
                    }
                    std::mem::take(&mut *r)
                };
                for (from, to) in ranges {
                    let mut at = from;
                    while at < to {
                        let n = CHUNK.min(to - at);
                        // SAFETY: advice only (`MADV_WILLNEED`): no memory
                        // is read or written by this process, and a range
                        // that is not mapped is an error returned, not a
                        // fault.
                        unsafe { super::sys::madvise(at as *mut _, n, super::sys::MADV_WILLNEED) };
                        at += n;
                    }
                }
            }
        }

        /// Asks for the pages from `from` to `to` (addresses, page-aligned)
        /// to be faulted in ahead.
        pub(super) fn pages(from: usize, to: usize) -> bool {
            if to <= from || to - from < LEAST {
                return false;
            }
            if let Some(q) = queue() {
                q.ranges
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((from, to));
                q.ready.notify_one();
            }
            true
        }
    }

    /// Asks for the pages of mapping `p` from byte `from` to byte `to` (at
    /// most to the mapping's end) to be faulted in ahead ([`ahead`]): the
    /// bytes a block is about to be written in, past those it ever used and
    /// those asked for before (its head says how far: spec/typed.md §6.44).
    /// When the range is too short to be worth the thread, it is left, and
    /// the next range asked for starts where it did.
    ///
    /// # Safety
    /// `p` starts a mapping made here, its head written.
    #[cfg(all(target_os = "macos", not(miri)))]
    unsafe fn touch_ahead(p: *mut u8, from: usize, to: usize) {
        // SAFETY: as the caller promises.
        unsafe {
            let (len, _) = head(p);
            let Some(to) = pages(to) else { return };
            let to = to.min(len);
            let from = (from & !(PAGE - 1)).max(asked(p));
            if ahead::pages(p.addr() + from, p.addr() + to) {
                set_asked(p, to);
            }
        }
    }

    /// How far the pages of the mapping at `p` were asked to be faulted in
    /// ahead (bytes from its start).
    ///
    /// # Safety
    /// `p` starts a mapping made here.
    #[cfg(all(target_os = "macos", not(miri)))]
    unsafe fn asked(p: *mut u8) -> usize {
        // SAFETY: as the caller promises: the head is `FRONT` bytes.
        unsafe { (p.add(24) as *const usize).read() }
    }

    /// Writes how far the pages of the mapping at `p` were asked for.
    ///
    /// # Safety
    /// `p` starts a mapping made here.
    #[cfg(all(target_os = "macos", not(miri)))]
    unsafe fn set_asked(p: *mut u8, to: usize) {
        // SAFETY: as the caller promises: the head is `FRONT` bytes.
        unsafe { (p.add(24) as *mut usize).write(to) }
    }

    /// Before the block, in its mapping: the mapping's length, a mark that
    /// says the block is one of these, how many bytes of the mapping were
    /// ever the block's (the most that may not be zero), and how far its
    /// pages were asked to be faulted in ahead ([`touch_ahead`]).
    #[cfg(all(target_os = "macos", not(miri)))]
    const FRONT: usize = 32;
    #[cfg(all(target_os = "macos", not(miri)))]
    const MARK: usize = 0x7072_6f6d_6c61_7267;
    /// The room reserved for a block: eight times what it asks, and at
    /// least this many bytes.
    #[cfg(all(target_os = "macos", not(miri)))]
    const ROOM: usize = 1 << 30;
    /// The size of a page on every Mac (16 KB on Apple silicon, 4 KB on
    /// Intel: a multiple of it).
    #[cfg(all(target_os = "macos", not(miri)))]
    const PAGE: usize = 16 << 10;
    /// A block freed whose mapping was used for at most this many bytes is
    /// kept for the next large block, rather than unmapped.
    #[cfg(all(target_os = "macos", not(miri)))]
    pub(super) const KEEP_MOST: usize = 1 << 30;

    /// The mapping kept (its start), or null.
    #[cfg(all(target_os = "macos", not(miri)))]
    static KEPT: std::sync::atomic::AtomicPtr<u8> =
        std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

    /// A mapping of `len` bytes, zeroed, or null: at `at` if it can be
    /// there (else anywhere).
    #[cfg(all(target_os = "macos", not(miri)))]
    fn map(at: *mut u8, len: usize) -> *mut u8 {
        // SAFETY: a new private mapping (never over another: no
        // `MAP_FIXED`); nothing else is touched.
        let p = unsafe {
            sys::mmap(
                at as *mut _,
                len,
                sys::PROT_READ | sys::PROT_WRITE,
                sys::MAP_PRIVATE | sys::MAP_ANON,
                -1,
                0,
            )
        };
        match p == sys::MAP_FAILED {
            true => std::ptr::null_mut(),
            false => p as *mut u8,
        }
    }

    /// The pages of `n` bytes.
    #[cfg(all(target_os = "macos", not(miri)))]
    fn pages(n: usize) -> Option<usize> {
        n.checked_add(PAGE - 1).map(|n| n & !(PAGE - 1))
    }

    /// The mapping at `p`: its length, and how many of its bytes were ever
    /// used.
    ///
    /// # Safety
    /// `p` starts a mapping made here.
    #[cfg(all(target_os = "macos", not(miri)))]
    unsafe fn head(p: *mut u8) -> (usize, usize) {
        // SAFETY: as the caller promises.
        unsafe {
            assert_eq!((p.add(8) as *const usize).read(), MARK, "a large block");
            (
                (p as *const usize).read(),
                (p.add(16) as *const usize).read(),
            )
        }
    }

    /// Writes the head of the mapping at `p`.
    ///
    /// # Safety
    /// `p` starts a mapping made here, of `len` bytes.
    #[cfg(all(target_os = "macos", not(miri)))]
    unsafe fn set_head(p: *mut u8, len: usize, used: usize) {
        // SAFETY: as the caller promises.
        unsafe {
            (p as *mut usize).write(len);
            (p.add(8) as *mut usize).write(MARK);
            (p.add(16) as *mut usize).write(used);
        }
    }

    /// Unmaps the mapping at `p`.
    ///
    /// # Safety
    /// `p` starts a mapping made here that nothing uses.
    #[cfg(all(target_os = "macos", not(miri)))]
    unsafe fn unmap(p: *mut u8) {
        // SAFETY: as the caller promises.
        unsafe {
            let (len, _) = head(p);
            sys::munmap(p as *mut _, len);
        }
    }

    /// A new mapping for a block of `size` bytes, with its room (eight
    /// times as many, at least [`ROOM`], or just enough when there are not
    /// the addresses for that), its head written; or null.
    #[cfg(all(target_os = "macos", not(miri)))]
    fn reserve(size: usize) -> *mut u8 {
        let Some(want) = size.checked_add(FRONT).and_then(pages) else {
            return std::ptr::null_mut();
        };
        let room = want.saturating_mul(8).max(ROOM);
        let (mut p, mut len) = (map(std::ptr::null_mut(), room), room);
        if p.is_null() {
            (p, len) = (map(std::ptr::null_mut(), want), want);
            if p.is_null() {
                return p;
            }
        }
        // SAFETY: a new mapping of `len` bytes.
        unsafe {
            set_head(p, len, FRONT + size);
            set_asked(p, 0);
        }
        p
    }

    /// A new block of `size` bytes (large), zeroed with `zero`, or null.
    /// Its pages past the first `from` bytes (which the caller writes at
    /// once) are faulted in ahead ([`ahead`]).
    ///
    /// # Safety
    /// Freed with [`free`] only.
    #[cfg(all(target_os = "macos", not(miri)))]
    unsafe fn rust_alloc(size: usize, zero: bool, from: usize) -> *mut u8 {
        use std::sync::atomic::Ordering;
        let p = KEPT.swap(std::ptr::null_mut(), Ordering::Acquire);
        if !p.is_null() {
            // SAFETY: the mapping kept is this caller's now; its first
            // `used` bytes are all that may not be zero.
            unsafe {
                let (len, used) = head(p);
                if FRONT + size <= len {
                    if zero && used > FRONT {
                        std::ptr::write_bytes(p.add(FRONT), 0, used.min(FRONT + size) - FRONT);
                    }
                    set_head(p, len, used.max(FRONT + size));
                    touch_ahead(p, used.max(FRONT + from), FRONT + size);
                    return p.add(FRONT);
                }
                if KEPT
                    .compare_exchange(
                        std::ptr::null_mut(),
                        p,
                        Ordering::Release,
                        Ordering::Relaxed,
                    )
                    .is_err()
                {
                    unmap(p);
                }
            }
        }
        let p = reserve(size);
        match p.is_null() {
            true => p,
            false => {
                // SAFETY: the mapping is longer than its head.
                unsafe {
                    touch_ahead(p, PAGE.max(FRONT + from), FRONT + size);
                    p.add(FRONT)
                }
            }
        }
    }

    /// Frees block `b` (large): kept for the next, or unmapped.
    ///
    /// # Safety
    /// `b` was made by [`alloc`] (or [`grow`]); nothing holds it.
    #[cfg(all(target_os = "macos", not(miri)))]
    unsafe fn rust_free(b: *mut u8) {
        use std::sync::atomic::Ordering;
        // SAFETY: as the caller promises: the mapping starts `FRONT` bytes
        // before the block.
        unsafe {
            let p = b.sub(FRONT);
            let (_, used) = head(p);
            if used > KEEP_MOST {
                return unmap(p);
            }
            let old = KEPT.swap(p, Ordering::AcqRel);
            if !old.is_null() {
                unmap(old);
            }
        }
    }

    /// Block `b` (large) of `old` bytes made `new` bytes long (large):
    /// where it is when its mapping has the room or can be made longer,
    /// else moved to a new mapping. Null when there is no memory left
    /// (`b` is then kept).
    ///
    /// # Safety
    /// `b` was made by [`alloc`] (or [`grow`]); nothing else holds it.
    #[cfg(all(target_os = "macos", not(miri)))]
    unsafe fn rust_grow(b: *mut u8, old: usize, new: usize) -> *mut u8 {
        // SAFETY: as the caller promises: the mapping starts `FRONT` bytes
        // before the block; a block moved has its pages moved or its `old`
        // bytes copied, then its mapping is unmapped.
        unsafe {
            let p = b.sub(FRONT);
            let (len, was) = head(p);
            let used = was.max(FRONT + new);
            if FRONT + new <= len {
                set_head(p, len, used);
                touch_ahead(p, was, ahead_to(new));
                return b;
            }
            // The room after the mapping, when no other mapping is there.
            if let Some(want) = new.checked_add(FRONT).and_then(pages) {
                let more = want.saturating_mul(8).max(ROOM) - len;
                let q = map(p.add(len), more);
                if q == p.add(len) {
                    set_head(p, len + more, used);
                    touch_ahead(p, was, ahead_to(new));
                    return b;
                }
                if !q.is_null() {
                    sys::munmap(q as *mut _, more);
                }
            }
            // Else a new mapping, the block's pages moved to its start
            // (not copied: each faults again when next touched, as the
            // allocator's `realloc` leaves them), or copied if they cannot
            // be.
            let np = reserve(new);
            if np.is_null() {
                return np;
            }
            let (room, _) = head(np);
            let from = pages(FRONT + old).expect("a block's pages");
            if !sys::move_pages(p, np, from) {
                std::ptr::copy_nonoverlapping(b, np.add(FRONT), old);
            }
            sys::munmap(p as *mut _, len);
            set_head(np, room, used);
            set_asked(np, from);
            touch_ahead(np, from, ahead_to(new));
            np.add(FRONT)
        }
    }

    /// A new block of `size` bytes (large), zeroed with `zero`, or null;
    /// its pages past the first `from` bytes faulted in ahead. The kernel's
    /// (`k_large_alloc` of selfhost/kernel.prom, or [`rust_alloc`]).
    ///
    /// # Safety
    /// Freed with [`free`] only.
    #[cfg(all(target_os = "macos", not(miri)))]
    pub(super) unsafe fn alloc(size: usize, zero: bool, from: usize) -> *mut u8 {
        // SAFETY: as the caller promises.
        unsafe { (crate::runtime::kfns::kernel().large_alloc)(size, u64::from(zero), from) }
    }

    /// Frees block `b` (large): kept for the next, or unmapped
    /// (`k_large_free`, or [`rust_free`]).
    ///
    /// # Safety
    /// `b` was made by [`alloc`] (or [`grow`]); nothing holds it.
    #[cfg(all(target_os = "macos", not(miri)))]
    pub(super) unsafe fn free(b: *mut u8) {
        // SAFETY: as the caller promises.
        unsafe { (crate::runtime::kfns::kernel().large_free)(b) }
    }

    /// Block `b` (large) of `old` bytes made `new` bytes long (large), or
    /// null (`k_large_grow`, or [`rust_grow`]).
    ///
    /// # Safety
    /// `b` was made by [`alloc`] (or [`grow`]); nothing else holds it.
    #[cfg(all(target_os = "macos", not(miri)))]
    pub(super) unsafe fn grow(b: *mut u8, old: usize, new: usize) -> *mut u8 {
        // SAFETY: as the caller promises.
        unsafe { (crate::runtime::kfns::kernel().large_grow)(b, old, new) }
    }

    #[cfg(not(all(target_os = "macos", not(miri))))]
    pub(super) unsafe fn alloc(_: usize, _: bool, _: usize) -> *mut u8 {
        unreachable!("no large blocks here")
    }

    #[cfg(not(all(target_os = "macos", not(miri))))]
    pub(super) unsafe fn free(_: *mut u8) {
        unreachable!("no large blocks here")
    }

    #[cfg(not(all(target_os = "macos", not(miri))))]
    pub(super) unsafe fn grow(_: *mut u8, _: usize, _: usize) -> *mut u8 {
        unreachable!("no large blocks here")
    }

    /// The Rust functions kernel.prom's replace, as the kernel calls them
    /// (`runtime::kfns`): [`rust_alloc`] (`zero` not 0 to zero the
    /// block), [`rust_free`], [`rust_grow`].
    pub(crate) mod c {
        /// The mapping kept unmapped, none kept (for the tests that compare
        /// runs).
        #[cfg(all(test, target_os = "macos", not(miri), prom_native))]
        pub(crate) fn drop_kept() {
            let p = super::KEPT.swap(std::ptr::null_mut(), std::sync::atomic::Ordering::AcqRel);
            if !p.is_null() {
                // SAFETY: the mapping kept, nothing uses it.
                unsafe { super::unmap(p) }
            }
        }

        /// # Safety
        /// As [`super::alloc`].
        pub(crate) unsafe extern "C" fn alloc(size: usize, zero: u64, from: usize) -> *mut u8 {
            #[cfg(all(target_os = "macos", not(miri)))]
            // SAFETY: as the caller promises.
            return unsafe { super::rust_alloc(size, zero != 0, from) };
            #[cfg(not(all(target_os = "macos", not(miri))))]
            {
                let _ = (size, zero, from);
                unreachable!("no large blocks here")
            }
        }

        /// # Safety
        /// As [`super::free`].
        pub(crate) unsafe extern "C" fn free(b: *mut u8) {
            #[cfg(all(target_os = "macos", not(miri)))]
            // SAFETY: as the caller promises.
            return unsafe { super::rust_free(b) };
            #[cfg(not(all(target_os = "macos", not(miri))))]
            {
                let _ = b;
                unreachable!("no large blocks here")
            }
        }

        /// # Safety
        /// As [`super::grow`].
        pub(crate) unsafe extern "C" fn grow(b: *mut u8, old: usize, new: usize) -> *mut u8 {
            #[cfg(all(target_os = "macos", not(miri)))]
            // SAFETY: as the caller promises.
            return unsafe { super::rust_grow(b, old, new) };
            #[cfg(not(all(target_os = "macos", not(miri))))]
            {
                let _ = (b, old, new);
                unreachable!("no large blocks here")
            }
        }
    }

    /// For kernel.prom (`large_kept`): where the mapping kept is (a word,
    /// its start or zero, read and written atomically).
    #[cfg(all(not(target_arch = "wasm32"), prom_native))]
    #[unsafe(no_mangle)]
    pub extern "C" fn prom_kernel_large_kept() -> *mut u8 {
        #[cfg(all(target_os = "macos", not(miri)))]
        return KEPT.as_ptr() as *mut u8;
        #[cfg(not(all(target_os = "macos", not(miri))))]
        {
            static NONE: std::sync::atomic::AtomicPtr<u8> =
                std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
            NONE.as_ptr() as *mut u8
        }
    }

    /// For kernel.prom (`pages_ahead`): asks for the pages from `from` to
    /// `to` to be faulted in ahead ([`ahead`]); 1 when it was, else 0.
    #[cfg(all(not(target_arch = "wasm32"), prom_native))]
    #[unsafe(no_mangle)]
    pub extern "C" fn prom_kernel_pages_ahead(from: usize, to: usize) -> i64 {
        #[cfg(all(target_os = "macos", not(miri)))]
        return i64::from(ahead::pages(from, to));
        #[cfg(not(all(target_os = "macos", not(miri))))]
        {
            let _ = (from, to);
            0
        }
    }

    /// For kernel.prom (`move_pages`): the `len` bytes of mapping `from`
    /// mapped at `to` without copying them ([`sys::move_pages`]); 1 when
    /// they were, else 0. A system call whose answers come back through
    /// memory, which kernel code has none of its own to give.
    ///
    /// # Safety
    /// Both ranges are mappings of this process.
    #[cfg(all(not(target_arch = "wasm32"), prom_native))]
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn prom_kernel_move_pages(from: *mut u8, to: *mut u8, len: usize) -> i64 {
        #[cfg(all(target_os = "macos", not(miri)))]
        // SAFETY: as the caller promises.
        return i64::from(unsafe { sys::move_pages(from, to, len) });
        #[cfg(not(all(target_os = "macos", not(miri))))]
        {
            let _ = (from, to, len);
            0
        }
    }
}

/// A new block of `size` bytes (the count included), zeroed, counted once.
unsafe fn alloc_block(size: usize) -> *mut u8 {
    // SAFETY: as the caller promises.
    unsafe { alloc_block_in(reuse::here(), size) }
}

/// [`alloc_block`] with the thread's arena found already.
unsafe fn alloc_block_in(here: reuse::Here, size: usize) -> *mut u8 {
    // SAFETY: a block taken from the arena is one of `size` bytes nothing
    // holds (spec/typed.md §4.8, §6.17).
    let block = match unsafe { reuse::take_in(here, size, true) } {
        Some(b) => b,
        None => {
            // SAFETY: freed by `free_block_in` with its size.
            let block = unsafe { sys_alloc(size, true) };
            if block.is_null() {
                std::alloc::handle_alloc_error(raw_layout(size));
            }
            block
        }
    };
    // SAFETY: the block is at least a word long, and aligned to 8.
    unsafe { (block as *mut isize).write(1) };
    track::made(block);
    block
}

/// How many blocks of `size` bytes the arena ever carved from its chunks,
/// on any thread (for the tests).
#[cfg(test)]
pub(crate) fn blocks_carved(size: usize) -> usize {
    reuse::carved(size)
}

unsafe fn free_block_raw(block: *mut u8, size: usize) {
    // SAFETY: as the caller promises.
    unsafe { free_block_in(reuse::here(), block, size) }
}

/// [`free_block_raw`] with the thread's arena found already
/// ([`reuse::here`]): a structure freed whole looks for it once, not once
/// for each of its blocks.
unsafe fn free_block_in(cache: reuse::Here, block: *mut u8, size: usize) {
    track::freed(block);
    // SAFETY: made by `alloc_block(size)`, and nothing holds it now.
    unsafe {
        if !reuse::give(cache, block, size) && !spare::keep(block, size) {
            sys_free(block, size)
        }
    }
}

/// The block of a list held once, of `len` items of `size` bytes and room
/// for `cap`, grown to room for `want` items or more (more than `cap`):
/// the block, moved if it must be, and its room. The thread's spare block
/// is taken when it fits ([`spare`]), else the block is grown as any. A
/// large block ([`large`]) grows where it is, nothing copied, and its new
/// pages are faulted in ahead, with a window past its end: it grows by a
/// quarter ([`large::STEP`]) and at most 512 KB ([`large::STEP_MOST`]), or
/// to `need` items, whichever is more (never past `want`), so that the
/// pages faulted in ahead of a list that stops growing are few
/// (spec/typed.md §6.44).
unsafe fn grow_list_raw(
    b: *mut u8,
    len: usize,
    cap: usize,
    size: usize,
    need: usize,
    want: usize,
) -> (*mut u8, usize) {
    let old = LIST_ITEMS + cap * size;
    let want = match large::is(old) {
        true => {
            let step = (cap / large::STEP)
                .min(large::STEP_MOST / size.max(1))
                .max(1);
            want.min(need.max(cap + step))
        }
        false => want,
    };
    let new = LIST_ITEMS + want * size;
    if let Some((nb, bytes)) = spare::take(new, size) {
        // SAFETY: `b` holds the list's head and `len` items; the spare
        // block at least `new` bytes, nothing holds it; `b` is freed once
        // they are copied.
        unsafe {
            ptr::copy_nonoverlapping(b, nb, LIST_ITEMS + len * size);
            free_block_raw(b, old);
        }
        track::made(nb);
        return (nb, (bytes - LIST_ITEMS) / size);
    }
    // SAFETY: as the caller promises.
    (unsafe { grow_block_raw(b, old, new) }, want)
}

/// A new block for a list of items of `size` bytes with room for `want`
/// items or more, its head written (counted once, no items): the thread's
/// spare block when it fits ([`spare`]), else a new one. The block and its
/// room.
unsafe fn new_list_raw(size: usize, want: usize) -> (*mut u8, usize) {
    let bytes = LIST_ITEMS + want * size;
    let (b, cap) = match spare::take(bytes, size) {
        Some((nb, n)) => {
            track::made(nb);
            (nb, (n - LIST_ITEMS) / size)
        }
        // SAFETY: a block of the size asked.
        None => (unsafe { alloc_block(bytes) }, want),
    };
    // SAFETY: the block holds at least a list's head.
    unsafe {
        (b as *mut isize).write(1);
        (b.add(8) as *mut u64).write(0);
        (b.add(16) as *mut u64).write(cap as u64);
    }
    (b, cap)
}

/// One block of each thread, of a size the arena does not make (a list of
/// more than 64 words) and at most [`spare::MOST`] bytes, kept when it is
/// freed rather than given back to the allocator: the largest freed so far
/// (a smaller one freed later goes back). A list held once that grows past
/// its room takes it when it is large enough and at most four times what
/// the list asks, so that a list made again each round (`set next to []`,
/// `add`, `set xs to next`) gets the last round's block back once, rather
/// than being moved each time it doubles (spec/typed.md §6.21). Off when
/// the arena is (`PROM_BLOCK_CACHE=0`, Miri unless `PROM_BLOCK_CACHE=1`).
mod spare {
    use std::cell::Cell;

    /// The largest block kept.
    pub(super) const MOST: usize = 1 << 20;

    struct Spare(Cell<(*mut u8, usize)>);

    impl Drop for Spare {
        fn drop(&mut self) {
            let (b, n) = self.0.get();
            if !b.is_null() {
                // SAFETY: a block of `n` bytes from the allocator that
                // nothing holds.
                unsafe { std::alloc::dealloc(b, super::raw_layout(n)) };
            }
        }
    }

    thread_local! {
        static SPARE: Spare = const { Spare(Cell::new((std::ptr::null_mut(), 0))) };
    }

    /// Keeps block `b` of `size` bytes (the allocator's: of no size the
    /// arena makes), which nothing holds, when it is the thread's largest;
    /// whether it was kept (else the caller frees it). The block it
    /// replaces is freed.
    ///
    /// # Safety
    /// `b` was made by the allocator with `raw_layout(size)`.
    pub(super) unsafe fn keep(b: *mut u8, size: usize) -> bool {
        if size > MOST || !super::reuse::kept_any() {
            return false;
        }
        SPARE
            .try_with(|s| {
                let (old, n) = s.0.get();
                if !old.is_null() && n >= size {
                    return false;
                }
                s.0.set((b, size));
                if !old.is_null() {
                    // SAFETY: the block kept before, nothing holds it.
                    unsafe { std::alloc::dealloc(old, super::raw_layout(n)) };
                }
                true
            })
            .unwrap_or(false)
    }

    /// The thread's spare block, when it has at least `want` bytes, at most
    /// four times as many, and room for a list of items of `size` bytes
    /// exactly: the block and its size. The caller owns it.
    pub(super) fn take(want: usize, size: usize) -> Option<(*mut u8, usize)> {
        SPARE
            .try_with(|s| {
                let (b, n) = s.0.get();
                let fits = !b.is_null()
                    && n >= want
                    && n / 4 <= want
                    && (n - super::LIST_ITEMS).is_multiple_of(size);
                fits.then(|| {
                    s.0.set((std::ptr::null_mut(), 0));
                    (b, n)
                })
            })
            .ok()
            .flatten()
    }
}

/// What native code needs of this thread's arena of blocks (spec/typed.md
/// §4.8, §6.20): its address (null when there is none), and where its
/// lists are. A block of a size class the arena makes is taken from the
/// head of its list (`heads[c]`, linked through the blocks' first words,
/// `lens[c]` of them); anything else goes through the kernel, which also
/// gives blocks back (spec/typed.md §6.67).
#[cfg(prom_native)]
pub(crate) struct Arena;

#[cfg(prom_native)]
impl Arena {
    pub(crate) const HEADS: usize = reuse::HEADS;
    pub(crate) const LENS: usize = reuse::LENS;
    pub(crate) const BUMP: usize = reuse::BUMP;
    pub(crate) const END: usize = reuse::END;

    /// This thread's arena, for native code: null when blocks are not kept
    /// (`PROM_BLOCK_CACHE=0`, Miri) or the thread is ending.
    pub(crate) fn here() -> *mut u8 {
        reuse::here().raw()
    }

    /// The size class of a block of `size` bytes in the arena, when it makes
    /// blocks of that size.
    pub(crate) fn class(size: usize) -> Option<usize> {
        reuse::class_of(size)
    }

    /// Notes that native code made block `b` from the arena (`made`) or
    /// gave it back (debug builds count blocks, [`track`]).
    pub(crate) fn noted(b: *const u8, made: bool) {
        match made {
            true => track::made(b),
            false => track::freed(b),
        }
    }
}

/// Block `b` of `old` bytes made `new` bytes long, its bytes kept.
unsafe fn grow_block_raw(b: *mut u8, old: usize, new: usize) -> *mut u8 {
    track::freed(b);
    if reuse::kept(old) {
        // A block of the arena (or kept by it) is never given back to the
        // allocator: moved to a new block, and kept for the next of its
        // size.
        // SAFETY: `b` holds `old` bytes, the new block at least as many
        // (it is larger); nothing holds `b` once they are copied.
        let nb = unsafe {
            let nb = match reuse::take(new, false) {
                Some(nb) => nb,
                None => {
                    let nb = sys_alloc_from(new, false, old.min(new));
                    if nb.is_null() {
                        std::alloc::handle_alloc_error(raw_layout(new));
                    }
                    nb
                }
            };
            ptr::copy_nonoverlapping(b, nb, old.min(new));
            let kept = reuse::give(reuse::here(), b, old);
            debug_assert!(kept, "a block of the arena is kept");
            nb
        };
        track::made(nb);
        return nb;
    }
    // SAFETY: made by `alloc_block(old)` (by the allocator: the arena
    // makes no block of its size); the new size is not zero.
    let nb = unsafe { sys_grow(b, old, new) };
    if nb.is_null() {
        std::alloc::handle_alloc_error(raw_layout(new));
    }
    track::made(nb);
    nb
}

/// The arena of small blocks (spec/typed.md §4.8, §6.17): the dynamic form
/// of reuse, and the allocator of the blocks that are not large.
///
/// Blocks of up to 64 words (a whole number of them) are carved from
/// chunks of 256 KiB, one after the other, by the thread that makes them;
/// a block freed is kept on a list of its size, on the thread that frees
/// it, for the next block of that size made there. A record that dies just
/// before a record of its size is made (the parser's results, read once by
/// the caller) gets the same memory back. A thread keeps at most 64 blocks
/// of a size; past that its list goes, as a batch, to a pool the threads
/// share, and a thread whose list is empty takes a batch from the pool
/// before it carves a new block. So a block is carved only when no block
/// of its size is free but on other threads' lists: the blocks ever carved
/// are at most the most held at once, and 64 of each size for each thread
/// (blocks made on one thread and freed on another come back). Chunks are
/// never given back (a block of one may be held by any thread), so blocks
/// of these sizes never go back to the allocator; what a thread that ends
/// kept (its lists, and the room left in its chunk) goes to the pool.
///
/// Off with `PROM_BLOCK_CACHE=0`, so that tools that find a use of freed
/// memory see each block made and freed by the allocator (AddressSanitizer),
/// and under Miri unless `PROM_BLOCK_CACHE=1` (which runs the arena itself
/// there): every block then comes from the allocator and goes back to it.
mod reuse {
    use std::cell::UnsafeCell;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Blocks of up to `CLASSES` words are made by the arena.
    const CLASSES: usize = 64;
    /// The size of a chunk blocks are carved from.
    const CHUNK: usize = 256 << 10;

    /// For each size in words, a list of blocks linked through their first
    /// word (where the count was).
    type Lists = [*mut u8; CLASSES + 1];

    /// The most blocks of a size a thread keeps on its own list: past it,
    /// the list goes to the shared pool as a batch, for any thread.
    const KEEP: usize = 64;

    /// A thread's arena: its lists, and the room left in its chunk, from
    /// `bump` to `end` (zeroed: never handed out). Its lists are read and
    /// written by native code too ([`super::Arena`]), at the offsets below.
    #[repr(C)]
    struct Cache {
        heads: Lists,
        /// The last block of each list (when it is not empty), and how many
        /// it holds: so that a list is handed over at once, without walking
        /// it.
        tails: Lists,
        lens: [usize; CLASSES + 1],
        bump: *mut u8,
        end: *mut u8,
        on: bool,
    }

    /// Blocks of one size linked through their first word, from `head` to
    /// `tail`, `len` of them.
    #[derive(Clone, Copy)]
    struct Batch {
        head: *mut u8,
        tail: *mut u8,
        len: usize,
    }

    /// What the threads share: the pool of blocks freed, in batches of each
    /// size (what a thread's list held past [`KEEP`], what a thread that
    /// ended kept); the room left in chunks by the threads that ended; the
    /// arena of code that runs on a thread whose own is gone (while it
    /// ends); and every chunk made, kept for the whole process.
    struct Shared {
        batches: [Vec<Batch>; CLASSES + 1],
        spare: Vec<(*mut u8, *mut u8)>,
        bump: *mut u8,
        end: *mut u8,
        chunks: Vec<*mut u8>,
    }

    // SAFETY: the blocks and the room it points to are nothing's while it
    // has them; it is used under its lock.
    unsafe impl Send for Shared {}

    static SHARED: Mutex<Shared> = Mutex::new(Shared {
        batches: [const { Vec::new() }; CLASSES + 1],
        spare: vec![],
        bump: std::ptr::null_mut(),
        end: std::ptr::null_mut(),
        chunks: vec![],
    });

    /// How many batches the pool holds: looked at without the lock, before
    /// a thread whose list is empty carves a new block.
    static SHARED_BATCHES: AtomicUsize = AtomicUsize::new(0);

    /// How many blocks of each size were ever carved from chunks (for the
    /// tests: memory stays bounded by the most blocks held at once). Native
    /// code carves blocks too, and does not count them: only the tests of
    /// the arena, which run no native code, read it.
    static CARVED: [AtomicUsize; CLASSES + 1] = [const { AtomicUsize::new(0) }; CLASSES + 1];

    fn shared() -> std::sync::MutexGuard<'static, Shared> {
        SHARED.lock().unwrap_or_else(|e| e.into_inner())
    }

    impl Shared {
        fn push(&mut self, c: usize, batch: Batch) {
            self.batches[c].push(batch);
            SHARED_BATCHES.fetch_add(1, Ordering::Relaxed);
        }

        fn pop(&mut self, c: usize) -> Option<Batch> {
            let batch = self.batches[c].pop()?;
            SHARED_BATCHES.fetch_sub(1, Ordering::Relaxed);
            Some(batch)
        }
    }

    impl Cache {
        /// List `c`, emptied, as a batch (none when it is empty).
        fn take_list(&mut self, c: usize) -> Option<Batch> {
            let head = std::mem::replace(&mut self.heads[c], std::ptr::null_mut());
            let len = std::mem::take(&mut self.lens[c]);
            (!head.is_null()).then_some(Batch {
                head,
                tail: self.tails[c],
                len,
            })
        }
    }

    impl Drop for Cache {
        fn drop(&mut self) {
            if !self.on {
                return;
            }
            // The thread ends: what it kept goes to the others.
            let mut s = shared();
            for c in 0..=CLASSES {
                if let Some(batch) = self.take_list(c) {
                    s.push(c, batch);
                }
            }
            if self.bump < self.end {
                s.spare.push((self.bump, self.end));
            }
        }
    }

    /// Off with `PROM_BLOCK_CACHE=0`, and under Miri unless
    /// `PROM_BLOCK_CACHE=1` (see the module's docs).
    fn wanted() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| match std::env::var("PROM_BLOCK_CACHE").as_deref() {
            Ok("0") => false,
            Ok("1") => true,
            _ => !cfg!(miri),
        })
    }

    thread_local! {
        static CACHE: UnsafeCell<Cache> = UnsafeCell::new(Cache {
            heads: [std::ptr::null_mut(); CLASSES + 1],
            tails: [std::ptr::null_mut(); CLASSES + 1],
            lens: [0; CLASSES + 1],
            bump: std::ptr::null_mut(),
            end: std::ptr::null_mut(),
            on: wanted(),
        });
    }

    /// The arena of the thread that found it, or none (null) when the
    /// thread is ending. Only used on that thread, and while it runs.
    #[derive(Clone, Copy)]
    pub(in crate::typed) struct Here(*mut Cache);

    #[cfg(prom_native)]
    impl Here {
        /// The arena's address for native code: null when there is none or
        /// it is off (then native code leaves every block to the kernel).
        pub(in crate::typed) fn raw(self) -> *mut u8 {
            if self.0.is_null() {
                return std::ptr::null_mut();
            }
            // SAFETY: this thread's arena, the thread running.
            match unsafe { (*self.0).on } {
                true => self.0 as *mut u8,
                false => std::ptr::null_mut(),
            }
        }

        /// The arena whose address [`Here::raw`] gave (on this thread).
        pub(in crate::typed) fn from_raw(p: *mut u8) -> Here {
            match p.is_null() {
                true => here(),
                false => Here(p as *mut Cache),
            }
        }
    }

    /// Where native code finds a list's first block and how many it
    /// holds: the offset of size class 0 in the arena, 8 bytes a class.
    #[cfg(prom_native)]
    pub(in crate::typed) const HEADS: usize = std::mem::offset_of!(Cache, heads);
    #[cfg(prom_native)]
    pub(in crate::typed) const LENS: usize = std::mem::offset_of!(Cache, lens);
    /// Where native code finds the room left in the thread's chunk: from
    /// `bump` to `end`, zeroed, never handed out.
    #[cfg(prom_native)]
    pub(in crate::typed) const BUMP: usize = std::mem::offset_of!(Cache, bump);
    #[cfg(prom_native)]
    pub(in crate::typed) const END: usize = std::mem::offset_of!(Cache, end);

    /// [`class`] for native code.
    #[cfg(prom_native)]
    pub(in crate::typed) fn class_of(size: usize) -> Option<usize> {
        class(size)
    }

    /// This thread's arena.
    #[inline]
    pub(in crate::typed) fn here() -> Here {
        Here(
            CACHE
                .try_with(UnsafeCell::get)
                .unwrap_or(std::ptr::null_mut()),
        )
    }

    /// The size class of a block of `size` bytes, when the arena makes
    /// blocks of it: blocks are made in whole words (`raw_layout`).
    #[inline]
    fn class(size: usize) -> Option<usize> {
        let words = size.max(super::HEAD).div_ceil(8);
        (size.is_multiple_of(8) && words <= CLASSES).then_some(words)
    }

    /// Whether a block of `size` bytes is the arena's: never given back to
    /// the allocator.
    #[inline]
    pub(super) fn kept(size: usize) -> bool {
        class(size).is_some() && wanted()
    }

    /// Whether blocks are kept at all (not `PROM_BLOCK_CACHE=0`).
    pub(super) fn kept_any() -> bool {
        wanted()
    }

    /// How many blocks of `size` bytes were ever carved from chunks, on any
    /// thread.
    #[cfg(test)]
    pub(super) fn carved(size: usize) -> usize {
        class(size).map_or(0, |c| CARVED[c].load(Ordering::Relaxed))
    }

    /// Room for at least `n` bytes, zeroed: room a thread that ended left,
    /// or a new chunk, kept for the whole process.
    fn room(s: &mut Shared, n: usize) -> (*mut u8, *mut u8) {
        while let Some((from, to)) = s.spare.pop() {
            if to.addr() - from.addr() >= n {
                return (from, to);
            }
        }
        let layout = std::alloc::Layout::from_size_align(CHUNK, 8).expect("a chunk");
        // SAFETY: not of size zero.
        let chunk = unsafe { std::alloc::alloc_zeroed(layout) };
        if chunk.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        s.chunks.push(chunk);
        // SAFETY: the end of the chunk.
        (chunk, unsafe { chunk.add(CHUNK) })
    }

    /// Carves a block of size class `c` from the room from `bump` to `end`,
    /// made again first when there is not enough left.
    fn carve(bump: &mut *mut u8, end: &mut *mut u8, c: usize, s: &mut Shared) -> *mut u8 {
        let n = c * 8;
        if end.addr() - bump.addr() < n {
            let old = (*bump, *end);
            (*bump, *end) = room(s, n);
            if old.0 < old.1 {
                s.spare.push(old);
            }
        }
        let b = *bump;
        // SAFETY: within the room, `n` bytes of it left.
        *bump = unsafe { b.add(n) };
        CARVED[c].fetch_add(1, Ordering::Relaxed);
        b
    }

    /// Takes the first block of list `c` of `heads`.
    ///
    /// # Safety
    /// The lists link blocks of their sizes that nothing holds.
    #[inline]
    unsafe fn pop(heads: &mut Lists, c: usize) -> Option<*mut u8> {
        let b = heads[c];
        if b.is_null() {
            return None;
        }
        // SAFETY: as the caller promises.
        heads[c] = unsafe { (b as *mut *mut u8).read() };
        Some(b)
    }

    /// A block of `size` bytes from the arena, when it makes blocks of this
    /// size (else none, and the caller makes it): zeroed with `zero`, else
    /// as it was left (but for its first word), or zeroed when new.
    ///
    /// # Safety
    /// The block given is the caller's, as from the allocator.
    #[inline]
    pub(super) unsafe fn take(size: usize, zero: bool) -> Option<*mut u8> {
        // SAFETY: as the caller promises.
        unsafe { take_in(here(), size, zero) }
    }

    /// [`take`] with the thread's arena found already.
    ///
    /// # Safety
    /// As [`take`]; `here` was found on this thread.
    #[inline]
    pub(super) unsafe fn take_in(here: Here, size: usize, zero: bool) -> Option<*mut u8> {
        let c = class(size)?;
        let Here(cache) = here;
        if cache.is_null() {
            // SAFETY: as the caller promises.
            return unsafe { take_shared(c, size, zero) };
        }
        // SAFETY: the arena is this thread's, and no reference to it
        // outlives this call.
        let cache = unsafe { &mut *cache };
        if !cache.on {
            return None;
        }
        // SAFETY: the lists link blocks nothing holds.
        let b = match unsafe { pop(&mut cache.heads, c) } {
            Some(b) => {
                cache.lens[c] -= 1;
                b
            }
            // SAFETY: as the caller promises.
            None => match unsafe { take_new(cache, c) } {
                (b, true) => return Some(b),
                (b, false) => b,
            },
        };
        if zero {
            // SAFETY: a block of `size` bytes.
            unsafe { std::ptr::write_bytes(b, 0, size) };
        }
        Some(b)
    }

    /// A block of size class `c` for a thread whose list of them is empty:
    /// a batch of the pool becomes its list, else a block is carved from
    /// the room left. Whether the block is new (and so zeroed).
    ///
    /// # Safety
    /// As [`take`].
    #[inline(never)]
    unsafe fn take_new(cache: &mut Cache, c: usize) -> (*mut u8, bool) {
        if SHARED_BATCHES.load(Ordering::Relaxed) > 0 {
            let batch = shared().pop(c);
            if let Some(batch) = batch {
                cache.heads[c] = batch.head;
                cache.tails[c] = batch.tail;
                cache.lens[c] = batch.len - 1;
                // SAFETY: a batch links blocks nothing holds.
                let b = unsafe { pop(&mut cache.heads, c) }.expect("a block");
                return (b, false);
            }
        }
        let n = c * 8;
        if cache.end.addr() - cache.bump.addr() >= n {
            let b = cache.bump;
            // SAFETY: within the room, `n` bytes of it left.
            cache.bump = unsafe { b.add(n) };
            CARVED[c].fetch_add(1, Ordering::Relaxed);
            return (b, true);
        }
        let b = carve(&mut cache.bump, &mut cache.end, c, &mut shared());
        (b, true)
    }

    /// [`take`] on a thread whose arena is gone (it is ending): from the
    /// shared one.
    ///
    /// # Safety
    /// As [`take`].
    #[cold]
    unsafe fn take_shared(c: usize, size: usize, zero: bool) -> Option<*mut u8> {
        if !wanted() {
            return None;
        }
        let mut s = shared();
        if let Some(mut batch) = s.pop(c) {
            let b = batch.head;
            // SAFETY: a batch links blocks nothing holds.
            batch.head = unsafe { (b as *mut *mut u8).read() };
            batch.len -= 1;
            if batch.len > 0 {
                s.push(c, batch);
            }
            if zero {
                // SAFETY: a block of `size` bytes.
                unsafe { std::ptr::write_bytes(b, 0, size) };
            }
            return Some(b);
        }
        let s = &mut *s;
        let (mut bump, mut end) = (s.bump, s.end);
        let b = carve(&mut bump, &mut end, c, s);
        (s.bump, s.end) = (bump, end);
        Some(b)
    }

    /// Keeps block `b` of `size` bytes, which nothing holds, for the next
    /// block of its size; whether it was kept (else the caller frees it:
    /// it is the allocator's). A block of a size the arena makes is always
    /// kept when it is on: on the thread's list, which past [`KEEP`]
    /// blocks goes to the pool first.
    ///
    /// # Safety
    /// `b` was made by `alloc_block(size)` (or grown to `size`) and nothing
    /// holds it; `here` was found on this thread ([`here`]).
    #[inline]
    pub(super) unsafe fn give(here: Here, b: *mut u8, size: usize) -> bool {
        let Some(c) = class(size) else {
            return false;
        };
        if here.0.is_null() {
            if !wanted() {
                return false;
            }
            // SAFETY: the block is at least a word long; nothing holds it.
            unsafe { (b as *mut *mut u8).write(std::ptr::null_mut()) };
            shared().push(
                c,
                Batch {
                    head: b,
                    tail: b,
                    len: 1,
                },
            );
            return true;
        }
        // SAFETY: as in `take`: this thread's arena, the thread running.
        let cache = unsafe { &mut *here.0 };
        if !cache.on {
            return false;
        }
        if cache.lens[c] >= KEEP {
            give_batch(cache, c);
        }
        // SAFETY: the block is at least a word long; nothing holds it.
        unsafe { (b as *mut *mut u8).write(cache.heads[c]) };
        if cache.heads[c].is_null() {
            cache.tails[c] = b;
        }
        cache.heads[c] = b;
        cache.lens[c] += 1;
        true
    }

    /// The thread's list `c`, full, handed to the pool as a batch.
    #[cold]
    fn give_batch(cache: &mut Cache, c: usize) {
        if let Some(batch) = cache.take_list(c) {
            shared().push(c, batch);
        }
    }
}

/// A block made with `Box` (a table, an answer outside the list, extra
/// fields), as a pointer.
fn boxed<T>(b: Box<Boxed<T>>) -> *mut Boxed<T> {
    let b = Box::into_raw(b);
    track::made(b as *const u8);
    b
}

/// The `Box` of a block made by [`boxed`], to be freed.
unsafe fn unboxed<T>(b: *mut u8) -> Box<Boxed<T>> {
    track::freed(b);
    // SAFETY: made by `boxed` with a `T`.
    unsafe { Box::from_raw(b as *mut Boxed<T>) }
}

/// One more holder of `block`.
#[inline]
unsafe fn retain(block: *mut u8) {
    track::used(block, "a count added to");
    // SAFETY: every block starts with its count.
    unsafe { count::retain(&*(block as *const AtomicIsize)) }
}

/// One less holder of `block`: whether it was the last (the block must be
/// freed).
#[inline]
unsafe fn release(block: *mut u8) -> bool {
    track::used(block, "a count taken from");
    // SAFETY: every block starts with its count.
    unsafe { count::release(&*(block as *const AtomicIsize)) }
}

/// Marks `block` shared between threads: whether it was not before (what it
/// holds must be marked too).
#[inline]
unsafe fn share(block: *mut u8) -> bool {
    track::used(block, "marked shared");
    // SAFETY: every block starts with its count.
    unsafe { count::share(&*(block as *const AtomicIsize)) }
}

/// The values that crossed between typed memory and `Value`s during a run
/// of the typed engine (`ToDyn`, `FromDyn`), so that a value that crosses
/// again is not converted again: a list, table, boxed record or choice with
/// fields made into a `Value` gives the same `Value` the next time (with
/// what it remembers of its shape), and that `Value` made typed again gives
/// the same block. Each entry holds one count of its block and a clone of
/// its `Value`, so neither changes in place nor goes while it is kept; an
/// entry is the same value both ways (`FromDyn(ToDyn(x)) = x`, spec/typed.md
/// §3.10), for one type. [`Crossings::clear`] lets them go.
#[derive(Default)]
pub struct Crossings {
    /// By the address of a block and its type: its `Value`.
    values: HashMap<(usize, u32), (Value, *mut u8), AddrHash>,
    /// By the address of a `Value`'s payload and a type: the block.
    blocks: HashMap<(usize, u32), *mut u8, AddrHash>,
    /// How deep in the value being converted the conversion is: only lists
    /// and tables at the top or right inside it are kept ([`KEPT_DEPTH`]).
    depth: u32,
    /// Whether values made typed are kept ([`Crossings::set_found_only`]).
    found_only: bool,
}

/// How deep in a value converted a list or table is kept: the value itself
/// and its fields or items. A value that crosses whole again (the tokens a
/// run of the lexer gives, given to the checker in a record made around
/// them) is found; what is deeper is converted again if it crosses again,
/// but is not kept alive twice, typed and as a `Value`, meanwhile.
const KEPT_DEPTH: u32 = 1;

/// The most entries kept: past them, all are let go.
const CROSSINGS_KEPT: usize = 1 << 17;

type AddrHash = std::hash::BuildHasherDefault<AddrHasher>;

/// A hasher for pairs of an address and a number.
#[derive(Default)]
struct AddrHasher(u64);

impl std::hash::Hasher for AddrHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(26) ^ n).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }

    fn write_u32(&mut self, n: u32) {
        self.write_u64(u64::from(n));
    }

    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

impl Crossings {
    /// Remembers that block `b`, of a value of type `t`, is `v`.
    unsafe fn remember(&mut self, l: &Layouts, b: *mut u8, t: TypeId, v: &Value) {
        let Some(a) = value_addr(v) else { return };
        if self.values.len() >= CROSSINGS_KEPT {
            self.clear(l);
        }
        if self.values.contains_key(&(b.addr(), t.0)) || self.blocks.contains_key(&(a, t.0)) {
            return;
        }
        // SAFETY: a live block of a value of `t`: one more holder.
        unsafe { retain(b) };
        self.values.insert((b.addr(), t.0), (v.clone(), b));
        self.blocks.insert((a, t.0), b);
    }

    /// Keeps what [`Layouts::adopt_parts`] made: each part is found here
    /// when its `Value` crosses again. The count of each block that `made`
    /// holds is given to the crossings, or let go when an entry for the
    /// block or the `Value` is there already.
    ///
    /// # Safety
    ///
    /// `made` was made with `l`, the layouts of these crossings.
    pub(crate) unsafe fn keep_made(&mut self, l: &Layouts, made: Made) {
        for (v, t, b) in made.parts {
            let Some(a) = value_addr(&v) else {
                // SAFETY: the count `made` held.
                unsafe { l.release_block(t, b) };
                continue;
            };
            if self.values.len() >= CROSSINGS_KEPT {
                self.clear(l);
            }
            if self.values.contains_key(&(b.addr(), t.0)) || self.blocks.contains_key(&(a, t.0)) {
                // SAFETY: as above.
                unsafe { l.release_block(t, b) };
                continue;
            }
            self.values.insert((b.addr(), t.0), (v, b));
            self.blocks.insert((a, t.0), b);
        }
    }

    /// With `on`, values made typed are found here (one that crossed
    /// before) but not kept: the values a dynamic caller gives a run, which
    /// it seldom gets back, are not kept alive by the crossings while the
    /// run goes on.
    pub fn set_found_only(&mut self, on: bool) {
        self.found_only = on;
    }

    /// Whether a value of `kind` met where the conversion is now is kept.
    fn keeps(&self, kind: &Kind) -> bool {
        self.depth <= KEPT_DEPTH && matches!(kind, Kind::List { .. } | Kind::Table { .. })
    }

    /// Lets every entry go: one count less of each block, each `Value`
    /// dropped.
    pub fn clear(&mut self, l: &Layouts) {
        for ((_, t), (_, b)) in self.values.drain() {
            // SAFETY: the entry held one count of the block, of type `t`.
            unsafe { l.release_block(TypeId(t), b) };
        }
        self.blocks.clear();
    }

    /// Lets go the entries whose `Value` nothing else holds any more (one
    /// a run gave that its caller has dropped since): no one can give it
    /// back, so it is never found again, and keeping it would keep the
    /// value alive twice, typed and as a `Value`, until the table is full
    /// (spec/typed.md §6.40). An entry whose `Value` only another such
    /// entry's holds goes in the same call.
    pub fn prune(&mut self, l: &Layouts) {
        loop {
            let before = self.values.len();
            let blocks = &mut self.blocks;
            self.values.retain(|&(_, t), (v, b)| {
                if !v.held_once() {
                    return true;
                }
                if let Some(a) = value_addr(v) {
                    blocks.remove(&(a, t));
                }
                // SAFETY: the entry held one count of the block, of type
                // `t`; its `Value` is dropped with it, a list's records
                // many at a time.
                unsafe { l.release_block(TypeId(t), *b) };
                crate::value::drop_all(std::mem::replace(v, Value::Missing));
                false
            });
            if self.values.len() == before {
                return;
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// Values made typed ahead of the run they are given to
/// ([`Layouts::adopt_parts`]): for each, the `Value`, its type and its
/// block, of which this holds one count until it is kept
/// ([`Crossings::keep_made`]).
#[derive(Default)]
pub(crate) struct Made {
    parts: Vec<(Value, TypeId, *mut u8)>,
}

// SAFETY: the blocks are this value's alone (made for it, not shared with
// any other value), and the thread it is sent to is the only one that
// counts them from then on.
unsafe impl Send for Made {}

impl Made {
    pub(crate) fn append(&mut self, other: &mut Made) {
        self.parts.append(&mut other.parts);
    }
}

/// The address of the payload of a list, table or record `Value`, which
/// values sharing it share.
fn value_addr(v: &Value) -> Option<usize> {
    match v {
        Value::List(a) => Some(std::sync::Arc::as_ptr(a).addr()),
        Value::Table(a) => Some(std::sync::Arc::as_ptr(a).addr()),
        Value::Record(r) => Some(r.addr()),
        _ => None,
    }
}

/// The block of the value of a layout of kind `kind` at `p`, when it is one
/// that crossings remember (a list that is not empty, a table, a boxed
/// record, a choice with fields).
unsafe fn crossing_block(kind: &Kind, p: *const u8) -> Option<*mut u8> {
    let b = match kind {
        Kind::List { .. } | Kind::Table { .. } | Kind::Record { boxed: true, .. } => {
            // SAFETY: the word of a block.
            unsafe { rd_ptr(p) }
        }
        Kind::Variant(v) if !v.in_place => {
            // SAFETY: the word of a block.
            unsafe { rd_ptr(p) }
        }
        _ => return None,
    };
    (!b.is_null() && b != empty_list()).then_some(b)
}

/// Whether `b` is a block (not null) held by one holder alone, on this
/// thread (a count of 1: not shared between threads, not immortal).
///
/// # Safety
///
/// `b` is null or a live block.
#[inline]
unsafe fn held_alone(b: *mut u8) -> bool {
    // SAFETY: every block starts with its count.
    !b.is_null() && count::get(unsafe { &*(b as *const AtomicIsize) }) == 1
}

#[inline]
unsafe fn rd_ptr(p: *const u8) -> *mut u8 {
    // SAFETY: the caller gives the address of a pointer word.
    unsafe { (p as *const *mut u8).read() }
}

/// Writes the pointer `v` as the word at `p` (8 bytes, aligned to 8):
/// where pointers are 32 bits (WebAssembly), its high half is zero, so the
/// word is the address whether it is read back as a pointer or as a `u64`
/// (typed code compares words: null, `missing`, options; spec/typed.md
/// §3.1). Every pointer word of typed memory is written with it (PROM-143).
#[inline(always)]
pub(crate) unsafe fn wr_ptr(p: *mut u8, v: *mut u8) {
    // SAFETY: the caller gives the address of a pointer word.
    unsafe {
        (p as *mut *mut u8).write(v);
        #[cfg(target_pointer_width = "32")]
        (p.add(4) as *mut u32).write(0);
    }
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(
    cfg!(target_endian = "little"),
    "an address is the low half of its word"
);

/// Whether the text at `p` holds a shared string (the word at
/// [`TEXT_DATA_AT`] is neither null, for a text kept in place, nor 1, for
/// `missing`).
#[inline]
unsafe fn text_shared(p: *const u8) -> bool {
    // SAFETY: a text at `p`.
    unsafe { rd_ptr(p.add(TEXT_DATA_AT)).addr() > 1 }
}

/// The word of option `n` of a choice.
fn option_word(n: usize) -> *mut u8 {
    ptr::without_provenance_mut((n << 1) | 1)
}

/// Whether the body (of layout `body`) at `base` holds fields its type does
/// not declare: its `extra` word is there and not null.
///
/// # Safety
///
/// A body of `body`'s layout at `base`.
#[inline]
unsafe fn has_extra(body: &super::layout::Body, base: *const u8) -> bool {
    // SAFETY: the `extra` word of the body, when it has one.
    body.extra
        .is_some_and(|x| unsafe { !rd_ptr(base.add(x)).is_null() })
}

/// The record a value of a choice with fields is, as today: its `kind`
/// and fields, in the order of their names.
fn sorted_record(mut fields: Vec<(Name, Value)>) -> Value {
    fields.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    Value::sorted_record(fields)
}

impl Layouts {
    // ----- copy and drop -----

    /// Copies the value of type `t` at `src` to `dst` (uninitialized), one
    /// more count for each pointer in it.
    ///
    /// # Safety
    ///
    /// `src` holds a value of `t` ([module docs](self)); `dst` is room for
    /// one, not overlapping it.
    pub unsafe fn copy(&self, t: TypeId, src: *const u8, dst: *mut u8) {
        let l = self.get(t);
        // SAFETY: as the caller promises.
        unsafe {
            ptr::copy_nonoverlapping(src, dst, l.size);
            self.retain_ptrs(&l.pointers, src, dst);
        }
    }

    /// After the bytes of a value are copied from `src` to `dst`: one more
    /// count for each of `ptrs`.
    unsafe fn retain_ptrs(&self, ptrs: &[Ptr], src: *const u8, dst: *mut u8) {
        for p in ptrs {
            // SAFETY: `ptrs` are those of the value at `src` and `dst`.
            unsafe {
                match *p {
                    Ptr::Text(at) => {
                        if text_shared(src.add(at)) {
                            let t = (*(src.add(at) as *const Text)).clone();
                            ptr::write(dst.add(at) as *mut Text, t);
                        }
                    }
                    Ptr::Dyn(at) => {
                        let v = (*(src.add(at) as *const Value)).clone();
                        ptr::write(dst.add(at) as *mut Value, v);
                    }
                    Ptr::Block(at, _) | Ptr::Extra(at) => {
                        let b = rd_ptr(src.add(at));
                        if !b.is_null() {
                            retain(b);
                        }
                    }
                    Ptr::Choice(at) => {
                        let b = rd_ptr(src.add(at));
                        if !b.is_null() && b.addr() & 1 == 0 {
                            retain(b);
                        }
                    }
                    Ptr::Guarded { flag, at, inner } => {
                        if *src.add(flag) == 0 {
                            let ptrs = &self.get(inner).pointers;
                            self.retain_ptrs(ptrs, src.add(at), dst.add(at));
                        }
                    }
                }
            }
        }
    }

    /// Drops the value of type `t` at `p`: one count less for each pointer
    /// in it, each block freed with its last count. The memory is left as
    /// it is, to be forgotten.
    ///
    /// # Safety
    ///
    /// `p` holds a value of `t` ([module docs](self)), or zeroes, or a value
    /// `FromDyn` left half made.
    pub unsafe fn drop_value(&self, t: TypeId, p: *mut u8) {
        // SAFETY: as the caller promises.
        unsafe { self.drop_ptrs(reuse::here(), &self.get(t).pointers, p) }
    }

    unsafe fn drop_ptrs(&self, here: reuse::Here, ptrs: &[Ptr], p: *mut u8) {
        for q in ptrs {
            // SAFETY: `ptrs` are those of the value at `p`.
            unsafe { self.drop_ptr(here, q, p) }
        }
    }

    /// Drops pointer `q` of the value at `p`. Inlined into the loops that
    /// drop a value's pointers, so that dropping a list's items is one
    /// loop, with no call for each item.
    #[inline(always)]
    unsafe fn drop_ptr(&self, here: reuse::Here, q: &Ptr, p: *mut u8) {
        // SAFETY: `q` is a pointer of the value at `p`.
        unsafe {
            match *q {
                Ptr::Text(at) => {
                    if text_shared(p.add(at)) {
                        ptr::drop_in_place(p.add(at) as *mut Text);
                    }
                }
                Ptr::Dyn(at) => ptr::drop_in_place(p.add(at) as *mut Value),
                Ptr::Block(at, t) => {
                    let b = rd_ptr(p.add(at));
                    if !b.is_null() && release(b) {
                        self.free_block_in(here, t, b);
                    }
                }
                Ptr::Choice(at) => {
                    let b = rd_ptr(p.add(at));
                    if !b.is_null() && b.addr() & 1 == 0 && release(b) {
                        drop(unboxed::<Text>(b));
                    }
                }
                Ptr::Extra(at) => {
                    let b = rd_ptr(p.add(at));
                    if !b.is_null() && release(b) {
                        drop(unboxed::<Extra>(b));
                    }
                }
                Ptr::Guarded { flag, at, inner } => {
                    if *p.add(flag) == 0 {
                        self.drop_ptrs(here, &self.get(inner).pointers, p.add(at));
                    }
                }
            }
        }
    }

    /// Drops `n` values, `stride` bytes apart from `p`, whose pointers are
    /// `ptrs`: the items of a list or a table. One loop for the common
    /// shapes (one or two pointers: a list of texts, of records with a
    /// text and their `extra` word, ...), each pointer's case found once
    /// for every item.
    #[inline]
    unsafe fn drop_items(
        &self,
        here: reuse::Here,
        ptrs: &[Ptr],
        p: *mut u8,
        n: usize,
        stride: usize,
    ) {
        // SAFETY (each): item `i` of the values at `p` has pointers `ptrs`.
        unsafe {
            match ptrs {
                [] => {}
                [Ptr::Text(at)] => {
                    // Four at a time: their data words together, most
                    // often each null (kept in place) or 1 (`missing`).
                    let mut i = 0;
                    let data = |i: usize| rd_ptr(p.add(i * stride + at + TEXT_DATA_AT)).addr();
                    while i + 4 <= n {
                        if data(i) | data(i + 1) | data(i + 2) | data(i + 3) > 1 {
                            for k in i..i + 4 {
                                let t = p.add(k * stride + at);
                                if text_shared(t) {
                                    ptr::drop_in_place(t as *mut Text);
                                }
                            }
                        }
                        i += 4;
                    }
                    for i in i..n {
                        let t = p.add(i * stride + at);
                        if text_shared(t) {
                            ptr::drop_in_place(t as *mut Text);
                        }
                    }
                }
                // Choices with fields kept in place: the option word (an
                // odd word, unless an answer outside the list) and the
                // `extra` word (most often null).
                [Ptr::Choice(c), Ptr::Extra(e)] => {
                    for i in 0..n {
                        let v = p.add(i * stride);
                        if rd_ptr(v.add(*c)).addr() & 1 == 0 {
                            self.drop_ptr(here, &Ptr::Choice(*c), v);
                        }
                        if !rd_ptr(v.add(*e)).is_null() {
                            self.drop_ptr(here, &Ptr::Extra(*e), v);
                        }
                    }
                }
                // Records whose only pointer is their `extra` word, most
                // often null.
                [Ptr::Extra(at)] => {
                    // Four at a time: one test of the four words together,
                    // most often all null.
                    let mut i = 0;
                    while i + 4 <= n {
                        let w = |k: usize| rd_ptr(p.add((i + k) * stride + at)).addr();
                        if w(0) | w(1) | w(2) | w(3) != 0 {
                            for k in 0..4 {
                                let v = p.add((i + k) * stride);
                                if !rd_ptr(v.add(*at)).is_null() {
                                    self.drop_ptr(here, &Ptr::Extra(*at), v);
                                }
                            }
                        }
                        i += 4;
                    }
                    for i in i..n {
                        let v = p.add(i * stride);
                        if !rd_ptr(v.add(*at)).is_null() {
                            self.drop_ptr(here, &Ptr::Extra(*at), v);
                        }
                    }
                }
                // Blocks of one type (boxed records, choices with fields):
                // the type looked at once.
                [Ptr::Block(at, t)] => {
                    let kind = &self.get(*t).kind;
                    if let Kind::Variant(v) = kind
                        && v.options.len() <= SIMPLE_OPTIONS
                    {
                        self.drop_variants(here, v, kind, p.add(*at), n, stride);
                        return;
                    }
                    for i in 0..n {
                        let b = rd_ptr(p.add(i * stride + at));
                        if !b.is_null() && release(b) {
                            self.free_block_of(here, kind, b);
                        }
                    }
                }
                [q] => {
                    for i in 0..n {
                        self.drop_ptr(here, q, p.add(i * stride));
                    }
                }
                [q, r] => {
                    for i in 0..n {
                        let v = p.add(i * stride);
                        self.drop_ptr(here, q, v);
                        self.drop_ptr(here, r, v);
                    }
                }
                _ => {
                    for i in 0..n {
                        let v = p.add(i * stride);
                        for q in ptrs {
                            self.drop_ptr(here, q, v);
                        }
                    }
                }
            }
        }
    }

    /// [`Layouts::drop_items`] of `n` choices with fields of `v` (of kind
    /// `kind`), the first at `p`, `stride` bytes apart: the block of an
    /// option whose only pointer is its `extra` word, most often null, is
    /// freed here, with its size found once for each option, not through
    /// [`Layouts::free_block_of`] for each item.
    #[inline(never)]
    unsafe fn drop_variants(
        &self,
        here: reuse::Here,
        v: &Variant,
        kind: &Kind,
        p: *mut u8,
        n: usize,
        stride: usize,
    ) {
        // For each option: its block's size and where its `extra` word
        // is, when that is all it holds.
        let mut simple = [None::<(usize, Option<usize>)>; SIMPLE_OPTIONS];
        for (k, o) in v.options.iter().enumerate() {
            simple[k] = match &o.body.pointers[..] {
                [] => Some((HEAD + o.body.size, None)),
                [Ptr::Extra(e)] => Some((HEAD + o.body.size, Some(*e))),
                _ => None,
            };
        }
        // SAFETY (each): item `i` is a choice of `v`: null, or the address
        // of its block.
        unsafe {
            for i in 0..n {
                let b = rd_ptr(p.add(i * stride));
                if b.is_null() || !release(b) {
                    continue;
                }
                let option = (b.add(HEAD) as *const u64).read();
                match simple.get(option as usize).copied().flatten() {
                    Some((size, extra)) => {
                        if let Some(e) = extra
                            && !rd_ptr(b.add(HEAD + e)).is_null()
                        {
                            self.drop_ptr(here, &Ptr::Extra(e), b.add(HEAD));
                        }
                        free_block_in(here, b, size);
                    }
                    None => self.free_block_of(here, kind, b),
                }
            }
        }
    }

    /// Frees block `b` of a value of type `t`, its last count gone.
    unsafe fn free_block(&self, t: TypeId, b: *mut u8) {
        // SAFETY: as the caller promises.
        unsafe { self.free_block_in(reuse::here(), t, b) }
    }

    /// [`Layouts::free_block`] with this thread's cache of blocks found.
    unsafe fn free_block_in(&self, here: reuse::Here, t: TypeId, b: *mut u8) {
        // SAFETY: as the caller promises.
        unsafe { self.free_block_of(here, &self.get(t).kind, b) }
    }

    /// [`Layouts::free_block_in`] of a block whose type's kind is `kind`.
    #[inline]
    unsafe fn free_block_of(&self, here: reuse::Here, kind: &Kind, b: *mut u8) {
        // SAFETY: `b` is a block of a value of a type of `kind` that
        // nothing holds.
        unsafe {
            match kind {
                Kind::Record { body, .. } => {
                    for q in &body.pointers {
                        self.drop_ptr(here, q, b.add(HEAD));
                    }
                    free_block_in(here, b, HEAD + body.size);
                }
                Kind::List { item } => {
                    let (len, cap) = list_len_cap(b);
                    let il = self.get(*item);
                    let bytes = LIST_ITEMS + cap * il.size;
                    self.drop_items(here, &il.pointers, b.add(LIST_ITEMS), len, il.size);
                    free_block_in(here, b, bytes);
                }
                Kind::Table { item, .. } => {
                    let mut table = unboxed::<TableData>(b);
                    let il = self.get(*item);
                    let items = table.data.items.as_mut_ptr() as *mut u8;
                    for i in table.data.index.values() {
                        self.drop_ptrs(here, &il.pointers, items.add(i as usize * il.size));
                    }
                    drop(table);
                }
                Kind::Variant(v) => {
                    let p = b.add(HEAD);
                    let option = (p as *const u64).read();
                    if option == OUTSIDE {
                        ptr::drop_in_place(p.add(OUTSIDE_TEXT) as *mut Text);
                        self.drop_ptrs(here, &[Ptr::Extra(OUTSIDE_EXTRA)], p);
                        free_block_in(here, b, HEAD + OUTSIDE_SIZE);
                    } else {
                        let o = &v.options[option as usize];
                        for q in &o.body.pointers {
                            self.drop_ptr(here, q, p);
                        }
                        free_block_in(here, b, HEAD + o.body.size);
                    }
                }
                _ => unreachable!("a block of a list, table, record or choice with fields"),
            }
        }
    }

    // ----- shared between threads -----

    /// Marks every block the value of type `t` at `p` holds shared between
    /// threads (spec/typed.md §4.5): its count made negative, so that it is
    /// changed atomically from now on. A walk that stops at blocks already
    /// shared or immortal. Before other threads can see the value
    /// (`together`).
    ///
    /// # Safety
    ///
    /// `p` holds a value of `t` ([module docs](self)) that no other thread
    /// sees yet, but through blocks already shared.
    pub unsafe fn share_value(&self, t: TypeId, p: *const u8) {
        // SAFETY: as the caller promises.
        unsafe { self.share_ptrs(&self.get(t).pointers, p) }
    }

    unsafe fn share_ptrs(&self, ptrs: &[Ptr], p: *const u8) {
        for q in ptrs {
            // SAFETY: `ptrs` are those of the value at `p`.
            unsafe {
                match *q {
                    Ptr::Text(at) => {
                        if text_shared(p.add(at)) {
                            (*(p.add(at) as *const Text)).share();
                        }
                    }
                    // A `Value`'s counts are always atomic.
                    Ptr::Dyn(_) => {}
                    Ptr::Block(at, t) => {
                        let b = rd_ptr(p.add(at));
                        if !b.is_null() && share(b) {
                            self.share_block(t, b);
                        }
                    }
                    Ptr::Choice(at) => {
                        let b = rd_ptr(p.add(at));
                        if !b.is_null() && b.addr() & 1 == 0 && share(b) {
                            (*(b as *const Boxed<Text>)).data.share();
                        }
                    }
                    // Extra fields are `Value`s.
                    Ptr::Extra(at) => {
                        let b = rd_ptr(p.add(at));
                        if !b.is_null() {
                            share(b);
                        }
                    }
                    Ptr::Guarded { flag, at, inner } => {
                        if *p.add(flag) == 0 {
                            self.share_ptrs(&self.get(inner).pointers, p.add(at));
                        }
                    }
                }
            }
        }
    }

    /// Marks what block `b` of a value of type `t`, just marked shared,
    /// holds.
    unsafe fn share_block(&self, t: TypeId, b: *mut u8) {
        // SAFETY: `b` is a live block of a value of `t`.
        unsafe {
            match &self.get(t).kind {
                Kind::Record { body, .. } => self.share_ptrs(&body.pointers, b.add(HEAD)),
                Kind::List { item } => {
                    let (len, _) = list_len_cap(b);
                    let il = self.get(*item);
                    if il.pointers.is_empty() {
                        return;
                    }
                    for i in 0..len {
                        self.share_ptrs(&il.pointers, b.add(LIST_ITEMS + i * il.size));
                    }
                }
                Kind::Table { item, .. } => {
                    let table = &(*(b as *const Boxed<TableData>)).data;
                    for k in table.index.keys() {
                        k.share();
                    }
                    let il = self.get(*item);
                    if il.pointers.is_empty() {
                        return;
                    }
                    let items = table.items.as_ptr() as *const u8;
                    for i in table.index.values() {
                        self.share_ptrs(&il.pointers, items.add(i as usize * il.size));
                    }
                }
                Kind::Variant(v) => {
                    let p = b.add(HEAD) as *const u8;
                    let option = (p as *const u64).read();
                    if option == OUTSIDE {
                        (*(p.add(OUTSIDE_TEXT) as *const Text)).share();
                        self.share_ptrs(&[Ptr::Extra(OUTSIDE_EXTRA)], p);
                    } else {
                        self.share_ptrs(&v.options[option as usize].body.pointers, p);
                    }
                }
                _ => unreachable!("a block of a list, table, record or choice with fields"),
            }
        }
    }

    // ----- missing -----

    /// Writes `missing` at `p`, a value of type `t`: an optional value,
    /// `missing`, `nothing` or `dyn`. What was there is overwritten, not
    /// dropped.
    unsafe fn write_missing(&self, t: TypeId, p: *mut u8) -> bool {
        // SAFETY: room for a value of `t` at `p`.
        unsafe {
            match &self.get(t).kind {
                Kind::Unit => true,
                Kind::Dyn => {
                    ptr::write(p as *mut Value, Value::Missing);
                    true
                }
                Kind::Optional { inner, niche } => match *niche {
                    Niche::Same => self.write_missing(*inner, p),
                    Niche::Null => {
                        wr_ptr(p, ptr::null_mut());
                        true
                    }
                    Niche::Text => {
                        ptr::write_bytes(p, 0, TEXT_DATA_AT);
                        wr_ptr(p.add(TEXT_DATA_AT), ptr::without_provenance_mut(1));
                        true
                    }
                    Niche::Byte(b) => {
                        *p = b;
                        true
                    }
                    Niche::Flag { flag, .. } => {
                        *p.add(flag) = 1;
                        true
                    }
                },
                _ => false,
            }
        }
    }

    /// Whether the value of type `t` at `p` is `missing`.
    unsafe fn is_missing(&self, t: TypeId, p: *const u8) -> bool {
        // SAFETY: a value of `t` at `p`.
        unsafe {
            match &self.get(t).kind {
                Kind::Unit => true,
                Kind::Dyn => matches!(*(p as *const Value), Value::Missing),
                Kind::Optional { inner, niche } => match *niche {
                    Niche::Same => self.is_missing(*inner, p),
                    Niche::Null => rd_ptr(p).is_null(),
                    Niche::Text => rd_ptr(p.add(TEXT_DATA_AT)).addr() == 1,
                    Niche::Byte(b) => *p == b,
                    Niche::Flag { flag, .. } => *p.add(flag) == 1,
                },
                _ => false,
            }
        }
    }

    // ----- ToDyn -----

    /// The `Value` of the value of type `t` at `p`, as today's runtime has
    /// it (spec/typed.md §3.9): records with their fields in the order of
    /// their names, the extra fields merged in, optional fields left out
    /// or `missing` as they were; choices as their answer; numbers whole
    /// or not as they were.
    ///
    /// # Safety
    ///
    /// `p` holds a value of `t` ([module docs](self)).
    pub unsafe fn to_dyn(&self, t: TypeId, p: *const u8) -> Value {
        // SAFETY: as the caller promises.
        unsafe { self.to_dyn_in(t, p, None) }
    }

    /// [`Layouts::to_dyn`], the `Value` of a block that crossed before
    /// taken from `cx` (and a block that crosses for the first time
    /// remembered there).
    ///
    /// # Safety
    ///
    /// As [`Layouts::to_dyn`]; `cx` holds only crossings of these layouts.
    pub(crate) unsafe fn to_dyn_in(
        &self,
        t: TypeId,
        p: *const u8,
        mut cx: Option<&mut Crossings>,
    ) -> Value {
        // Whole numbers and yes/no, the most common, at once: no block.
        match self.get(t).kind {
            // SAFETY: as the caller promises.
            Kind::Integer => return Value::Int(unsafe { (p as *const i64).read() }),
            // SAFETY: as the caller promises.
            Kind::YesNo => return Value::Bool(unsafe { *p } != 0),
            _ => {}
        }
        // A block that crossed before: its `Value` again.
        if let Some(c) = cx.as_deref_mut()
            && let Some(b) = unsafe { crossing_block(&self.get(t).kind, p) }
            && let Some((v, _)) = c.values.get(&(b.addr(), t.0))
        {
            return v.clone();
        }
        if let Some(c) = cx.as_deref_mut() {
            c.depth += 1;
        }
        // SAFETY: as the caller promises.
        let v = unsafe { self.to_dyn_new(t, p, cx.as_deref_mut()) };
        if let Some(c) = cx.as_deref_mut() {
            c.depth -= 1;
        }
        if let Some(c) = cx
            && c.keeps(&self.get(t).kind)
            && let Some(b) = unsafe { crossing_block(&self.get(t).kind, p) }
        {
            // SAFETY: a block of a value of `t`.
            unsafe { c.remember(self, b, t, &v) };
        }
        v
    }

    /// [`Layouts::to_dyn_in`] of a value given away: its `Value`, the value
    /// at `p` dropped as by [`Layouts::drop_value`]. One walk does both:
    /// a block held only by this value, which no crossing keeps, has its
    /// parts taken (texts moved, not counted again and let go) as its
    /// `Value` is made, then is freed, its parts already gone; other
    /// blocks are converted, then let go (spec/typed.md §6.41).
    ///
    /// # Safety
    ///
    /// As [`Layouts::to_dyn_in`]; the value at `p` is the caller's, and is
    /// to be forgotten after.
    pub(crate) unsafe fn take_dyn_in(
        &self,
        t: TypeId,
        p: *mut u8,
        cx: Option<&mut Crossings>,
    ) -> Value {
        // SAFETY: as the caller promises.
        unsafe { self.take_in(reuse::here(), t, p, cx) }
    }

    /// [`Layouts::take_dyn_in`] with this thread's arena found.
    ///
    /// # Safety
    ///
    /// As [`Layouts::take_dyn_in`].
    unsafe fn take_in(
        &self,
        here: reuse::Here,
        t: TypeId,
        p: *mut u8,
        mut cx: Option<&mut Crossings>,
    ) -> Value {
        let kind = &self.get(t).kind;
        // A block that crossed before, or one that is kept now: as before.
        if let Some(c) = cx.as_deref_mut()
            && (c.keeps(kind)
                || unsafe { crossing_block(kind, p) }
                    .is_some_and(|b| c.values.contains_key(&(b.addr(), t.0))))
        {
            // SAFETY: as the caller promises.
            unsafe {
                let v = self.to_dyn_in(t, p, Some(c));
                self.drop_ptrs(here, &self.get(t).pointers, p);
                return v;
            }
        }
        if let Some(c) = cx.as_deref_mut() {
            c.depth += 1;
        }
        // SAFETY: as the caller promises.
        let v = unsafe { self.take_dyn_new(here, t, kind, p, cx.as_deref_mut()) };
        if let Some(c) = cx {
            c.depth -= 1;
        }
        v
    }

    /// [`Layouts::take_dyn_in`] of a value no crossing has or keeps.
    ///
    /// # Safety
    ///
    /// As [`Layouts::take_dyn_in`]; `kind` is `t`'s.
    unsafe fn take_dyn_new(
        &self,
        here: reuse::Here,
        t: TypeId,
        kind: &Kind,
        p: *mut u8,
        mut cx: Option<&mut Crossings>,
    ) -> Value {
        // SAFETY: as the caller promises.
        unsafe {
            match kind {
                Kind::Text => return Value::Text(ptr::read(p as *const Text)),
                Kind::Bytes => return Value::Bytes(ptr::read(p as *const Bytes)),
                Kind::Dyn => return ptr::read(p as *const Value),
                Kind::Optional { inner, niche } => {
                    if !self.is_missing(t, p) {
                        let at = match niche {
                            Niche::Flag { at, .. } => *at,
                            _ => 0,
                        };
                        return self.take_in(here, *inner, p.add(at), cx);
                    }
                }
                Kind::Record { body, boxed: false } if !has_extra(body, p) => {
                    return self.take_fields(here, body, p, None, cx);
                }
                Kind::Record { body, boxed: true } => {
                    let b = rd_ptr(p);
                    if held_alone(b) && !has_extra(body, b.add(HEAD)) {
                        let v = self.take_fields(here, body, b.add(HEAD), None, cx);
                        free_block_in(here, b, HEAD + body.size);
                        return v;
                    }
                }
                Kind::Variant(v) if v.in_place => {
                    if let (base, Some(option)) = v.option_at(p)
                        && let Some(at) = v.options[option].kind_at
                        && !has_extra(&v.options[option].body, base)
                    {
                        let o = &v.options[option];
                        return self.take_fields(
                            here,
                            &o.body,
                            base.cast_mut(),
                            Some((at as usize, &o.name)),
                            cx,
                        );
                    }
                }
                Kind::Variant(v) => {
                    let b = rd_ptr(p);
                    if held_alone(b)
                        && let (base, Some(option)) = v.option_at(p)
                        && let Some(at) = v.options[option].kind_at
                        && !has_extra(&v.options[option].body, base)
                    {
                        let o = &v.options[option];
                        let out = self.take_fields(
                            here,
                            &o.body,
                            base.cast_mut(),
                            Some((at as usize, &o.name)),
                            cx,
                        );
                        free_block_in(here, b, HEAD + o.body.size);
                        return out;
                    }
                }
                Kind::List { item } => {
                    let b = rd_ptr(p);
                    if b != empty_list() && held_alone(b) {
                        let (len, cap) = list_len_cap(b);
                        let size = self.get(*item).size;
                        let items: Vec<Value> = (0..len)
                            .map(|i| {
                                self.take_in(
                                    here,
                                    *item,
                                    b.add(LIST_ITEMS + i * size),
                                    cx.as_deref_mut(),
                                )
                            })
                            .collect();
                        free_block_in(here, b, LIST_ITEMS + cap * size);
                        return Value::list(items);
                    }
                }
                _ => {}
            }
            // Anything else: converted, then let go.
            let v = self.to_dyn_new(t, p, cx);
            self.drop_ptrs(here, &self.get(t).pointers, p);
            v
        }
    }

    /// [`Layouts::fields_to_dyn`] of a body given away: each field's
    /// `Value` taken ([`Layouts::take_dyn_in`]), a field left out dropped.
    ///
    /// # Safety
    ///
    /// As [`Layouts::fields_to_dyn`]; the body is the caller's, and is to
    /// be forgotten after (its block freed, if it has one).
    unsafe fn take_fields(
        &self,
        here: reuse::Here,
        body: &super::layout::Body,
        base: *mut u8,
        kind: Option<(usize, &Text)>,
        mut cx: Option<&mut Crossings>,
    ) -> Value {
        let cap = body.fields.len() + kind.is_some() as usize;
        let mut r = crate::value::Record::with_capacity(cap);
        let room = r.room();
        let mut n = 0;
        let (kind_at, answer) = match kind {
            Some((at, answer)) => (at, Some(answer)),
            None => (usize::MAX, None),
        };
        // SAFETY: a body of `body`'s layout at `base`, the caller's; the
        // record has room for each field and the answer, written once each
        // in the order of their names, and counted at the end.
        unsafe {
            for (k, &i) in body.by_name.iter().enumerate() {
                if k == kind_at
                    && let Some(a) = answer
                {
                    room.add(n).write((name_kind(), Value::Choice(a.clone())));
                    n += 1;
                }
                let f = &body.fields[i as usize];
                let at = base.add(f.offset);
                if f.bit.is_some_and(|b| bit(base.add(body.absent), b)) {
                    self.drop_ptrs(here, &self.get(f.ty).pointers, at);
                    continue;
                }
                let v = match f.direct {
                    Direct::Integer => Value::Int((at as *const i64).read()),
                    Direct::YesNo => Value::Bool(*at != 0),
                    Direct::Text => Value::Text(ptr::read(at as *const Text)),
                    Direct::No => self.take_in(here, f.ty, at, cx.as_deref_mut()),
                };
                room.add(n).write((f.name.clone(), v));
                n += 1;
            }
            if kind_at >= body.by_name.len()
                && let Some(a) = answer
            {
                room.add(n).write((name_kind(), Value::Choice(a.clone())));
                n += 1;
            }
            debug_assert!(n <= cap);
            r.set_len(n);
        }
        Value::Record(r)
    }

    unsafe fn to_dyn_new(&self, t: TypeId, p: *const u8, mut cx: Option<&mut Crossings>) -> Value {
        // SAFETY: as the caller promises.
        unsafe {
            match &self.get(t).kind {
                Kind::Integer => Value::Int((p as *const i64).read()),
                Kind::Number => match *p {
                    super::layout::NUMBER_WHOLE => Value::Int((p.add(8) as *const i64).read()),
                    _ => Value::Num((p.add(8) as *const f64).read()),
                },
                Kind::YesNo => Value::Bool(*p != 0),
                Kind::Text => Value::Text((*(p as *const Text)).clone()),
                Kind::Bytes => Value::Bytes((*(p as *const Bytes)).clone()),
                Kind::Unit => Value::Missing,
                Kind::Dyn => (*(p as *const Value)).clone(),
                Kind::Choice { options } => match self.choice_text(options, rd_ptr(p)) {
                    Some(t) => Value::Choice(t.clone()),
                    None => Value::Missing,
                },
                Kind::List { item } => {
                    let b = rd_ptr(p);
                    let (len, _) = list_len_cap(b);
                    let size = self.get(*item).size;
                    if let Kind::Record { body, boxed: false } = &self.get(*item).kind
                        && body.fields.iter().all(|f| f.direct != Direct::No)
                    {
                        return Value::list(self.flat_records_to_dyn(
                            body,
                            b.add(LIST_ITEMS),
                            len,
                            size,
                        ));
                    }
                    Value::list(
                        (0..len)
                            .map(|i| {
                                self.to_dyn_in(
                                    *item,
                                    b.add(LIST_ITEMS + i * size),
                                    cx.as_deref_mut(),
                                )
                            })
                            .collect(),
                    )
                }
                Kind::Table { item, keys } => {
                    let table = &*(rd_ptr(p) as *const Boxed<TableData>);
                    let size = self.get(*item).size;
                    let items = table.data.items.as_ptr() as *const u8;
                    let entries: Entries = match keys {
                        crate::types::Keys::Text => table
                            .data
                            .index
                            .iter()
                            .map(|(k, i)| {
                                (
                                    k.clone(),
                                    self.to_dyn_in(
                                        *item,
                                        items.add(i as usize * size),
                                        cx.as_deref_mut(),
                                    ),
                                )
                            })
                            .collect(),
                        crate::types::Keys::Integer => table
                            .data
                            .index
                            .int_iter()
                            .map(|(k, i)| {
                                (
                                    Entries::int_key(k),
                                    self.to_dyn_in(
                                        *item,
                                        items.add(i as usize * size),
                                        cx.as_deref_mut(),
                                    ),
                                )
                            })
                            .collect::<Entries>()
                            .keyed(true),
                    };
                    Value::table_of(entries)
                }
                Kind::Optional { inner, niche } => {
                    if self.is_missing(t, p) {
                        return Value::Missing;
                    }
                    let at = match niche {
                        Niche::Flag { at, .. } => *at,
                        _ => 0,
                    };
                    self.to_dyn_in(*inner, p.add(at), cx)
                }
                Kind::Record { body, boxed } => {
                    let base = if *boxed {
                        rd_ptr(p).add(HEAD) as *const u8
                    } else {
                        p
                    };
                    self.record_to_dyn(body, base, cx)
                }
                Kind::Variant(v) => {
                    let (base, option) = v.option_at(p);
                    let mut out = vec![];
                    match option {
                        None if v.in_place => {
                            // The block of the answer's text, then the
                            // `extra` word.
                            let text = (*(rd_ptr(base) as *const Boxed<Text>)).data.clone();
                            out.push((name_kind(), Value::Choice(text)));
                            extra_to_dyn(base.add(super::layout::VARIANT_EXTRA), &mut out);
                        }
                        None => {
                            let text = (*(base.add(OUTSIDE_TEXT) as *const Text)).clone();
                            out.push((name_kind(), Value::Choice(text)));
                            extra_to_dyn(base.add(OUTSIDE_EXTRA), &mut out);
                        }
                        Some(option)
                            if v.options[option].kind_at.is_some()
                                && !has_extra(&v.options[option].body, base) =>
                        {
                            let o = &v.options[option];
                            let kind = (o.kind_at.unwrap_or(0) as usize, &o.name);
                            return self.fields_to_dyn(&o.body, base, Some(kind), cx);
                        }
                        Some(option) => {
                            let o = &v.options[option];
                            out.push((name_kind(), Value::Choice(o.name.clone())));
                            self.body_to_dyn(&o.body, base, &mut out, cx);
                        }
                    }
                    sorted_record(out)
                }
            }
        }
    }

    /// The answer a choice's word stands for; `None` for `missing`.
    fn choice_text<'a>(&self, options: &'a [Text], w: *mut u8) -> Option<&'a Text> {
        if w.is_null() {
            return None;
        }
        if w.addr() & 1 == 1 {
            return Some(&options[w.addr() >> 1]);
        }
        // SAFETY: an even word that is not null is the block of an answer
        // outside the list, which lives while the choice does.
        Some(unsafe { &(*(w as *const Boxed<Text>)).data })
    }

    /// The `Value` of the record whose body (of layout `body`) is at
    /// `base`. Without extra fields, its fields are written straight into
    /// the record, in the order of their names (`by_name`): no list of
    /// them to make, sort and copy (spec/typed.md §6.40).
    ///
    /// # Safety
    ///
    /// A body of `body`'s layout at `base`.
    unsafe fn record_to_dyn(
        &self,
        body: &super::layout::Body,
        base: *const u8,
        cx: Option<&mut Crossings>,
    ) -> Value {
        // SAFETY: a body of `body`'s layout at `base`.
        unsafe {
            if has_extra(body, base) {
                let mut out = Vec::with_capacity(body.fields.len() + 1);
                self.body_to_dyn(body, base, &mut out, cx);
                return sorted_record(out);
            }
            self.fields_to_dyn(body, base, None, cx)
        }
    }

    /// The `Value` of the body (of layout `body`, without extra fields) at
    /// `base`: its fields written straight into the record, in the order
    /// of their names (`by_name`); with `kind`, an option of a choice with
    /// fields, whose answer is the field `kind`, written among them where
    /// its name goes (after that many of them).
    ///
    /// # Safety
    ///
    /// A body of `body`'s layout at `base`, whose `extra` word, if it has
    /// one, is null; no field of `body` is named `kind` when `kind` is
    /// given.
    unsafe fn fields_to_dyn(
        &self,
        body: &super::layout::Body,
        base: *const u8,
        kind: Option<(usize, &Text)>,
        mut cx: Option<&mut Crossings>,
    ) -> Value {
        let cap = body.fields.len() + kind.is_some() as usize;
        let mut r = crate::value::Record::with_capacity(cap);
        let room = r.room();
        let mut n = 0;
        let (kind_at, answer) = match kind {
            Some((at, answer)) => (at, Some(answer)),
            None => (usize::MAX, None),
        };
        // SAFETY: a body of `body`'s layout at `base`; the record has room
        // for each field and the answer, written once each in the order of
        // their names, and counted at the end.
        unsafe {
            for (k, &i) in body.by_name.iter().enumerate() {
                if k == kind_at
                    && let Some(a) = answer
                {
                    room.add(n).write((name_kind(), Value::Choice(a.clone())));
                    n += 1;
                }
                let f = &body.fields[i as usize];
                if f.bit.is_some_and(|b| bit(base.add(body.absent), b)) {
                    continue;
                }
                let at = base.add(f.offset);
                let v = match f.direct {
                    Direct::Integer => Value::Int((at as *const i64).read()),
                    Direct::YesNo => Value::Bool(*at != 0),
                    Direct::Text => Value::Text((*(at as *const Text)).clone()),
                    Direct::No => self.to_dyn_in(f.ty, at, cx.as_deref_mut()),
                };
                room.add(n).write((f.name.clone(), v));
                n += 1;
            }
            if kind_at >= body.by_name.len()
                && let Some(a) = answer
            {
                room.add(n).write((name_kind(), Value::Choice(a.clone())));
                n += 1;
            }
            debug_assert!(n <= cap);
            r.set_len(n);
        }
        Value::Record(r)
    }

    /// The `Value`s of `len` records in place, of layout `body`, `size`
    /// bytes apart from `items`, each field an integer, yes/no or text
    /// (a list of the lexer's tokens): as [`Layouts::record_to_dyn`] of
    /// each, with the fields looked at once for all of them and this
    /// thread's blocks of records found once (spec/typed.md §6.47). Such a
    /// record is never a crossing, nor holds one.
    ///
    /// # Safety
    ///
    /// `len` bodies of `body`'s layout at `items`, `size` bytes apart;
    /// every field of `body` is [`Direct`].
    unsafe fn flat_records_to_dyn(
        &self,
        body: &super::layout::Body,
        items: *const u8,
        len: usize,
        size: usize,
    ) -> Vec<Value> {
        // What each field needs, side by side in the order of the names
        // (not reached through the body's fields for each record).
        let fields: Vec<(Name, usize, Option<u32>, Direct)> = (body.by_name.iter())
            .map(|&i| {
                let f = &body.fields[i as usize];
                (f.name.clone(), f.offset, f.bit, f.direct)
            })
            .collect();
        let cap = fields.len();
        let mut out = Vec::with_capacity(len);
        crate::value::Records::with(|rs| {
            for i in 0..len {
                // SAFETY: as the caller promises; the record has room for
                // each field, written once each in the order of their
                // names, and counted at the end.
                unsafe {
                    let base = items.add(i * size);
                    if has_extra(body, base) {
                        out.push(self.record_to_dyn(body, base, None));
                        continue;
                    }
                    let mut r = rs.record(cap);
                    let room = r.room();
                    let mut n = 0;
                    for (name, offset, b, direct) in &fields {
                        if b.is_some_and(|b| bit(base.add(body.absent), b)) {
                            continue;
                        }
                        let at = base.add(*offset);
                        let v = match direct {
                            Direct::Integer => Value::Int((at as *const i64).read()),
                            Direct::YesNo => Value::Bool(*at != 0),
                            Direct::Text => Value::Text((*(at as *const Text)).clone()),
                            Direct::No => unreachable!("every field is direct"),
                        };
                        room.add(n).write((name.clone(), v));
                        n += 1;
                    }
                    r.set_len(n);
                    out.push(Value::Record(r));
                }
            }
        });
        out
    }

    unsafe fn body_to_dyn(
        &self,
        body: &super::layout::Body,
        base: *const u8,
        out: &mut Vec<(Name, Value)>,
        mut cx: Option<&mut Crossings>,
    ) {
        // SAFETY: a body of `body`'s layout at `base`.
        unsafe {
            for &i in body.by_name.iter() {
                let f = &body.fields[i as usize];
                if f.bit.is_some_and(|b| bit(base.add(body.absent), b)) {
                    continue;
                }
                out.push((
                    f.name.clone(),
                    self.to_dyn_in(f.ty, base.add(f.offset), cx.as_deref_mut()),
                ));
            }
            if let Some(x) = body.extra {
                extra_to_dyn(base.add(x), out);
            }
        }
    }

    // ----- FromDyn -----

    /// Makes at `dst` the value of type `t` that `v` is, trusting that `v`
    /// has the type (no check of outside values: see
    /// [`Layouts::from_dyn`]); a value of another shape is an error, never
    /// undefined behaviour.
    ///
    /// # Safety
    ///
    /// `dst` is room for a value of `t`, all zero. On `Err`, what is at
    /// `dst` must be dropped ([`Layouts::drop_value`]) or leaks.
    pub unsafe fn adopt_at(&self, t: TypeId, v: &Value, dst: *mut u8) -> Result<(), String> {
        // SAFETY: as the caller promises.
        unsafe { self.adopt_in(t, v, dst, None) }
    }

    /// [`Layouts::adopt_at`], the block of a `Value` that crossed before
    /// taken from `cx` (one more count of it), and a block made for a
    /// `Value` remembered there.
    ///
    /// # Safety
    ///
    /// As [`Layouts::adopt_at`]; `cx` holds only crossings of these
    /// layouts.
    pub(crate) unsafe fn adopt_in(
        &self,
        t: TypeId,
        v: &Value,
        dst: *mut u8,
        mut cx: Option<&mut Crossings>,
    ) -> Result<(), String> {
        // Whole numbers and yes/no, the most common, at once: no block.
        match (&self.get(t).kind, v) {
            // SAFETY: room for a value of `t`, as the caller promises.
            (Kind::Integer, Value::Int(n)) => {
                unsafe { (dst as *mut i64).write(*n) };
                return Ok(());
            }
            // SAFETY: as above.
            (Kind::YesNo, Value::Bool(b)) => {
                unsafe { *dst = u8::from(*b) };
                return Ok(());
            }
            _ => {}
        }
        let key = value_addr(v).map(|a| (a, t.0));
        if let (Some(c), Some(key)) = (cx.as_deref_mut(), key)
            && let Some(&b) = c.blocks.get(&key)
        {
            // SAFETY: the cache holds a count of the block.
            unsafe {
                retain(b);
                wr_ptr(dst, b);
            }
            return Ok(());
        }
        if let Some(c) = cx.as_deref_mut() {
            c.depth += 1;
        }
        // SAFETY: as the caller promises.
        let made = unsafe { self.adopt_new(t, v, dst, cx.as_deref_mut()) };
        if let Some(c) = cx.as_deref_mut() {
            c.depth -= 1;
        }
        made?;
        if let (Some(c), Some(_)) = (cx, key)
            && !c.found_only
            && c.keeps(&self.get(t).kind)
            && let Some(b) = unsafe { crossing_block(&self.get(t).kind, dst) }
        {
            // SAFETY: the block just made for `v`.
            unsafe { c.remember(self, b, t, v) };
        }
        Ok(())
    }

    /// Makes typed, ahead of the run that will be given it, `v`, a value
    /// of type `t` (trusted to have it, as by [`Layouts::adopt_at`]): the
    /// parts of it that crossings remember ([`crossing_block`]): `v` itself
    /// when it is one, else, through a record kept in place or an optional
    /// value, each of its fields or its value. A part that does not have
    /// its type is left out (the run makes it, and fails, as it would).
    pub(crate) fn adopt_parts(&self, t: TypeId, v: &Value, out: &mut Made) {
        let kind = &self.get(t).kind;
        match (kind, v) {
            (
                Kind::List { .. }
                | Kind::Table { .. }
                | Kind::Record { boxed: true, .. }
                | Kind::Variant(_),
                _,
            ) if value_addr(v).is_some() && self.get(t).size == 8 => {
                let mut word = 0u64;
                let dst = (&raw mut word).cast::<u8>();
                // SAFETY: a zeroed word, the room of a value of `t`; what is
                // there is dropped unless its block is kept.
                unsafe {
                    match self.adopt_in(t, v, dst, None) {
                        Ok(()) => match crossing_block(kind, dst) {
                            Some(b) => out.parts.push((v.clone(), t, b)),
                            None => self.drop_value(t, dst),
                        },
                        Err(_) => self.drop_value(t, dst),
                    }
                }
            }
            (Kind::Optional { inner, .. }, v) if !matches!(v, Value::Missing) => {
                self.adopt_parts(*inner, v, out);
            }
            (Kind::Record { body, boxed: false }, Value::Record(r)) => {
                for (n, x) in r.iter() {
                    if let Some(f) = body.field(n.as_str()) {
                        self.adopt_parts(f.ty, x, out);
                    }
                }
            }
            _ => {}
        }
    }

    unsafe fn adopt_new(
        &self,
        t: TypeId,
        v: &Value,
        dst: *mut u8,
        mut cx: Option<&mut Crossings>,
    ) -> Result<(), String> {
        // SAFETY: as the caller promises.
        unsafe {
            match (&self.get(t).kind, v) {
                (Kind::Integer, Value::Int(n)) => (dst as *mut i64).write(*n),
                (Kind::Number, Value::Int(n)) => {
                    *dst = super::layout::NUMBER_WHOLE;
                    (dst.add(8) as *mut i64).write(*n);
                }
                (Kind::Number, Value::Num(n)) => {
                    *dst = super::layout::NUMBER_FRACTION;
                    (dst.add(8) as *mut f64).write(*n);
                }
                (Kind::YesNo, Value::Bool(b)) => *dst = u8::from(*b),
                (Kind::Text, Value::Text(s)) => ptr::write(dst as *mut Text, s.clone()),
                (Kind::Bytes, Value::Bytes(b)) => ptr::write(dst as *mut Bytes, b.clone()),
                (Kind::Unit, Value::Missing) => {}
                (Kind::Dyn, v) => ptr::write(dst as *mut Value, v.clone()),
                (Kind::Choice { options }, Value::Choice(s)) => {
                    let w = match options.iter().position(|o| o == s) {
                        Some(n) => option_word(n),
                        None => boxed(Box::new(Boxed {
                            count: AtomicIsize::new(1),
                            data: s.clone(),
                        })) as *mut u8,
                    };
                    wr_ptr(dst, w);
                }
                (Kind::List { item }, Value::List(items)) => {
                    if items.is_empty() {
                        wr_ptr(dst, empty_list());
                        return Ok(());
                    }
                    let size = self.get(*item).size;
                    let b = alloc_block(LIST_ITEMS + items.len() * size);
                    (b.add(LIST_LEN) as *mut u64).write(items.len() as u64);
                    (b.add(LIST_CAP) as *mut u64).write(items.len() as u64);
                    wr_ptr(dst, b);
                    for (i, x) in items.iter().enumerate() {
                        self.adopt_in(*item, x, b.add(LIST_ITEMS + i * size), cx.as_deref_mut())?;
                    }
                }
                (Kind::Table { item, keys }, Value::Table(entries)) => {
                    let size = self.get(*item).size;
                    let words = (entries.len() * size).div_ceil(8);
                    let ints = *keys == crate::types::Keys::Integer;
                    let table = boxed(Box::new(Boxed {
                        count: AtomicIsize::new(1),
                        data: TableData {
                            index: match ints {
                                true => TableIndex::with_capacity_ints(entries.len()),
                                false => TableIndex::with_capacity(entries.len()),
                            },
                            items: vec![0u64; words],
                        },
                    }));
                    wr_ptr(dst, table as *mut u8);
                    let items = (*table).data.items.as_mut_ptr() as *mut u8;
                    for (i, (k, x)) in entries.iter().enumerate() {
                        match ints {
                            true => {
                                // Keys read from JSON were checked to be
                                // integers ([`Schema::conform`]).
                                let Some(n) = Entries::parse_int_key(k.as_str()) else {
                                    return Err(format!("the key `{k}` is not an integer"));
                                };
                                (*table).data.index.find_or_insert(TKey::Int(n), i as u32);
                            }
                            false => (*table).data.index.insert_new(k.clone(), i as u32),
                        }
                        self.adopt_in(*item, x, items.add(i * size), cx.as_deref_mut())?;
                    }
                }
                (Kind::Optional { .. }, Value::Missing) => {
                    self.write_missing(t, dst);
                }
                (Kind::Optional { inner, niche }, v) => {
                    let at = match niche {
                        Niche::Flag { at, .. } => *at,
                        _ => 0,
                    };
                    self.adopt_in(*inner, v, dst.add(at), cx)?;
                }
                (Kind::Record { body, boxed }, Value::Record(r)) => {
                    let base = if *boxed {
                        let b = alloc_block(HEAD + body.size);
                        wr_ptr(dst, b);
                        b.add(HEAD)
                    } else {
                        dst
                    };
                    self.adopt_body(body, r.as_slice(), false, base, cx)?;
                }
                (Kind::Variant(var), Value::Record(r)) => {
                    let kind = match r.kind() {
                        Some(Value::Choice(k) | Value::Text(k)) => k,
                        _ => {
                            return Err(format!(
                                "expected a value of a choice with fields, got {}",
                                v.kind()
                            ));
                        }
                    };
                    let rest = r.iter().filter(|(n, _)| n.as_str() != "kind");
                    if var.in_place {
                        // In place: the option's word, then its body; an
                        // answer outside the list is the block of its text
                        // and the `extra` word.
                        match var.options.iter().position(|o| o.name == *kind) {
                            Some(k) => {
                                wr_ptr(dst, option_word(k));
                                self.adopt_body(&var.options[k].body, r.as_slice(), true, dst, cx)?;
                            }
                            None => {
                                let b = boxed(Box::new(Boxed {
                                    count: AtomicIsize::new(1),
                                    data: kind.clone(),
                                })) as *mut u8;
                                wr_ptr(dst, b);
                                let extra: Extra =
                                    rest.map(|(n, x)| (n.clone(), x.clone())).collect();
                                write_extra(dst.add(super::layout::VARIANT_EXTRA), extra);
                            }
                        }
                        return Ok(());
                    }
                    match var.options.iter().position(|o| o.name == *kind) {
                        Some(k) => {
                            let o = &var.options[k];
                            if let Some(fixed) = &o.fixed
                                && r.len() == 1
                            {
                                wr_ptr(dst, fixed.block());
                                return Ok(());
                            }
                            let b = alloc_block(HEAD + o.body.size);
                            wr_ptr(dst, b);
                            (b.add(HEAD) as *mut u64).write(k as u64);
                            self.adopt_body(&o.body, r.as_slice(), true, b.add(HEAD), cx)?;
                        }
                        None => {
                            let b = alloc_block(HEAD + OUTSIDE_SIZE);
                            wr_ptr(dst, b);
                            let base = b.add(HEAD);
                            (base as *mut u64).write(OUTSIDE);
                            ptr::write(base.add(OUTSIDE_TEXT) as *mut Text, kind.clone());
                            let extra: Extra = rest.map(|(n, x)| (n.clone(), x.clone())).collect();
                            write_extra(base.add(OUTSIDE_EXTRA), extra);
                        }
                    }
                }
                (_, v) => return Err(format!("expected {}, got {}", self.expected(t), v.kind())),
            }
        }
        Ok(())
    }

    /// The fields `fields` (in the order of their names) as the body
    /// `body` at `base` (zeroed): the declared ones in place, `missing` for
    /// an optional field left out (with its bit set), the others as extra
    /// fields; with `skip_kind`, the field `kind` left out (the option of a
    /// choice with fields, made already). The fields of the body are walked
    /// in the order of their names ([`Body::by_name`]) beside the record's,
    /// so each is found without a lookup; an integer, yes/no or text is
    /// written from the field alone ([`Field::direct`]; spec/typed.md §6.42).
    ///
    /// [`Body::by_name`]: super::layout::Body::by_name
    /// [`Field::direct`]: super::layout::Field::direct
    unsafe fn adopt_body(
        &self,
        body: &super::layout::Body,
        fields: &[(Name, Value)],
        skip_kind: bool,
        base: *mut u8,
        mut cx: Option<&mut Crossings>,
    ) -> Result<(), String> {
        let mut extra: Extra = vec![];
        // The first field (in declaration order) neither given nor
        // optional: an error once the given ones are made, as any of them
        // may fail first.
        let mut missing = usize::MAX;
        let by_name = &body.by_name;
        let mut k = 0;
        let absent = |i: u32, missing: &mut usize| {
            let f = &body.fields[i as usize];
            match f.bit {
                // SAFETY: the field's room in the body, and the body's bits.
                Some(b) => unsafe {
                    self.write_missing(f.ty, base.add(f.offset));
                    set_bit(base.add(body.absent), b);
                },
                None => *missing = (*missing).min(i as usize),
            }
        };
        for (n, x) in fields {
            if skip_kind && n.as_str() == "kind" {
                continue;
            }
            // The declared fields named before `n` are left out.
            let mut found = None;
            while let Some(&i) = by_name.get(k) {
                let f = &body.fields[i as usize];
                if Name::ptr_eq(&f.name, n) || f.name.as_str() == n.as_str() {
                    k += 1;
                    found = Some(f);
                    break;
                }
                if f.name.as_str() > n.as_str() {
                    break;
                }
                absent(i, &mut missing);
                k += 1;
            }
            let Some(f) = found else {
                // A closed record type has no room for it: the value is
                // not one the typed program can hold (spec/typed.md §6.35).
                if body.extra.is_none() {
                    return Err(CLOSED.to_string());
                }
                extra.push((n.clone(), x.clone()));
                continue;
            };
            // SAFETY: the field's room in the body, zeroed.
            unsafe {
                let at = base.add(f.offset);
                match (f.direct, x) {
                    (Direct::Integer, Value::Int(v)) => (at as *mut i64).write(*v),
                    (Direct::YesNo, Value::Bool(b)) => *at = u8::from(*b),
                    (Direct::Text, Value::Text(t)) => ptr::write(at as *mut Text, t.clone()),
                    _ => self
                        .adopt_in(f.ty, x, at, cx.as_deref_mut())
                        .map_err(|e| format!("{}: {e}", f.name))?,
                }
            }
        }
        for &i in &by_name[k..] {
            absent(i, &mut missing);
        }
        if let Some(f) = body.fields.get(missing) {
            return Err(format!("missing `{}`", f.name));
        }
        if let Some(x) = body.extra {
            // SAFETY: the body's `extra` word.
            unsafe { write_extra(base.add(x), extra) };
        }
        Ok(())
    }

    /// Gives field `name` of items of the list of type `t` at `p`, which
    /// `FromDyn` just made (each of its blocks held once): for each `(i,
    /// ty, v)`, item `i` (a record whose field `name` is optional and was
    /// left out) gets a copy of `v`, a value of type `ty` that the field
    /// holds. Whether every item fits; when one does not, nothing is
    /// changed.
    ///
    /// # Safety
    ///
    /// `p` holds a value of `t`; each `v` holds a value of its `ty`, made
    /// with these layouts.
    pub(crate) unsafe fn give_fields(
        &self,
        t: TypeId,
        p: *mut u8,
        name: &str,
        items: &[(usize, TypeId, *const u8)],
    ) -> bool {
        let Kind::List { item } = &self.get(t).kind else {
            return false;
        };
        let Kind::Record { body, boxed } = &self.get(*item).kind else {
            return false;
        };
        let Some(f) = body.field(name) else {
            return false;
        };
        let (Kind::Optional { inner, niche }, Some(bitn)) = (&self.get(f.ty).kind, f.bit) else {
            return false;
        };
        let isz = self.get(*item).size;
        // SAFETY: a list of `t` at `p`, made by `FromDyn`.
        unsafe {
            let b = rd_ptr(p);
            if items.is_empty() {
                return true;
            }
            if b.is_null() || b == empty_list() || count::get(&*(b as *const AtomicIsize)) != 1 {
                return false;
            }
            let (len, _) = list_len_cap(b);
            let base = |i: usize| {
                let at = b.add(LIST_ITEMS + i * isz);
                if *boxed { rd_ptr(at).add(HEAD) } else { at }
            };
            let fits = items.iter().all(|&(i, ty, _)| {
                i < len
                    && ty == *inner
                    && (!*boxed
                        || count::get(
                            &*(rd_ptr(b.add(LIST_ITEMS + i * isz)) as *const AtomicIsize),
                        ) == 1)
                    && bit(base(i).add(body.absent), bitn)
                    && self.is_missing(f.ty, base(i).add(f.offset))
            });
            if !fits {
                return false;
            }
            for &(i, _, v) in items {
                let at = base(i).add(f.offset);
                match *niche {
                    Niche::Flag { flag, at: inside } => {
                        self.copy(*inner, v, at.add(inside));
                        *at.add(flag) = 0;
                    }
                    _ => self.copy(*inner, v, at),
                }
                *base(i).add(body.absent + bitn as usize / 8) &= !(1 << (bitn % 8));
            }
        }
        true
    }

    /// Takes the items of the list in field `name` of the record of type
    /// `t` at `p`, which the caller holds: each copied into memory of its
    /// own (one more count of what it holds), and, when the record's block
    /// is held once, the field left the empty list. The items' type and
    /// the copies; `None` when the field is not a list.
    ///
    /// # Safety
    ///
    /// `p` holds a value of `t`.
    pub(crate) unsafe fn take_list_field(
        &self,
        t: TypeId,
        p: *mut u8,
        name: &str,
    ) -> Option<(TypeId, Vec<Box<[u64]>>)> {
        let Kind::Record { body, boxed } = &self.get(t).kind else {
            return None;
        };
        let f = body.field(name)?;
        let Kind::List { item } = &self.get(f.ty).kind else {
            return None;
        };
        let isz = self.get(*item).size;
        // SAFETY: a record of `t` at `p`, its field a list of `item`.
        unsafe {
            let (base, once) = if *boxed {
                let b = rd_ptr(p);
                (b.add(HEAD), count::get(&*(b as *const AtomicIsize)) == 1)
            } else {
                (p, true)
            };
            let at = base.add(f.offset);
            let b = rd_ptr(at);
            let (len, _) = list_len_cap(b);
            let items = (0..len)
                .map(|i| {
                    let mut room = vec![0u64; isz.div_ceil(8).max(1)].into_boxed_slice();
                    self.copy(
                        *item,
                        b.add(LIST_ITEMS + i * isz),
                        room.as_mut_ptr() as *mut u8,
                    );
                    room
                })
                .collect();
            if once {
                self.drop_value(f.ty, at);
                wr_ptr(at, empty_list());
            }
            Some((*item, items))
        }
    }

    /// What a value of type `t` is, for the errors of `adopt`.
    fn expected(&self, t: TypeId) -> &'static str {
        match &self.get(t).kind {
            Kind::Integer => "an integer",
            Kind::Number => "a number",
            Kind::YesNo => "yes/no",
            Kind::Text => "text",
            Kind::Bytes => "bytes",
            Kind::Unit => "missing",
            Kind::Dyn => "a value",
            Kind::Choice { .. } => "an answer",
            Kind::List { .. } => "a list",
            Kind::Table { .. } => "a table",
            Kind::Optional { inner, .. } => self.expected(*inner),
            Kind::Record { .. } => "a record",
            Kind::Variant(_) => "a value of a choice with fields",
        }
    }

    // ----- compare -----

    /// Whether the values of type `t` at `a` and `b` are equal: as `is`
    /// compares them today (`Value`'s `==`: numbers by value, `62` and
    /// `62.0` equal; a field left out differs from one that is `missing`)
    /// or, with `strict`, whether they are the same value down to whole or
    /// not, the bits of numbers and how each field is there.
    ///
    /// # Safety
    ///
    /// `a` and `b` hold values of `t` ([module docs](self)).
    pub unsafe fn compare(&self, t: TypeId, a: *const u8, b: *const u8, strict: bool) -> bool {
        // SAFETY: as the caller promises.
        unsafe {
            match &self.get(t).kind {
                Kind::Integer => {
                    let (x, y) = ((a as *const i64).read(), (b as *const i64).read());
                    if strict { x == y } else { x as f64 == y as f64 }
                }
                Kind::Number => {
                    if strict {
                        *a == *b
                            && (a.add(8) as *const u64).read() == (b.add(8) as *const u64).read()
                    } else {
                        number(a) == number(b)
                    }
                }
                Kind::YesNo => *a == *b,
                // The kernel's comparison (spec/system.md §14.4), as native
                // code's.
                Kind::Text => {
                    (crate::runtime::kfns::kernel().text_eq)(a as *const Text, b as *const Text)
                        != 0
                }
                Kind::Bytes => *(a as *const Bytes) == *(b as *const Bytes),
                Kind::Unit => true,
                Kind::Dyn => {
                    let (x, y) = (&*(a as *const Value), &*(b as *const Value));
                    if strict { same_value(x, y) } else { x == y }
                }
                Kind::Choice { options } => {
                    self.choice_text(options, rd_ptr(a)).map(Text::as_str)
                        == self.choice_text(options, rd_ptr(b)).map(Text::as_str)
                }
                Kind::List { item } => {
                    let (x, y) = (rd_ptr(a), rd_ptr(b));
                    let ((n, _), (m, _)) = (list_len_cap(x), list_len_cap(y));
                    let size = self.get(*item).size;
                    n == m
                        && (0..n).all(|i| {
                            let at = LIST_ITEMS + i * size;
                            self.compare(*item, x.add(at), y.add(at), strict)
                        })
                }
                Kind::Table { item, .. } => {
                    let x = &(*(rd_ptr(a) as *const Boxed<TableData>)).data;
                    let y = &(*(rd_ptr(b) as *const Boxed<TableData>)).data;
                    let size = self.get(*item).size;
                    let (xi, yi) = (x.items.as_ptr() as *const u8, y.items.as_ptr() as *const u8);
                    let same = |i: u32, j: Option<u32>| match j {
                        Some(j) => self.compare(
                            *item,
                            xi.add(i as usize * size),
                            yi.add(j as usize * size),
                            strict,
                        ),
                        None => false,
                    };
                    x.index.len() == y.index.len()
                        && x.index
                            .iter()
                            .all(|(k, i)| same(i, y.index.get(TKey::Text(k))))
                        && x.index
                            .int_iter()
                            .all(|(k, i)| same(i, y.index.get(TKey::Int(k))))
                }
                Kind::Optional { inner, niche } => {
                    let (ma, mb) = (self.is_missing(t, a), self.is_missing(t, b));
                    if ma || mb {
                        return ma == mb;
                    }
                    let at = match niche {
                        Niche::Flag { at, .. } => *at,
                        _ => 0,
                    };
                    self.compare(*inner, a.add(at), b.add(at), strict)
                }
                Kind::Record { body, boxed } => {
                    let (x, y) = if *boxed {
                        let (x, y) = (rd_ptr(a), rd_ptr(b));
                        if strict && x == y {
                            return true;
                        }
                        (x.add(HEAD) as *const u8, y.add(HEAD) as *const u8)
                    } else {
                        (a, b)
                    };
                    self.compare_body(body, x, y, strict)
                }
                Kind::Variant(v) if v.in_place => {
                    let (o, p) = ((a as *const u64).read(), (b as *const u64).read());
                    match (o & 1, p & 1) {
                        (1, 1) => {
                            o == p
                                && self.compare_body(
                                    &v.options[(o >> 1) as usize].body,
                                    a,
                                    b,
                                    strict,
                                )
                        }
                        (0, 0) => {
                            // Answers outside the list: their texts, then
                            // their extra fields.
                            let x = &(*(rd_ptr(a) as *const Boxed<Text>)).data;
                            let y = &(*(rd_ptr(b) as *const Boxed<Text>)).data;
                            let at = super::layout::VARIANT_EXTRA;
                            x.as_str() == y.as_str() && compare_extra(a.add(at), b.add(at), strict)
                        }
                        _ => false,
                    }
                }
                Kind::Variant(v) => {
                    let (x, y) = (rd_ptr(a), rd_ptr(b));
                    if strict && x == y {
                        return true;
                    }
                    let (x, y) = (x.add(HEAD) as *const u8, y.add(HEAD) as *const u8);
                    let (o, p) = ((x as *const u64).read(), (y as *const u64).read());
                    if o != p {
                        return false;
                    }
                    if o == OUTSIDE {
                        (*(x.add(OUTSIDE_TEXT) as *const Text)).as_str()
                            == (*(y.add(OUTSIDE_TEXT) as *const Text)).as_str()
                            && compare_extra(x.add(OUTSIDE_EXTRA), y.add(OUTSIDE_EXTRA), strict)
                    } else {
                        self.compare_body(&v.options[o as usize].body, x, y, strict)
                    }
                }
            }
        }
    }

    unsafe fn compare_body(
        &self,
        body: &super::layout::Body,
        x: *const u8,
        y: *const u8,
        strict: bool,
    ) -> bool {
        // SAFETY: bodies of `body`'s layout at `x` and `y`.
        unsafe {
            body.fields.iter().all(|f| {
                if let Some(b) = f.bit {
                    let (ax, ay) = (bit(x.add(body.absent), b), bit(y.add(body.absent), b));
                    if ax || ay {
                        return ax == ay;
                    }
                }
                self.compare(f.ty, x.add(f.offset), y.add(f.offset), strict)
            }) && body
                .extra
                .is_none_or(|e| compare_extra(x.add(e), y.add(e), strict))
        }
    }
}

/// The value of a number, as today's `==` compares numbers.
unsafe fn number(p: *const u8) -> f64 {
    // SAFETY: a number at `p`.
    unsafe {
        match *p {
            super::layout::NUMBER_WHOLE => (p.add(8) as *const i64).read() as f64,
            _ => (p.add(8) as *const f64).read(),
        }
    }
}

unsafe fn list_len_cap(b: *const u8) -> (usize, usize) {
    // SAFETY: a list's block.
    unsafe {
        (
            (b.add(LIST_LEN) as *const u64).read() as usize,
            (b.add(LIST_CAP) as *const u64).read() as usize,
        )
    }
}

unsafe fn bit(bits: *const u8, b: u32) -> bool {
    // SAFETY: the bits of a body.
    unsafe { *bits.add(b as usize / 8) & (1 << (b % 8)) != 0 }
}

unsafe fn set_bit(bits: *mut u8, b: u32) {
    // SAFETY: the bits of a body.
    unsafe { *bits.add(b as usize / 8) |= 1 << (b % 8) }
}

/// What making a value typed ([`Layouts::adopt_in`]) fails with, at the
/// end of its message, when the value holds a field its record type does
/// not declare and the type is closed (spec/typed.md §6.35): no typed
/// value can be that value, so the run that was given it runs with
/// every value `dyn` instead ([`is_closed_error`]). Not a message anyone sees.
pub(crate) const CLOSED: &str = "a field a closed record type does not declare";

/// Whether `e`, an error of [`Layouts::adopt_in`], is [`CLOSED`].
pub(crate) fn is_closed_error(e: &str) -> bool {
    e.ends_with(CLOSED)
}

/// The extra fields at the `extra` word `p`.
unsafe fn extra<'a>(p: *const u8) -> &'a [(Name, Value)] {
    // SAFETY: an `extra` word: null, or a block of extra fields.
    unsafe {
        let b = rd_ptr(p);
        if b.is_null() {
            return &[];
        }
        &(*(b as *const Boxed<Extra>)).data
    }
}

unsafe fn extra_to_dyn(p: *const u8, out: &mut Vec<(Name, Value)>) {
    // SAFETY: an `extra` word.
    out.extend(unsafe { extra(p) }.iter().cloned());
}

/// Writes the extra fields `fields` at the `extra` word `p`.
unsafe fn write_extra(p: *mut u8, fields: Extra) {
    if fields.is_empty() {
        return;
    }
    let b = boxed(Box::new(Boxed {
        count: AtomicIsize::new(1),
        data: fields,
    }));
    // SAFETY: an `extra` word.
    unsafe { wr_ptr(p, b as *mut u8) }
}

unsafe fn compare_extra(x: *const u8, y: *const u8, strict: bool) -> bool {
    // SAFETY: `extra` words.
    let (x, y) = unsafe { (extra(x), extra(y)) };
    x.len() == y.len()
        && x.iter().zip(y).all(|((n, a), (m, b))| {
            n.as_str() == m.as_str() && if strict { same_value(a, b) } else { a == b }
        })
}

/// Whether `a` and `b` are the same value, not only equal: the same kinds
/// everywhere (`2` is not `2.0`, a text is not an answer), the same bits
/// of numbers, the same fields in the same order.
pub fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Text(x), Value::Text(y)) | (Value::Choice(x), Value::Choice(y)) => {
            x.as_str() == y.as_str()
        }
        (Value::Bytes(x), Value::Bytes(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Num(x), Value::Num(y)) => x.to_bits() == y.to_bits(),
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Missing, Value::Missing) => true,
        (Value::List(x), Value::List(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(a, b)| same_value(a, b))
        }
        (Value::Record(x), Value::Record(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|((n, a), (m, b))| n.as_str() == m.as_str() && same_value(a, b))
        }
        (Value::Table(x), Value::Table(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, a)| y.get(k.as_str()).is_some_and(|b| same_value(a, b)))
        }
        _ => false,
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) mod image;
pub(crate) mod prims;

/// Counts the blocks made and not yet freed on a thread, in debug builds
/// (tests, and `tests/engines.rs` with the typed engine): a block freed
/// twice, or counted after it was freed, panics before its memory is
/// touched; what is still made at the end of a run is a leak. Counting is
/// off until [`track::start`]; in release builds every function here does
/// nothing.
pub mod track {
    #[cfg(debug_assertions)]
    use std::cell::{Cell, RefCell};
    #[cfg(debug_assertions)]
    use std::collections::HashSet;

    #[cfg(debug_assertions)]
    thread_local! {
        static ON: Cell<bool> = const { Cell::new(false) };
        static LIVE: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
    }

    /// The immortal blocks of options without fields, of every thread
    /// (layouts are shared): live while their layouts are.
    #[cfg(debug_assertions)]
    static IMMORTAL: std::sync::Mutex<Option<HashSet<usize>>> = std::sync::Mutex::new(None);

    /// Notes that immortal block `b` is made (`made`) or freed.
    pub(super) fn immortal(b: *const u8, made: bool) {
        #[cfg(debug_assertions)]
        {
            let mut set = IMMORTAL.lock().unwrap_or_else(|e| e.into_inner());
            let set = set.get_or_insert_with(HashSet::new);
            if made {
                set.insert(b.addr());
            } else {
                set.remove(&b.addr());
            }
        }
        #[cfg(not(debug_assertions))]
        let _ = (b, made);
    }

    #[cfg(debug_assertions)]
    fn on() -> bool {
        ON.with(|o| o.get())
    }

    /// Whether blocks are counted on this thread.
    pub fn counting() -> bool {
        #[cfg(debug_assertions)]
        return on();
        #[cfg(not(debug_assertions))]
        false
    }

    /// Starts counting on this thread (the blocks made before are not
    /// known).
    pub fn start() {
        #[cfg(debug_assertions)]
        {
            LIVE.with(|l| l.borrow_mut().clear());
            ON.with(|o| o.set(true));
        }
    }

    pub fn stop() {
        #[cfg(debug_assertions)]
        {
            ON.with(|o| o.set(false));
            LIVE.with(|l| l.borrow_mut().clear());
        }
    }

    /// The blocks a thread counts as made and not freed.
    #[cfg(debug_assertions)]
    pub type Live = HashSet<usize>;
    #[cfg(not(debug_assertions))]
    pub type Live = ();

    /// What this thread counts, when it counts: for the threads of the
    /// branches of `together`, which count from there
    /// ([`track::start_with`]) and give back what they made and freed
    /// ([`track::take`], [`track::merge`]).
    pub fn snapshot() -> Option<Live> {
        #[cfg(debug_assertions)]
        return on().then(|| LIVE.with(|l| l.borrow().clone()));
        #[cfg(not(debug_assertions))]
        None
    }

    /// Starts counting on this thread with the blocks `live` (another
    /// thread's [`track::snapshot`]).
    pub fn start_with(live: Live) {
        #[cfg(debug_assertions)]
        {
            LIVE.with(|l| *l.borrow_mut() = live);
            ON.with(|o| o.set(true));
        }
        #[cfg(not(debug_assertions))]
        let _ = live;
    }

    /// Stops counting on this thread: the blocks it counts.
    pub fn take() -> Live {
        #[cfg(debug_assertions)]
        {
            ON.with(|o| o.set(false));
            LIVE.with(|l| std::mem::take(&mut *l.borrow_mut()))
        }
        #[cfg(not(debug_assertions))]
        ()
    }

    /// Counts on this thread what another made and freed, which started
    /// with `before` and ended with `after`.
    pub fn merge(before: &Live, after: &Live) {
        #[cfg(debug_assertions)]
        LIVE.with(|l| {
            let mut l = l.borrow_mut();
            for b in before.difference(after) {
                assert!(l.remove(b), "a block freed twice: {b:#x}");
            }
            for &b in after.difference(before) {
                assert!(l.insert(b), "a block made twice: {b:#x}");
            }
        });
        #[cfg(not(debug_assertions))]
        let _ = (before, after);
    }

    /// How many blocks are made and not freed.
    pub fn live() -> usize {
        #[cfg(debug_assertions)]
        return LIVE.with(|l| l.borrow().len());
        #[cfg(not(debug_assertions))]
        0
    }

    pub fn is_live(b: *const u8) -> bool {
        #[cfg(debug_assertions)]
        return !on()
            || LIVE.with(|l| l.borrow().contains(&b.addr()))
            || b == super::empty_list()
            || IMMORTAL
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|s| s.contains(&b.addr()));
        #[cfg(not(debug_assertions))]
        {
            let _ = b;
            true
        }
    }

    #[inline(always)]
    pub(super) fn made(b: *const u8) {
        #[cfg(debug_assertions)]
        if on() {
            LIVE.with(|l| assert!(l.borrow_mut().insert(b.addr()), "a block made twice"));
        }
        #[cfg(not(debug_assertions))]
        let _ = b;
    }

    #[inline(always)]
    pub(super) fn freed(b: *const u8) {
        #[cfg(debug_assertions)]
        if on() {
            LIVE.with(|l| {
                assert!(
                    l.borrow_mut().remove(&b.addr()),
                    "a block freed that is not live (freed twice?): {b:p}"
                )
            });
        }
        #[cfg(not(debug_assertions))]
        let _ = b;
    }

    /// Panics unless `b` is live: `what` is done to it.
    #[inline(always)]
    pub(super) fn used(b: *const u8, what: &str) {
        #[cfg(debug_assertions)]
        assert!(is_live(b), "{what} a block already freed: {b:p}");
        #[cfg(not(debug_assertions))]
        let _ = (b, what);
    }
}
