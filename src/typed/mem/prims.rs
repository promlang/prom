//! The operations a typed engine does on memory, over the layouts' tables
//! (spec/typed.md §4): copies and drops in place, blocks of records, lists
//! and tables made, read and changed. The typed virtual machine
//! (`runtime::tvm`) and the reference interpreter of TIR
//! (`runtime::tir::reference`, tests) use them; native code (T7) will do
//! the same at the same offsets.

#![allow(clippy::missing_safety_doc)]

use super::*;
use crate::typed::layout::Body;

impl Layouts {
    /// One more count of each pointer of the value of type `t` at `p`.
    pub(crate) unsafe fn dup_at(&self, t: TypeId, p: *mut u8) {
        // SAFETY: a value of `t` at `p`; its bytes stay where they are.
        unsafe { self.retain_ptrs(&self.get(t).pointers, p, p) }
    }

    /// Drops the `extra` word at `p`.
    pub(crate) unsafe fn drop_extra_at(&self, p: *mut u8) {
        // SAFETY: an `extra` word at `p`.
        unsafe { self.drop_ptrs(super::reuse::here(), &[Ptr::Extra(0)], p) }
    }

    /// Writes `missing` of type `t` (optional) at `p`.
    pub(crate) unsafe fn missing_at(&self, t: TypeId, p: *mut u8) {
        // SAFETY: room for a value of `t`.
        let ok = unsafe { self.write_missing(t, p) };
        assert!(ok, "`missing` of a type that is not optional");
    }

    pub(crate) unsafe fn is_missing_at(&self, t: TypeId, p: *const u8) -> bool {
        // SAFETY: a value of `t` at `p`.
        unsafe { self.is_missing(t, p) }
    }

    pub(crate) fn empty_list_block() -> *mut u8 {
        empty_list()
    }

