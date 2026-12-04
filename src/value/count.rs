//! Signed counts (spec/typed.md §4.5): the count of a block of typed memory
//! and of the string of a long [`super::Text`].
//!
//! A count is a signed word at the start of its block:
//!
//! - **above zero**, the block is seen by one thread only: the count is
//!   changed with a plain load, add and store;
//! - **below zero**, the block is shared between threads (it was marked
//!   so, [`share`]): `-n` means `n` holders, and the count is changed
//!   atomically;
//! - **zero**, the block is immortal: its count is never changed and it is
//!   never freed by a count (the empty list, the blocks of options without
//!   fields, the long texts among the constants of typed IR).
//!
//! So the common case, a block of one thread, costs a load, a sign test, an
//! add and a store, as in Lean 4. A block becomes shared before a thread
//! other than the one that made it can see it, and stays shared.
//!
//! The plain store is a non-atomic write: two threads changing the count of
//! a block that is not shared is a data race, which ThreadSanitizer and Miri
//! report (rather than a count silently wrong).

use std::sync::atomic::{AtomicIsize, Ordering, fence};

/// The count of an immortal block.
pub const IMMORTAL: isize = 0;

/// One more holder of the block whose count is `c`.
///
/// # Safety
///
/// `c` is the count of a live block, which this thread may count: a block
/// it made, or one it was given, or one that is shared or immortal.
#[inline(always)]
pub unsafe fn retain(c: &AtomicIsize) {
    let n = c.load(Ordering::Relaxed);
    if n > 0 {
        // SAFETY: a count above zero is this thread's alone (the caller's
        // promise).
        unsafe { c.as_ptr().write(n + 1) };
    } else if n < 0 {
        c.fetch_sub(1, Ordering::Relaxed);
    }
}

/// `k` more holders of the block whose count is `c` ([`retain`] `k` times).
///
/// # Safety
///
/// As for [`retain`].
#[inline]
pub unsafe fn retain_n(c: &AtomicIsize, k: usize) {
    let k = k as isize;
    let n = c.load(Ordering::Relaxed);
    if n > 0 {
        // SAFETY: as in `retain`.
        unsafe { c.as_ptr().write(n + k) };
    } else if n < 0 {
        c.fetch_sub(k, Ordering::Relaxed);
    }
}

/// One less holder of the block whose count is `c`: whether it was the last
/// (the block must be freed).
///
/// # Safety
///
/// As [`retain`]; the caller holds one count of the block, which it gives
/// back.
#[inline(always)]
pub unsafe fn release(c: &AtomicIsize) -> bool {
    let n = c.load(Ordering::Relaxed);
    if n > 1 {
        // SAFETY: as in `retain`.
        unsafe { c.as_ptr().write(n - 1) };
        false
    } else if n == 1 {
        true
    } else if n < 0 {
        release_shared(c)
    } else {
        false
    }
}

#[cold]
fn release_shared(c: &AtomicIsize) -> bool {
    if c.fetch_add(1, Ordering::Release) == -1 {
        // What other threads wrote before they let the block go is seen
        // before it is freed.
        fence(Ordering::Acquire);
        return true;
    }
    false
}

/// Marks the block whose count is `c` shared between threads: whether it
/// was not shared before (and so what it holds must be marked too). An
/// immortal block is never changed, and needs no marking.
///
/// # Safety
///
/// As [`retain`]; no other thread sees the block yet unless it is shared.
#[inline]
pub unsafe fn share(c: &AtomicIsize) -> bool {
    let n = c.load(Ordering::Relaxed);
    if n > 0 {
        // SAFETY: as in `retain`.
        unsafe { c.as_ptr().write(-n) };
        true
    } else {
        false
    }
}

/// Whether the block whose count is `c` has exactly one holder, which may
/// change it in place: the caller. A shared block held once is seen by no
/// other thread either (the acquire orders what they wrote before they let
/// it go). For a block that holds no other counted block (a text's
/// string): a block of typed memory changed in place must be one thread's
/// (`count == 1`), so that what a shared block holds is always shared.
#[inline(always)]
pub fn held_once(c: &AtomicIsize) -> bool {
    match c.load(Ordering::Relaxed) {
        1 => true,
        -1 => {
            fence(Ordering::Acquire);
            true
        }
        _ => false,
    }
}

/// The count of the block, as it is.
#[inline(always)]
pub fn get(c: &AtomicIsize) -> isize {
    c.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_shared_and_immortal_counts() {
        let c = AtomicIsize::new(1);
        unsafe {
            retain(&c);
            assert_eq!(get(&c), 2);
            assert!(!held_once(&c));
            assert!(!release(&c));
            assert!(held_once(&c));
            retain(&c);
            assert!(share(&c));
            assert!(!share(&c));
            assert_eq!(get(&c), -2);
            retain(&c);
            assert_eq!(get(&c), -3);
            assert!(!release(&c));
            assert!(!release(&c));
            assert!(held_once(&c));
            assert!(release(&c));
        }
        let k = AtomicIsize::new(IMMORTAL);
        unsafe {
            retain(&k);
            assert!(!release(&k));
            assert!(!share(&k));
        }
        assert_eq!(get(&k), IMMORTAL);
        assert!(!held_once(&k));
    }

    #[test]
    fn shared_counts_across_threads() {
        let c = AtomicIsize::new(1);
        unsafe { assert!(share(&c)) };
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..1000 {
                        unsafe {
                            retain(&c);
                            assert!(!release(&c));
                        }
                    }
                });
            }
        });
        assert_eq!(get(&c), -1);
        assert!(unsafe { release(&c) });
    }
}