    /// One more count of block `b` (not null).
    #[inline]
    pub(crate) unsafe fn retain_block(b: *mut u8) {
        // SAFETY: a live block.
        unsafe { retain(b) }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    /// The count of block `b`: above zero, held that many times by this
    /// thread; below zero, shared between threads; zero, immortal.
    pub(crate) unsafe fn count_of(b: *const u8) -> isize {
        track::used(b, "the count read of");
        // SAFETY: every block starts with its count.
        count::get(unsafe { &*(b as *const AtomicIsize) })
    }

    /// Whether block `b` is held once (by the caller), and so may be
    /// changed in place. Only a block of one thread is: a shared block held
    /// once is not changed in place, so that what a shared block holds is
    /// always shared too (marking stops at shared blocks).
    #[inline]
    pub(crate) unsafe fn held_once(b: *const u8) -> bool {
        track::used(b, "the count read of");
        // SAFETY: every block starts with its count.
        count::get(unsafe { &*(b as *const AtomicIsize) }) == 1
    }

    /// A new zeroed block of `size` bytes, the count included, counted once.
    pub(crate) unsafe fn new_block(size: usize) -> *mut u8 {
        // SAFETY: a block of the size asked.
        unsafe { alloc_block(size) }
    }

    /// Block `b` of `old` bytes, which nothing else holds, made `new`
    /// bytes long (moved if it must be): what it holds is kept, the bytes
    /// after are not zeroed.
    #[cfg(test)]
    pub(crate) unsafe fn grow_block(b: *mut u8, old: usize, new: usize) -> *mut u8 {
        // SAFETY: made by `new_block(old)`.
        unsafe { super::grow_block_raw(b, old, new) }
    }

    /// The block `b` of a list held once, of `len` items of `size` bytes
    /// and room for `cap`, grown to room for `want` items or more (`need`
    /// or more, at most `want`, when the block is large: see
    /// [`super::grow_list_raw`]): the block, moved if it must be (what it
    /// holds is kept, the bytes after are not zeroed), and its room.
    pub(crate) unsafe fn grow_list(
        b: *mut u8,
        len: usize,
        cap: usize,
        size: usize,
        need: usize,
        want: usize,
    ) -> (*mut u8, usize) {
        // SAFETY: made by `new_block(24 + cap * size)`.
        unsafe { super::grow_list_raw(b, len, cap, size, need, want) }
    }

    /// A new list block for items of `size` bytes, with room for `want`
    /// or more, no items, counted once: the block and its room.
    pub(crate) unsafe fn new_list(size: usize, want: usize) -> (*mut u8, usize) {
        // SAFETY: nothing asked of the caller.
        unsafe { super::new_list_raw(size, want) }
    }

    /// Frees block `b` of `size` bytes without dropping what it holds
    /// (it was moved elsewhere).
    #[cfg(test)]
    pub(crate) unsafe fn free_raw(b: *mut u8, size: usize) {
        // SAFETY: made by `new_block(size)`.
        unsafe { free_block_raw(b, size) }
    }

    /// One count less of block `b` of a value of type `t`, freed with its
    /// last.
    #[inline]
    pub(crate) unsafe fn release_block(&self, t: TypeId, b: *mut u8) {
        // SAFETY: a block of a value of `t`.
        unsafe {
            if !b.is_null() && release(b) {
                self.free_block(t, b);
            }
        }
    }

    /// One more count (`dup`) or one less of the one pointer `at` (at
    /// offset 0) of the value at `p`.
    #[cfg(prom_native)]
    pub(crate) unsafe fn count_ptr(&self, at: Ptr, p: *mut u8, dup: bool) {
        // SAFETY: such a pointer at `p`.
        unsafe {
            match dup {
                true => self.retain_ptrs(&[at], p, p),
                false => self.drop_ptrs(super::reuse::here(), &[at], p),
            }
        }
    }

    /// Frees block `b` of a value of type `t` whose last count was just
    /// given back (by native code, which counts blocks itself).
    #[cfg(prom_native)]
    pub(crate) unsafe fn free_released(&self, t: TypeId, b: *mut u8, arena: *mut u8) {
        // SAFETY: nothing holds the block any more; the arena is this
        // thread's (`Arena::here`), or none.
        unsafe { self.free_block_in(super::reuse::Here::from_raw(arena), t, b) }
    }

    /// A new zeroed block of `size` bytes, counted once, from the arena
    /// `arena` of this thread ([`super::Arena::here`]) or the allocator.
    #[cfg(prom_native)]
    pub(crate) unsafe fn new_block_in(size: usize, arena: *mut u8) -> *mut u8 {
        // SAFETY: a block of the size asked.
        unsafe { super::alloc_block_in(super::reuse::Here::from_raw(arena), size) }
    }

    pub(crate) unsafe fn list_len_cap(b: *const u8) -> (usize, usize) {
        track::used(b, "the length read of");
        // SAFETY: a list's block.
        unsafe { list_len_cap(b) }
    }

    pub(crate) unsafe fn set_list_len_cap(b: *mut u8, len: usize, cap: usize) {
        // SAFETY: a list's block.
        unsafe {
            (b.add(LIST_LEN) as *mut u64).write(len as u64);
            (b.add(LIST_CAP) as *mut u64).write(cap as u64);
        }
    }

    /// Copies a body from `src` to `dst`, one more count of each pointer.
    pub(crate) unsafe fn copy_body(&self, body: &Body, src: *const u8, dst: *mut u8) {
        // SAFETY: a body at `src`, room for one at `dst`.
        unsafe {
            ptr::copy_nonoverlapping(src, dst, body.size);
            self.retain_ptrs(&body.pointers, src, dst);
        }
    }

    /// The block of option `o` of choice with fields `t`, when it has no
    /// fields.
    pub(crate) fn option_block(&self, t: TypeId, o: usize) -> Option<*mut u8> {
        match &self.get(t).kind {
            Kind::Variant(v) => v.options[o].fixed.as_ref().map(|f| f.block()),
            _ => None,
        }
    }

    /// Sets or clears bit `b` of the bits at `bits`.
    pub(crate) unsafe fn put_bit(bits: *mut u8, b: u32, v: bool) {
        // SAFETY: the bits of a body.
        unsafe {
            if v {
                set_bit(bits, b)
            } else {
                *bits.add(b as usize / 8) &= !(1 << (b % 8))
            }
        }
    }

    // ----- tables -----

    pub(crate) fn table_new() -> *mut u8 {
        boxed(Box::new(Boxed {
            count: AtomicIsize::new(1),
            data: TableData {
                index: TableIndex::new(),
                items: vec![],
            },
        })) as *mut u8
    }

    unsafe fn table<'a>(b: *mut u8) -> &'a mut TableData {
        track::used(b, "a table read in");
        // SAFETY: a table's block.
        unsafe { &mut (*(b as *mut Boxed<TableData>)).data }
    }

    pub(crate) unsafe fn table_len(b: *mut u8) -> usize {
        // SAFETY: a table's block.
        unsafe { Self::table(b) }.index.len()
    }

    /// Where the value of `key` is in table `b` of items of type `item`.
    #[inline]
    pub(crate) unsafe fn table_item(&self, item: TypeId, b: *mut u8, key: TKey) -> Option<*mut u8> {
        let size = self.get(item).size;
        // SAFETY: a table's block.
        let t = unsafe { Self::table(b) };
        let i = t.index.get(key)?;
        // SAFETY: the item's room.
        Some(unsafe { (t.items.as_mut_ptr() as *mut u8).add(i as usize * size) })
    }

    /// `set b[key] to` the value at `val` (moved in), dropping the one it
    /// replaces.
    pub(crate) unsafe fn table_set(&self, item: TypeId, b: *mut u8, key: TKey, val: *const u8) {
        let size = self.get(item).size;
        // SAFETY: a table's block; the item's room.
        unsafe {
            let t = Self::table(b);
            // A new item goes after the room of every other (an item taken
            // out leaves its room unused).
            let next = match size {
                0 => 0,
                size => (t.items.len() * 8 / size) as u32,
            };
            // The key is looked up once (hashed once), new or not; a view
            // of a longer text is kept as a text of its own.
            let (i, old) = t.index.find_or_insert(key, next);
            if !old {
                let words = ((i as usize + 1) * size).div_ceil(8);
                if t.items.len() < words {
                    t.items.resize(words, 0);
                }
            }
            let at = (t.items.as_mut_ptr() as *mut u8).add(i as usize * size);
            if old {
                self.drop_value(item, at);
            }
            ptr::copy_nonoverlapping(val, at, size);
        }
    }

    /// The keys of table `b`.
    #[cfg(test)]
    pub(crate) unsafe fn table_keys(b: *mut u8) -> Vec<String> {
        // SAFETY: a table's block.
        unsafe { Self::table(b) }
            .index
            .keys()
            .map(|k| k.as_str().to_string())
            .collect()
    }

    /// The keys of table `b`, as texts.
    pub(crate) unsafe fn table_key_texts(b: *mut u8) -> Vec<Text> {
        // SAFETY: a table's block.
        unsafe { Self::table(b) }.index.keys().cloned().collect()
    }

    /// The keys of table `b` keyed by integers.
    pub(crate) unsafe fn table_key_ints(b: *mut u8) -> Vec<i64> {
        // SAFETY: a table's block.
        unsafe { Self::table(b) }
            .index
            .int_iter()
            .map(|(k, _)| k)
            .collect()
    }

    /// `remove key from b`.
    pub(crate) unsafe fn table_remove(&self, item: TypeId, b: *mut u8, key: TKey) {
        // SAFETY: a table's block.
        unsafe {
            if let Some(at) = self.table_item(item, b, key) {
                self.drop_value(item, at);
                Self::table(b).index.remove(key);
            }
        }
    }

    /// A copy of table `b`: a new block, one more count of each item.
    pub(crate) unsafe fn table_copy(&self, item: TypeId, b: *mut u8) -> *mut u8 {
        let il = self.get(item);
        // SAFETY: a table's block.
        let t = unsafe { Self::table(b) };
        let copy = boxed(Box::new(Boxed {
            count: AtomicIsize::new(1),
            data: TableData {
                index: t.index.clone(),
                items: t.items.clone(),
            },
        }));
        // SAFETY: the new block holds the same bytes.
        unsafe {
            let items = (*copy).data.items.as_mut_ptr() as *mut u8;
            for i in (*copy).data.index.values() {
                let p = items.add(i as usize * il.size);
                self.retain_ptrs(&il.pointers, p, p);
            }
        }
        copy as *mut u8
    }
}

impl Layouts {
    /// The answer a choice's word stands for (`None` for `missing`).
    pub(crate) unsafe fn choice_text_at<'a>(
        &self,
        options: &'a [Text],
        p: *const u8,
    ) -> Option<&'a Text> {
        // SAFETY: a choice's word at `p`; an answer outside the list lives
        // as long as the value.
        unsafe { self.choice_text(options, rd_ptr(p)) }
    }

    /// The text of the answer outside the list of a choice with fields kept
    /// in place at `p`: in the block its option word is the address of.
    ///
    /// # Safety
    ///
    /// `p` holds such an answer, which outlives what is given.
    pub(crate) unsafe fn outside_text_at<'a>(p: *const u8) -> &'a str {
        // SAFETY: as the caller promises.
        unsafe { (*(rd_ptr(p) as *const Boxed<Text>)).data.as_str() }
    }

    /// The value of the number at `p`, as `f64` (as today's `==` and `<`
    /// compare numbers).
    pub(crate) unsafe fn number_at(p: *const u8) -> f64 {
        // SAFETY: a number at `p`.
        unsafe { number(p) }
    }

    /// Whether bit `b` of the bits at `bits` is set.
    pub(crate) unsafe fn bit_at(bits: *const u8, b: u32) -> bool {
        // SAFETY: the bits of a body.
        unsafe { bit(bits, b) }
    }

    /// The extra fields at the `extra` word `p`.
    pub(crate) unsafe fn extra_pairs<'a>(p: *const u8) -> &'a [(Name, Value)] {
        // SAFETY: an `extra` word.
        unsafe { extra(p) }
    }

    /// Writes the extra fields `fields` (sorted by name) at the `extra`
    /// word `p`, which holds nothing.
    pub(crate) unsafe fn set_extra(p: *mut u8, fields: Vec<(Name, Value)>) {
        // SAFETY: an `extra` word.
        unsafe { write_extra(p, fields) }
    }
}
