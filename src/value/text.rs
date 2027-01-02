//! [`Text`], with the fixed layout generated code reads (spec/typed.md
//! §3.3).

use super::count;
use super::{Value, same_bytes};
use std::fmt;
use std::ops::Deref;
use std::sync::OnceLock;
use std::sync::atomic::AtomicIsize;

/// A piece of text.
///
/// A short text (at most [`INLINE`] bytes: a name, a keyword, a character,
/// a number written out) is kept in the value itself, so making, copying
/// and dropping it allocates nothing and touches no shared count. A longer
/// one is a view of a shared, immutable string: taking a part of it
/// (`part`, `split`, `lines`, `trim`) makes a new view of the same string
/// instead of copying it, and positions are counted in characters in
/// constant time: a view that is all ASCII counts characters as bytes, any
/// other string builds an index of its characters the first time a
/// position in it is needed. So a program that walks a text character by
/// character with `part(t, i, i)` takes time linear in the length of the
/// text, not quadratic.
///
/// A view keeps its whole string alive, like a slice does.
///
/// # Layout
///
/// The layout is fixed (`repr(C)`, 24 bytes on every target, aligned as a
/// pointer), so that
/// generated code can read a text without calling the runtime
/// (spec/typed.md §3.3):
///
/// | Bytes | Kept in the value ([`TEXT_DATA_AT`] word null) | A view of a shared string |
/// |---|---|---|
/// | 0 | the length in bytes, at most [`INLINE`] | `start`: the first byte of the view (`u32`, native order) |
/// | 1 | the length in characters | |
/// | 2..16 | the bytes, then zeros | `end`, `char_start`, `char_end` (`u32` each) |
/// | 16..24 | null | the address of the shared string |
///
/// So the word at [`TEXT_DATA_AT`] tells the two apart, and two texts kept
/// in the value are equal exactly when their first two words are. A text
/// never has `1` there: typed layouts use it for `missing`
/// (spec/typed.md §3.4).
#[repr(C)]
pub struct Text {
    head: [u8; 16],
    /// Null, or a counted string made by [`Text::view_of_new`] (`Box::into_raw`),
    /// of which this text holds one count.
    data: *const TextData,
    /// Where pointers are 32 bits (WebAssembly), the high half of the
    /// word at [`TEXT_DATA_AT`]: always zero, so that the word is the
    /// address whether it is read as a pointer or as a `u64` (typed code
    /// reads it as a word: `missing` is 1 there), and a text takes 24
    /// bytes, as its layout says, on every target (PROM-143).
    #[cfg(target_pointer_width = "32")]
    high: u32,
}

/// The longest text kept in the value itself, in bytes.
pub const INLINE: usize = 14;

/// Where the address of the shared string is, in a [`Text`].
pub const TEXT_DATA_AT: usize = 16;

/// Where the address of a shared string's first byte is, in the string
/// (what a [`Text`] that is a view holds at [`TEXT_DATA_AT`]): just after
/// its count.
pub const TEXT_BYTES_AT: usize = std::mem::size_of::<usize>();

/// Where the length in bytes of a shared string is, in the string: just
/// after the address of its first byte.
pub const TEXT_SIZE_AT: usize = 2 * std::mem::size_of::<usize>();

/// Where whether a shared string is all ASCII is, in the string (one
/// byte, 1 for yes): generated code writes over the bytes of one held once
/// only when it is, as then no index of its characters is kept
/// (`set <kind> at`, spec/typed.md §6.84).
pub const TEXT_ASCII_AT: usize = std::mem::offset_of!(TextData, ascii);

const _: () = assert!(std::mem::size_of::<Text>() == 24);
const _: () = assert!(std::mem::align_of::<Text>() <= 8);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(
    cfg!(target_endian = "little"),
    "the address is the low half of its word"
);
const _: () = assert!(std::mem::offset_of!(Text, data) == TEXT_DATA_AT);
const _: () = assert!(std::mem::offset_of!(TextData, bytes) == TEXT_BYTES_AT);
const _: () = assert!(std::mem::offset_of!(TextData, size) == TEXT_SIZE_AT);

// The shared string has a signed count (`value::count`, spec/typed.md
// §4.5): every string a text is made with is marked shared between threads
// (its count changed atomically) or immortal (a constant of typed IR, never
// counted), never one thread's only, so texts can go to any thread. It is
// never changed while another view sees it (`push_str` changes it only when
// this view is the only one).
unsafe impl Send for Text {}
unsafe impl Sync for Text {}

/// Copies `src` (at most [`INLINE`] bytes) to the start of `dst`, with
/// two copies of a fixed size that may overlap rather than a call of
/// `memcpy`.
#[inline(always)]
fn copy_short(dst: &mut [u8], src: &[u8]) {
    let n = src.len();
    debug_assert!(n <= INLINE && dst.len() >= INLINE);
    if n >= 8 {
        dst[..8].copy_from_slice(&src[..8]);
        dst[n - 8..n].copy_from_slice(&src[n - 8..]);
    } else if n >= 4 {
        dst[..4].copy_from_slice(&src[..4]);
        dst[n - 4..n].copy_from_slice(&src[n - 4..]);
    } else {
        for (d, s) in dst.iter_mut().zip(src) {
            *d = *s;
        }
    }
}

/// An offset in a text, as [`Text`] keeps it.
fn offset(n: usize) -> u32 {
    u32::try_from(n).expect("a text of 4 GiB or more")
}

/// A counted string: its count first ([`count`]), as for typed blocks.
#[repr(C)]
pub(super) struct TextData {
    count: AtomicIsize,
    /// The first byte of `s`, at [`TEXT_BYTES_AT`], so that generated
    /// code can read a character without calling the runtime (`part(t, i,
    /// i)` of an ASCII text). Set again whenever `s` changes.
    bytes: *const u8,
    /// The length of `s` in bytes, at [`TEXT_SIZE_AT`], so that generated
    /// code knows how far past a view it may read (several characters of
    /// an ASCII text at once). Set again whenever `s` changes.
    size: usize,
    /// The string, owned; empty for a string that is part of the binary
    /// ([`Text::in_binary`]), which `bytes` and `size` say alone. Read it
    /// with [`TextData::str`].
    pub(super) s: String,
    ascii: bool,
    /// For a string that is not all ASCII: the byte offset of each character,
    /// then the length of the string. Built on first use.
    index: OnceLock<Box<[usize]>>,
}

impl TextData {
    /// The whole string.
    #[inline]
    pub(super) fn str(&self) -> &str {
        // SAFETY: `bytes` and `size` are those of `s` (set again whenever
        // it changes), or of a string of the binary, never freed; UTF-8
        // either way.
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(self.bytes, self.size)) }
    }

    /// The byte offset of character number `c` (counted from 0).
    fn byte_of(&self, c: usize) -> usize {
        if self.ascii {
            return c;
        }
        self.index.get_or_init(|| char_starts(self.str()))[c]
    }

    /// How many characters the string has (for one that is not all ASCII:
    /// the last place of the index).
    fn byte_of_len(&self) -> usize {
        if self.ascii {
            return self.size;
        }
        self.byte_of(0);
        self.index.get().map_or(0, |i| i.len() - 1)
    }
}

/// The byte offset of each character of `s`, then its length: what
/// `char_indices` gives, found as the bytes that do not continue a
/// character, the room made once (the characters are counted first).
fn char_starts(s: &str) -> Box<[usize]> {
    let starts = |b: &u8| (*b as i8) >= -0x40;
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.iter().filter(|b| starts(b)).count() + 1);
    out.extend(
        bytes
            .iter()
            .enumerate()
            .filter(|(_, b)| starts(b))
            .map(|(i, _)| i),
    );
    out.push(bytes.len());
    out.into_boxed_slice()
}

/// Where the first byte `sep` of `bytes` is: looked for eight bytes at a
/// time (a line of a file is a few dozen bytes, too short for `memchr` to
/// set up its wider search), then byte by byte.
#[inline]
fn find_byte(bytes: &[u8], sep: u8) -> Option<usize> {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    let pattern = ONES * u64::from(sep);
    let (chunks, rest) = bytes.as_chunks::<8>();
    let mut at = 0;
    for c in chunks {
        let x = u64::from_le_bytes(*c) ^ pattern;
        // A byte of `x` that is zero sets its high bit here, and the first
        // one (the lowest) is exact: bytes below it borrow nothing.
        let zero = x.wrapping_sub(ONES) & !x & HIGHS;
        if zero != 0 {
            return Some(at + (zero.trailing_zeros() / 8) as usize);
        }
        at += 8;
    }
    rest.iter().position(|&b| b == sep).map(|k| at + k)
}

/// How many characters `s` has.
fn char_count(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.chars().count()
    }
}

/// The four `u32`s of a text's first 16 bytes (a view's ranges), in
/// native order.
#[inline(always)]
fn head_u32s(head: &[u8; 16]) -> [u32; 4] {
    // SAFETY: 16 bytes either way, every pattern a value of both.
    unsafe { std::mem::transmute::<[u8; 16], [u32; 4]>(*head) }
}

/// The two words of a text's first 16 bytes, in native order.
#[inline(always)]
fn head_u64s(head: &[u8; 16]) -> [u64; 2] {
    // SAFETY: as in `head_u32s`.
    unsafe { std::mem::transmute::<[u8; 16], [u64; 2]>(*head) }
}

/// A view of a shared string, as its parts.
struct View<'a> {
    data: &'a TextData,
    start: u32,
    end: u32,
    char_start: u32,
    char_end: u32,
}

impl Text {
    pub fn new(s: String) -> Text {
        if let Some(t) = Text::short(&s) {
            return t;
        }
        let ascii = s.is_ascii();
        let (end, char_end) = (s.len(), if ascii { s.len() } else { char_count(&s) });
        Text::view_of(
            Text::view_of_new(TextData {
                count: AtomicIsize::new(-1),
                bytes: s.as_ptr(),
                size: s.len(),
                s,
                ascii,
                index: OnceLock::new(),
            }),
            [0, offset(end), 0, offset(char_end)],
        )
    }

    /// The text with these two words: the only way one is made, so that
    /// the high half of the word of `data` is zero where pointers are 32
    /// bits.
    #[inline(always)]
    const fn raw(head: [u8; 16], data: *const TextData) -> Text {
        Text {
            head,
            data,
            #[cfg(target_pointer_width = "32")]
            high: 0,
        }
    }

    /// A view of `data`: bytes `range[0]..range[1]`, characters
    /// `range[2]..range[3]`.
    #[inline]
    fn view_of(data: *const TextData, range: [u32; 4]) -> Text {
        // SAFETY: 16 bytes either way; each `u32` in native order, as
        // `view` reads them.
        let head = unsafe { std::mem::transmute::<[u32; 4], [u8; 16]>(range) };
        Text::raw(head, data)
    }

    /// The parts of a view of a shared string; `None` for a text kept in
    /// the value.
    #[inline(always)]
    fn view(&self) -> Option<View<'_>> {
        if self.data.is_null() {
            return None;
        }
        // Read without a closure or slices: functions of their own where
        // the code is made small (the playground's WebAssembly).
        let [start, end, char_start, char_end] = head_u32s(&self.head);
        Some(View {
            // SAFETY: a non-null `data` comes from `view_of_new`, and this
            // text holds one count of it.
            data: unsafe { &*self.data },
            start,
            end,
            char_start,
            char_end,
        })
    }

    /// A new counted string, its count as `data` has it, held once.
    fn view_of_new(data: TextData) -> *const TextData {
        #[cfg(test)]
        live::made();
        Box::into_raw(Box::new(data))
    }

    /// Another count of the shared string of a view.
    #[inline]
    fn data_counted(&self) -> *const TextData {
        debug_assert!(!self.data.is_null());
        // SAFETY: as in `view`; the count taken is the caller's.
        unsafe { count::retain(&(*self.data).count) };
        self.data
    }

    /// A text that is never counted: `s` kept in the value, or a string
    /// that is immortal (its count zero, spec/typed.md §4.5). For the
    /// constants of typed IR, which every thread and runtime of a project
    /// share. Such a string is never freed (a value made from it may
    /// outlive the program that made it): each is made once per process,
    /// and kept in a table of them, so that making a program again (or
    /// another one with the same texts) takes no more memory.
    pub fn constant(s: &str) -> Text {
        if let Some(t) = Text::short(s) {
            return t;
        }
        static CONSTANTS: OnceLock<std::sync::Mutex<std::collections::HashMap<Box<str>, Text>>> =
            OnceLock::new();
        let mut kept = CONSTANTS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(t) = kept.get(s) {
            return t.clone();
        }
        let t = Text::from(s);
        // SAFETY: a new string, held once (by `t`), seen by no other thread.
        unsafe { (*t.data).count.as_ptr().write(count::IMMORTAL) };
        kept.insert(s.into(), t.clone());
        t
    }

    /// Texts of strings that are part of the binary (the constants of the
    /// program linked into prom, made once per process, spec/typed.md
    /// §6.53), in order: never counted nor freed, as [`Text::constant`]
    /// makes them, but not looked for among the others first, nor kept with
    /// them; their strings not copied, and the counted strings of the long
    /// ones made in one block, kept for the rest of the process.
    #[cfg_attr(not(prom_native), allow(dead_code))]
    pub(crate) fn in_binary(strs: &[&'static str]) -> Vec<Text> {
        let long = strs.iter().filter(|s| s.len() > INLINE).count();
        let mut data: Vec<TextData> = Vec::with_capacity(long);
        for s in strs.iter().filter(|s| s.len() > INLINE) {
            data.push(TextData {
                count: AtomicIsize::new(count::IMMORTAL),
                bytes: s.as_ptr(),
                size: s.len(),
                s: String::new(),
                ascii: s.is_ascii(),
                index: OnceLock::new(),
            });
        }
        // Never freed: values made from these texts may outlive anything.
        let data: &'static [TextData] = Box::leak(data.into_boxed_slice());
        let mut next = data.iter();
        strs.iter()
            .map(|s| match Text::short(s) {
                Some(t) => t,
                None => {
                    let d = next.next().expect("one for each long string");
                    let char_end = if d.ascii { s.len() } else { char_count(s) };
                    Text::view_of(d, [0, offset(s.len()), 0, offset(char_end)])
                }
            })
            .collect()
    }

    /// Whether the text is never counted: kept in the value, or a view of
    /// an immortal string ([`Text::constant`]).
    pub fn is_uncounted(&self) -> bool {
        // SAFETY: as in `view`.
        self.data.is_null() || count::get(unsafe { &(*self.data).count }) == count::IMMORTAL
    }

    /// Marks the string of the text shared between threads (spec/typed.md
    /// §4.5). Every string is so when it is made, so this changes nothing
    /// today; it is where a string of one thread would be marked.
    pub(crate) fn share(&self) {
        if !self.data.is_null() {
            // SAFETY: as in `view`.
            unsafe { count::share(&(*self.data).count) };
        }
    }

    /// `s` kept in the value itself, when it is short enough.
    #[inline]
    fn short(s: &str) -> Option<Text> {
        (s.len() <= INLINE).then(|| Text::inline(s, char_count(s)))
    }

    /// `s`, at most [`INLINE`] bytes and `chars` characters, kept in the
    /// value itself.
    #[inline]
    fn inline(s: &str, chars: usize) -> Text {
        let mut head = [0u8; 16];
        head[0] = s.len() as u8;
        head[1] = chars as u8;
        copy_short(&mut head[2..], s.as_bytes());
        Text::raw(head, std::ptr::null())
    }

    /// Character `k` (counted from 0) of a text all ASCII, as its byte:
    /// `None` when the text has a character that is not ASCII, or fewer
    /// than `k + 1` characters. Read without a call: from the value
    /// itself, or from the string a view shares.
    #[inline(always)]
    pub(crate) fn ascii_byte(&self, k: usize) -> Option<u8> {
        if self.data.is_null() {
            let (n, c) = (self.head[0] as usize, self.head[1] as usize);
            if n == c && k < n {
                // `k` < `n` <= `INLINE`: inside the head.
                return Some(self.head[(2 + k).min(15)]);
            }
            return None;
        }
        let [start, end, char_start, char_end] = head_u32s(&self.head);
        let n = end.wrapping_sub(start);
        if n == char_end.wrapping_sub(char_start) && k < n as usize {
            // SAFETY: this text holds a count of the string (see `view`);
            // `bytes` is its first byte, and `start + k` < `end` is inside
            // it.
            return Some(unsafe { *(*self.data).bytes.add(start as usize + k) });
        }
        None
    }

    /// The one ASCII character `b`, kept in the value itself (what
    /// `chars_range` gives for it).
    #[inline(always)]
    pub(crate) fn ascii_char(b: u8) -> Text {
        let mut head = [0u8; 16];
        head[0] = 1;
        head[1] = 1;
        head[2] = b;
        Text::raw(head, std::ptr::null())
    }

    /// Whether the text is a view of a shared, counted string (one longer
    /// than [`INLINE`] bytes), not kept in the value itself.
    pub fn is_shared(&self) -> bool {
        !self.data.is_null()
    }

    #[inline(always)]
    pub fn as_str(&self) -> &str {
        match self.view() {
            Some(v) => &v.data.str()[v.start as usize..v.end as usize],
            // SAFETY: the bytes were copied from a whole `str`
            // (`Text::inline`), so they are valid UTF-8; at most `INLINE`
            // of them, after the two bytes of lengths (read without a
            // slice of the array: a call of its own where the code is made
            // small).
            None => unsafe {
                let n = (self.head[0] as usize).min(INLINE);
                std::str::from_utf8_unchecked(std::slice::from_raw_parts(
                    self.head.as_ptr().add(2),
                    n,
                ))
            },
        }
    }

    /// Whether the text is `s`: the lengths first, then the bytes.
    #[inline]
    pub fn is(&self, s: &str) -> bool {
        same_bytes(self.as_bytes(), s.as_bytes())
    }

    /// Whether the two texts are the same. Two texts kept in the value
    /// itself are compared whole, in two words: the bytes past the length
    /// of such a text are always zero.
    #[inline(always)]
    pub(crate) fn same(&self, other: &Text) -> bool {
        if self.data.is_null() && other.data.is_null() {
            let (a, b) = (head_u64s(&self.head), head_u64s(&other.head));
            return a[0] == b[0] && a[1] == b[1];
        }
        same_bytes(self.as_bytes(), other.as_bytes())
    }

    /// A text kept in the value itself, as two words: equal texts kept so
    /// have equal words (see [`Text::same`]). `None` for a longer text.
    #[cfg(any(prom_native, test))]
    #[inline(always)]
    pub(crate) fn words(&self) -> Option<[u64; 2]> {
        if !self.data.is_null() {
            return None;
        }
        Some(head_u64s(&self.head))
    }

    /// Whether the text is kept in the value itself (dropping it frees
    /// nothing).
    #[inline(always)]
    pub(crate) fn is_inline(&self) -> bool {
        self.data.is_null()
    }

    /// The two words of the text as it is kept in the value itself, for a
    /// text of at most [`INLINE`] bytes (`None` for a longer one), whether
    /// it is kept so or is a view: two such texts are the same exactly
    /// when their words are.
    #[inline]
    pub(crate) fn short_words(&self) -> Option<[u64; 2]> {
        if self.data.is_null() {
            return Some(head_u64s(&self.head));
        }
        let s = self.as_str();
        if s.len() > INLINE {
            return None;
        }
        Some(head_u64s(&Text::inline(s, self.char_len()).head))
    }

    /// How many characters the text has.
    #[inline(always)]
    pub fn char_len(&self) -> usize {
        match self.view() {
            Some(v) => (v.char_end - v.char_start) as usize,
            None => self.head[1] as usize,
        }
    }

    /// Whether every character of the text is ASCII (one byte each).
    #[inline]
    fn ascii(&self) -> bool {
        self.len() == self.char_len()
    }

    /// Characters `from..to`, counted from 0 with `to` excluded, clamped to
    /// the text. Shares the string, or copies a short part.
    #[inline]
    pub fn chars_range(&self, from: usize, to: usize) -> Text {
        // A view of a longer string, all ASCII (a character is a byte),
        // and a short part of it, the commonest case: the part is copied
        // straight from the bytes.
        if let Some(v) = self.view()
            && v.end - v.start == v.char_end - v.char_start
        {
            let to = to.min((v.char_end - v.char_start) as usize);
            let from = from.min(to);
            if to - from <= INLINE {
                let (b, e) = (v.start as usize + from, v.start as usize + to);
                let bytes = &v.data.str().as_bytes()[b..e];
                // SAFETY: ASCII bytes are a whole UTF-8 string.
                return Text::inline(unsafe { std::str::from_utf8_unchecked(bytes) }, to - from);
            }
        }
        // A text kept in place, all ASCII: the part is its bytes.
        if self.data.is_null() && self.head[0] == self.head[1] {
            let to = to.min(self.head[0] as usize);
            let from = from.min(to);
            let mut head = [0u8; 16];
            head[0] = (to - from) as u8;
            head[1] = (to - from) as u8;
            head[2..2 + to - from].copy_from_slice(&self.head[2 + from..2 + to]);
            return Text::raw(head, std::ptr::null());
        }
        self.chars_range_any(from, to)
    }

    fn chars_range_any(&self, from: usize, to: usize) -> Text {
        let to = to.min(self.char_len());
        let from = from.min(to);
        let Some(v) = self.view() else {
            let s = self.as_str();
            if self.ascii() {
                return Text::inline(&s[from..to], to - from);
            }
            let mut at = s.char_indices().map(|(i, _)| i).chain([s.len()]);
            let b = at.nth(from).unwrap_or(s.len());
            let e = if to == from {
                b
            } else {
                at.nth(to - from - 1).unwrap_or(s.len())
            };
            return Text::inline(&s[b..e], to - from);
        };
        let (cs, ce) = (v.char_start as usize + from, v.char_start as usize + to);
        let (b, e) = if self.ascii() {
            // A view that is all ASCII: a character is a byte.
            (v.start as usize + from, v.start as usize + to)
        } else {
            (v.data.byte_of(cs), v.data.byte_of(ce))
        };
        if e - b <= INLINE {
            return Text::inline(&v.data.str()[b..e], ce - cs);
        }
        Text::view_of(
            self.data_counted(),
            [offset(b), offset(e), offset(cs), offset(ce)],
        )
    }

    /// The pieces of the text between the bytes `sep` (an ASCII
    /// character): what `self.pieces(self.split(sep as char))` gives, or,
    /// with `lines`, what `self.pieces(self.lines())` gives (`sep` is then
    /// `\n`: a `\r` before it is left out, and there is no last, empty
    /// line). One pass over the bytes, the characters counted as it goes.
    pub fn split_byte(&self, sep: u8, lines: bool) -> Vec<Text> {
        let mut out = Vec::with_capacity(self.split_byte_bound(sep));
        self.split_byte_each(sep, lines, |t| out.push(t));
        out
    }

    /// At most how many pieces [`Text::split_byte`] gives: one more than
    /// the separators.
    pub fn split_byte_bound(&self, sep: u8) -> usize {
        self.as_str().bytes().filter(|&b| b == sep).count() + 1
    }

    /// [`Text::split_byte`], each piece given to `each` in order (at most
    /// [`Text::split_byte_bound`] of them), so that they can be written
    /// where they go.
    pub fn split_byte_each(&self, sep: u8, lines: bool, mut each: impl FnMut(Text)) {
        debug_assert!(sep.is_ascii());
        let s = self.as_str();
        let bytes = s.as_bytes();
        let ascii = self.ascii();
        let view = self.view();
        // How many characters `bytes[from..to]` has.
        let chars = |from: usize, to: usize| {
            let b = &bytes[from..to];
            // Most pieces of a text that is not all ASCII are.
            if ascii || b.is_ascii() {
                b.len()
            } else {
                b.iter().filter(|&&b| (b as i8) >= -0x40).count()
            }
        };
        // The views made, each holding a count of the string, taken at
        // once at the end (nothing can drop one before).
        let mut views = 0;
        // The byte, and the character, the next piece starts at.
        let (mut at, mut c) = (0usize, 0usize);
        loop {
            let found = find_byte(&bytes[at..], sep);
            if lines && found.is_none() && at == bytes.len() {
                break;
            }
            let end = found.map_or(bytes.len(), |k| at + k);
            let mut to = end;
            if lines && found.is_some() && to > at && bytes[to - 1] == b'\r' {
                to -= 1;
            }
            let n = chars(at, to);
            each(match &view {
                // A long piece that is not all ASCII is a string of its
                // own: a place in it is then found with an index of its
                // own characters, not of the whole text's (most lines of
                // a file are ASCII, and a lexer reads only the others').
                Some(_) if to - at > INLINE && n != to - at => Text::new(s[at..to].to_string()),
                Some(v) if to - at > INLINE => {
                    views += 1;
                    Text::view_of(
                        self.data,
                        [
                            v.start + offset(at),
                            v.start + offset(to),
                            v.char_start + offset(c),
                            v.char_start + offset(c + n),
                        ],
                    )
                }
                _ => Text::inline(&s[at..to], n),
            });
            let Some(_) = found else {
                break;
            };
            // The piece, a `\r` left out, and the separator.
            c += n + (end - to) + 1;
            at = end + 1;
        }
        if views > 0 {
            // SAFETY: as in `view`; the counts taken are the views'.
            unsafe { count::retain_n(&(*self.data).count, views) };
        }
    }

    /// Views of `pieces`, which must be slices of `self.as_str()` that do not
    /// overlap, in order (as `split` or `lines` give them). The characters
    /// before each piece are counted once, so the whole call takes time
    /// linear in the length of the text.
    pub fn pieces<'a>(
        &'a self,
        pieces: impl IntoIterator<Item = &'a str> + 'a,
    ) -> impl Iterator<Item = Text> + 'a {
        let whole = self.as_str();
        let base = whole.as_ptr() as usize;
        let ascii = self.ascii();
        let count = move |from: usize, to: usize| {
            if ascii {
                to - from
            } else {
                char_count(&whole[from..to])
            }
        };
        // The byte and character offsets in `whole` reached so far.
        let (mut byte, mut chars) = (0, 0);
        pieces.into_iter().map(move |p| {
            let start = p.as_ptr() as usize - base;
            let end = start + p.len();
            assert!(byte <= start && end <= whole.len(), "not a piece in order");
            chars += count(byte, start);
            let char_start = chars;
            chars += count(start, end);
            byte = end;
            match self.view() {
                Some(v) if p.len() > INLINE => Text::view_of(
                    self.data_counted(),
                    [
                        v.start + offset(start),
                        v.start + offset(end),
                        v.char_start + offset(char_start),
                        v.char_start + offset(chars),
                    ],
                ),
                _ => Text::inline(p, chars - char_start),
            }
        })
    }

    /// Each character, in order, as a text (kept in the value itself).
    pub fn characters(&self) -> Vec<Value> {
        let s = self.as_str();
        let mut out = Vec::with_capacity(self.char_len());
        if self.ascii() {
            out.extend(s.bytes().map(|b| {
                let mut head = [0u8; 16];
                head[0] = 1;
                head[1] = 1;
                head[2] = b;
                Value::Text(Text::raw(head, std::ptr::null()))
            }));
        } else {
            out.extend(
                s.char_indices()
                    .map(|(i, c)| Value::Text(Text::inline(&s[i..i + c.len_utf8()], 1))),
            );
        }
        out
    }

    /// A whole number written in decimal, as `Display` writes it: at most
    /// 20 characters, kept in the value when they are 14 or fewer (every
    /// number of up to 14 digits, or 13 and a sign).
    pub fn of_int(n: i64) -> Text {
        let mut buf = [0u8; 20];
        let mut at = buf.len();
        let mut m = n.unsigned_abs();
        loop {
            at -= 1;
            buf[at] = b'0' + (m % 10) as u8;
            m /= 10;
            if m == 0 {
                break;
            }
        }
        if n < 0 {
            at -= 1;
            buf[at] = b'-';
        }
        let digits = &buf[at..];
        if digits.len() <= INLINE {
            let mut head = [0u8; 16];
            head[0] = digits.len() as u8;
            head[1] = digits.len() as u8;
            head[2..2 + digits.len()].copy_from_slice(digits);
            return Text::raw(head, std::ptr::null());
        }
        Text::from(std::str::from_utf8(digits).expect("digits"))
    }

    /// The text on its own: a view of a part of a longer string is copied,
    /// so that keeping it (a key of a table) does not keep the whole string.
    pub fn compact(self) -> Text {
        match self.view() {
            Some(v) if v.start != 0 || v.end as usize != v.data.size => Text::from(self.as_str()),
            _ => self,
        }
    }

    /// Appends `more`: in place when this view is the only one of its string
    /// and covers all of it, or when the whole is still short; otherwise
    /// into a new string.
    pub fn push_str(&mut self, more: &str) {
        if more.is_empty() {
            return;
        }
        match self.view() {
            Some(v) if v.start == 0 && v.end as usize == v.data.size => {
                let char_end = v.char_end as usize;
                // SAFETY: `data` holds one count of the string (see `view`);
                // held once, no other view sees it, and it may be changed.
                if count::held_once(unsafe { &(*self.data).count }) {
                    let data = unsafe { &mut *(self.data as *mut TextData) };
                    data.s.push_str(more);
                    data.bytes = data.s.as_ptr();
                    data.size = data.s.len();
                    data.ascii &= more.is_ascii();
                    data.index = OnceLock::new();
                    let end = offset(data.s.len());
                    let char_end = offset(char_end + char_count(more));
                    self.head[4..8].copy_from_slice(&end.to_ne_bytes());
                    self.head[12..16].copy_from_slice(&char_end.to_ne_bytes());
                    return;
                }
            }
            None if self.head[0] as usize + more.len() <= INLINE => {
                let at = 2 + self.head[0] as usize;
                self.head[at..at + more.len()].copy_from_slice(more.as_bytes());
                self.head[0] += more.len() as u8;
                self.head[1] += char_count(more) as u8;
                return;
            }
            _ => {}
        }
        // Room to grow: a text that is appended to once is often appended
        // to again (`a + b + c`, `set x to x + more`).
        let len = self.len() + more.len();
        let mut s = String::with_capacity(len.max(2 * self.len()).max(32));
        s.push_str(self);
        s.push_str(more);
        *self = Text::new(s);
    }

    /// `self + more`, `self` handed over: appended in place when this view
    /// is the only one of its string ([`Text::push_str`]). When `more` is
    /// a view of that same string, its bytes are copied first (the string
    /// may move as it grows).
    pub fn concat_taken(mut self, more: &Text) -> Text {
        if !self.data.is_null() && std::ptr::eq(self.data, more.data) {
            let more = more.as_str().to_owned();
            self.push_str(&more);
        } else {
            self.push_str(more.as_str());
        }
        self
    }

    /// For tests: whether the text is a view of a shared string, and the
    /// length of that whole string.
    #[cfg(test)]
    pub(super) fn shared_len(&self) -> Option<usize> {
        self.view().map(|v| v.data.size)
    }

    /// For typed images (`crate::typed::image`): the address of the shared
    /// string this text is a view of, and that whole string; `None` for a
    /// text kept in the value.
    pub(crate) fn shared_whole(&self) -> Option<(usize, &str)> {
        self.view()
            .map(|v| ((v.data as *const TextData).addr(), v.data.str()))
    }
}

// ----- bytes (spec/system.md §5.5) -----
//
// `bytes` has the layout of a text, a character a byte: kept in the value
// when at most `INLINE` long (its two lengths equal), else a view whose
// character range is its byte range. A string made for bytes is marked
// `ascii` (a character is a byte), whatever its bytes are, so that
// nothing that counts characters in it ever looks for where they start;
// a view of a text's string (`t as bytes`) keeps that string's mark, and
// is read by its byte range alone. Bytes are never read as `str`: these
// functions, and `super::Bytes` around them, read them as `[u8]`.
impl Text {
    /// The bytes of the value, read without taking them for UTF-8.
    #[inline(always)]
    pub(super) fn raw_bytes(&self) -> &[u8] {
        match self.view() {
            // SAFETY: `bytes` and `size` are those of the string (see
            // `TextData::str`), and `start..end` is inside it.
            Some(v) => unsafe {
                std::slice::from_raw_parts(
                    v.data.bytes.add(v.start as usize),
                    (v.end - v.start) as usize,
                )
            },
            // SAFETY: at most `INLINE` bytes, after the two lengths.
            None => unsafe {
                std::slice::from_raw_parts(
                    self.head.as_ptr().add(2),
                    (self.head[0] as usize).min(INLINE),
                )
            },
        }
    }

    /// Bytes `b`, at most [`INLINE`], kept in the value.
    #[inline]
    fn bytes_inline(b: &[u8]) -> Text {
        debug_assert!(b.len() <= INLINE);
        let mut head = [0u8; 16];
        head[0] = b.len() as u8;
        head[1] = b.len() as u8;
        copy_short(&mut head[2..], b);
        Text::raw(head, std::ptr::null())
    }

    /// Bytes `b`, owned.
    pub(super) fn bytes_new(b: Vec<u8>) -> Text {
        if b.len() <= INLINE {
            return Text::bytes_inline(&b);
        }
        let n = offset(b.len());
        // SAFETY: never read as `str` (see above): the string only holds
        // the bytes, and `TextData::str` is never called on bytes.
        let s = unsafe { String::from_utf8_unchecked(b) };
        Text::view_of(
            Text::view_of_new(TextData {
                count: AtomicIsize::new(-1),
                bytes: s.as_ptr(),
                size: s.len(),
                s,
                ascii: true,
                index: OnceLock::new(),
            }),
            [0, n, 0, n],
        )
    }

    /// Bytes `b`, copied.
    pub(super) fn bytes_of(b: &[u8]) -> Text {
        if b.len() <= INLINE {
            return Text::bytes_inline(b);
        }
        Text::bytes_new(b.to_vec())
    }

    /// The UTF-8 of this text as bytes (`t as bytes`): the same string.
    pub(super) fn bytes_of_text(&self) -> Text {
        match self.view() {
            Some(v) => Text::view_of(self.data_counted(), [v.start, v.end, v.start, v.end]),
            None => {
                let mut head = self.head;
                head[1] = head[0];
                Text::raw(head, std::ptr::null())
            }
        }
    }

    /// These bytes as a text (`b as text`), or `None` when they are not
    /// UTF-8. The same string when the bytes are all ASCII and their
    /// string was made for bytes, or are the whole string of a text;
    /// else a copy.
    pub(super) fn text_of_bytes(&self) -> Option<Text> {
        let s = std::str::from_utf8(self.raw_bytes()).ok()?;
        let Some(v) = self.view() else {
            return Some(Text::inline(s, char_count(s)));
        };
        if v.data.ascii && s.is_ascii() {
            // A character is a byte, in the view and in its string alike.
            return Some(self.clone());
        }
        if !v.data.ascii && v.start == 0 && v.end as usize == v.data.size {
            let chars = offset(char_count(s));
            return Some(Text::view_of(self.data_counted(), [0, v.end, 0, chars]));
        }
        Some(Text::new(s.to_string()))
    }

    /// Bytes `from..to` (from 0, `to` excluded), clamped: shares the
    /// string, or copies a short part.
    pub(super) fn bytes_range(&self, from: usize, to: usize) -> Text {
        let b = self.raw_bytes();
        let to = to.min(b.len());
        let from = from.min(to);
        if to - from <= INLINE {
            return Text::bytes_inline(&b[from..to]);
        }
        let v = self.view().expect("longer than INLINE: a view");
        let (s, e) = (v.start + offset(from), v.start + offset(to));
        Text::view_of(self.data_counted(), [s, e, s, e])
    }

    /// Whether this view is the only one of its string and covers all of
    /// it: then the string may be changed in place.
    fn whole_and_held_once(&self) -> bool {
        match self.view() {
            // SAFETY: as in `view`.
            Some(v) => {
                v.start == 0
                    && v.end as usize == v.data.size
                    && count::held_once(unsafe { &(*self.data).count })
            }
            None => false,
        }
    }

    /// Appends the bytes `more`: in place when this view is the only one
    /// of its string and covers all of it, or when the whole is still
    /// short; otherwise into a new string, with room to grow.
    pub(super) fn bytes_push(&mut self, more: &[u8]) {
        if more.is_empty() {
            return;
        }
        if self.whole_and_held_once() {
            // SAFETY: held once (no other view sees the string), so it
            // may be changed; its bytes are never read as `str`.
            let data = unsafe { &mut *(self.data as *mut TextData) };
            unsafe { data.s.as_mut_vec().extend_from_slice(more) };
            data.bytes = data.s.as_ptr();
            data.size = data.s.len();
            data.index = OnceLock::new();
            let end = offset(data.s.len());
            self.head[4..8].copy_from_slice(&end.to_ne_bytes());
            self.head[12..16].copy_from_slice(&end.to_ne_bytes());
            return;
        }
        let have = self.raw_bytes();
        if self.data.is_null() && have.len() + more.len() <= INLINE {
            let at = 2 + have.len();
            self.head[at..at + more.len()].copy_from_slice(more);
            self.head[0] += more.len() as u8;
            self.head[1] = self.head[0];
            return;
        }
        let len = have.len() + more.len();
        let mut b = Vec::with_capacity(len.max(2 * have.len()).max(32));
        b.extend_from_slice(have);
        b.extend_from_slice(more);
        *self = Text::bytes_new(b);
    }

    /// Writes `b` over the bytes from `at` (from 0), which must be there:
    /// in place when this view is the only one of its string and covers
    /// all of it, or is kept in the value; otherwise into a new string.
    pub(super) fn bytes_write(&mut self, at: usize, b: &[u8]) {
        debug_assert!(at + b.len() <= self.raw_bytes().len());
        if self.data.is_null() {
            self.head[2 + at..2 + at + b.len()].copy_from_slice(b);
            return;
        }
        if self.whole_and_held_once() {
            // SAFETY: as in `bytes_push`.
            let data = unsafe { &mut *(self.data as *mut TextData) };
            unsafe { data.s.as_mut_vec()[at..at + b.len()].copy_from_slice(b) };
            if data.index.get().is_some() {
                data.index = OnceLock::new();
            }
            return;
        }
        let mut all = self.raw_bytes().to_vec();
        all[at..at + b.len()].copy_from_slice(b);
        *self = Text::bytes_new(all);
    }
}

/// A string that views of it, written into typed memory word by word,
/// share and never count: made by `crate::typed::image` when it loads an
/// image, and kept for the rest of the process once the image is sound
/// ([`KeptString::keep`]), or freed with the image when it is not.
///
/// Held as the pointer made from its box, never as the box: views of it
/// keep that pointer (its provenance), which moving a box would invalidate.
pub(crate) struct KeptString(std::ptr::NonNull<TextData>);

// SAFETY: the string is never changed but its index of characters, made
// once (`OnceLock`); the count is immortal.
unsafe impl Send for KeptString {}

impl KeptString {
    /// `s` as an immortal string (spec/typed.md §4.5).
    pub(crate) fn new(s: String) -> KeptString {
        let data = Box::new(TextData {
            count: AtomicIsize::new(count::IMMORTAL),
            ascii: s.is_ascii(),
            bytes: s.as_ptr(),
            size: s.len(),
            s,
            index: OnceLock::new(),
        });
        KeptString(std::ptr::NonNull::from(Box::leak(data)))
    }

    /// What a view of this string holds at [`TEXT_DATA_AT`], written as a
    /// pointer.
    pub(crate) fn data(&self) -> *const u8 {
        self.0.as_ptr() as *const u8
    }

    /// Whether `head`, the first 16 bytes of a text, is a view of this
    /// string as [`Text`] makes them: a range of whole characters in it,
    /// its first and last characters counted as they are.
    pub(crate) fn fits(&self, head: &[u8; 16]) -> bool {
        let at = |i: usize| {
            u32::from_ne_bytes(head[4 * i..4 * i + 4].try_into().expect("four bytes")) as usize
        };
        let (start, end, char_start, char_end) = (at(0), at(1), at(2), at(3));
        // SAFETY: made in `new`, freed only by `drop`.
        let d = unsafe { self.0.as_ref() };
        if start > end || end > d.size || char_start > char_end {
            return false;
        }
        if d.ascii {
            return char_start == start && char_end == end;
        }
        if !d.str().is_char_boundary(start) || !d.str().is_char_boundary(end) {
            return false;
        }
        // The index has an offset for each character, then the length.
        let chars = d.byte_of_len();
        char_end <= chars && d.byte_of(char_start) == start && d.byte_of(char_end) == end
    }

    /// Kept for the rest of the process: views of it are in typed memory
    /// that is never freed.
    pub(crate) fn keep(self) {
        static KEPT: std::sync::Mutex<Vec<KeptString>> = std::sync::Mutex::new(vec![]);
        KEPT.lock().unwrap_or_else(|e| e.into_inner()).push(self);
    }
}

impl Drop for KeptString {
    fn drop(&mut self) {
        // A string not kept: no view of it was handed out.
        // SAFETY: made by `Box::leak` in `new`, dropped once.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

/// Frees the shared string at `d` (what a [`Text`] holds at
/// [`TEXT_DATA_AT`]) whose last count was given back: for the kernel
/// written in prom, which counts it (`k_text_drop`, runtime::kfns).
///
/// # Safety
///
/// `d` is a string made by [`Text::view_of_new`], its count given back
/// to none, that nothing holds.
#[cfg(all(not(target_arch = "wasm32"), prom_native))]
pub(crate) unsafe fn free_string(d: *const u8) {
    #[cfg(test)]
    live::freed();
    // SAFETY: as the caller promises: made by `Box::into_raw`, freed once.
    drop(unsafe { Box::from_raw(d as *mut TextData) });
}

/// For the tests: how many shared strings made by [`Text::view_of_new`]
/// on this thread are not freed yet, less those freed here that other
/// threads made (so that a test sees what it leaks, or frees twice).
#[cfg(test)]
pub(crate) mod live {
    use std::cell::Cell;

    thread_local! {
        static LIVE: Cell<isize> = const { Cell::new(0) };
    }

    pub(super) fn made() {
        LIVE.with(|l| l.set(l.get() + 1));
    }

    pub(super) fn freed() {
        LIVE.with(|l| l.set(l.get() - 1));
    }

    /// The strings made and not freed on this thread.
    #[cfg_attr(not(prom_native), allow(dead_code))]
    pub(crate) fn strings() -> isize {
        LIVE.with(Cell::get)
    }
}

impl Clone for Text {
    #[inline(always)]
    fn clone(&self) -> Text {
        if !self.data.is_null() {
            // SAFETY: as in `Text::view`; the new text holds the new count.
            unsafe { count::retain(&(*self.data).count) };
        }
        Text::raw(self.head, self.data)
    }
}

impl Drop for Text {
    #[inline(always)]
    fn drop(&mut self) {
        if !self.data.is_null() {
            // SAFETY: as in `Text::view`; this text's count is given back,
            // and with the last the string is freed.
            unsafe {
                if count::release(&(*self.data).count) {
                    #[cfg(test)]
                    live::freed();
                    drop(Box::from_raw(self.data as *mut TextData));
                }
            }
        }
    }
}

impl Deref for Text {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl From<String> for Text {
    fn from(s: String) -> Text {
        Text::new(s)
    }
}

impl From<&str> for Text {
    fn from(s: &str) -> Text {
        Text::short(s).unwrap_or_else(|| Text::new(s.to_string()))
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Text) -> bool {
        self.same(other)
    }
}

impl Eq for Text {}

/// Texts are ordered as their strings are: by Unicode code point (the byte
/// order of UTF-8).
impl PartialOrd for Text {
    fn partial_cmp(&self, other: &Text) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Text {
    fn cmp(&self, other: &Text) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }
}

/// Hashed as its string is, so a table of texts is found by `str`.
impl std::hash::Hash for Text {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.as_str().hash(h)
    }
}

impl std::borrow::Borrow<str> for Text {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq<str> for Text {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::{INLINE, TEXT_BYTES_AT, Text, char_starts, find_byte};

    /// Texts of strings of the binary are the texts of those strings,
    /// never counted, their strings not copied, read character by
    /// character as any other (spec/typed.md §6.53).
    #[test]
    fn texts_in_the_binary_are_the_texts() {
        static STRS: [&str; 4] = [
            "short",
            "a text longer than fourteen bytes",
            "",
            "dài hơn mười bốn byte, có dấu",
        ];
        // Kept for the rest of the process, as the program linked into
        // prom keeps them (they are never freed).
        static MADE: std::sync::OnceLock<Vec<Text>> = std::sync::OnceLock::new();
        let made = MADE.get_or_init(|| Text::in_binary(&STRS));
        assert_eq!(made.len(), STRS.len());
        for (t, s) in made.iter().zip(STRS) {
            assert_eq!(t.as_str(), s);
            assert_eq!(*t, Text::from(s));
            assert!(t.is_uncounted());
            let copy = t.clone();
            assert_eq!(copy.as_str(), s);
            drop(copy);
            assert_eq!(t.char_len(), s.chars().count());
            if let Some((_, whole)) = t.shared_whole() {
                assert_eq!(whole, s);
                assert_eq!(whole.as_ptr(), s.as_ptr(), "not copied");
            }
        }
        assert_eq!(made[3].chars_range(0, 3).as_str(), "dài");
        assert_eq!(made[3].chars_range(8, 30).as_str(), "mười bốn byte, có dấu");
        let mut more = made[1].clone();
        more.push_str("!");
        assert_eq!(more.as_str(), "a text longer than fourteen bytes!");
        assert_eq!(made[1].as_str(), STRS[1]);
    }

    /// Two texts of at most 14 bytes have the same words exactly when they
    /// are the same, whether kept in place or views of a longer string; a
    /// longer text has none.
    #[test]
    fn short_texts_are_their_words() {
        let whole = Text::from("alpha bé gamma a piece longer than fourteen bytes");
        let views = whole.split_byte(b' ', false);
        let kept: Vec<Text> = views.iter().map(|v| Text::from(v.as_str())).collect();
        for (v, k) in views.iter().zip(&kept) {
            assert_eq!(v.short_words(), k.short_words(), "{v:?}");
            assert_eq!(v.short_words().is_some(), v.len() <= INLINE, "{v:?}");
            for (w, j) in views.iter().zip(&kept) {
                if let (Some(a), Some(b)) = (v.short_words(), j.short_words()) {
                    assert_eq!(a == b, v.same(w), "{v:?} {w:?}");
                }
            }
        }
        assert_eq!(whole.short_words(), None);
    }

    /// The index of a string's characters is what `char_indices` gives,
    /// then the length.
    #[test]
    fn char_starts_are_char_indices() {
        for s in ["", "a", "abc", "ü", "añb€c", "€€€ 𝄞 x", "\u{301}e\u{301}"] {
            let want: Vec<usize> = s.char_indices().map(|(i, _)| i).chain([s.len()]).collect();
            assert_eq!(*char_starts(s), *want, "{s:?}");
        }
    }

    /// The first separator is found wherever it is: in the first eight
    /// bytes, past them, at the very end, after bytes above 0x80, or not.
    #[test]
    fn a_byte_is_found_where_it_first_is() {
        for n in 0..40 {
            for at in 0..=n {
                for filler in [b'a', 0x80, 0xff, b'\n' + 1, b'\n' - 1] {
                    let mut bytes = vec![filler; n];
                    if at < n {
                        bytes[at] = b'\n';
                        if at + 3 < n {
                            bytes[at + 3] = b'\n';
                        }
                    }
                    let want = bytes.iter().position(|&b| b == b'\n');
                    assert_eq!(find_byte(&bytes, b'\n'), want, "{bytes:?}");
                }
            }
        }
    }

    /// A part of a text kept in place, all ASCII, is what the general way
    /// gives, in range or not.
    #[test]
    fn parts_of_short_texts_are_the_same_parts() {
        for s in ["", "a", "abc", "fourteen bytes", "añb", "é"] {
            let t = Text::from(s);
            let n = t.char_len();
            for from in 0..n + 2 {
                for to in 0..n + 3 {
                    let (a, b) = (t.chars_range(from, to), t.chars_range_any(from, to));
                    assert_eq!((a.as_str(), a.char_len()), (b.as_str(), b.char_len()));
                    assert_eq!(a.words(), b.words(), "{s:?} {from} {to}");
                }
            }
        }
    }

    /// A shared string keeps the address of its first byte where generated
    /// code reads it, also once it has grown in place.
    #[test]
    fn a_shared_string_keeps_where_its_bytes_are() {
        let mut t = Text::from("a text longer than a text kept in place");
        for _ in 0..50 {
            let v = t.view().expect("a view");
            // SAFETY: a counted string held by `t`.
            let at = unsafe { (v.data as *const super::TextData as *const u8).add(TEXT_BYTES_AT) };
            let bytes = unsafe { (at as *const *const u8).read() };
            assert_eq!(bytes, v.data.s.as_ptr());
            t.push_str(" and more");
        }
    }

    /// A text appended to when handed over gives what `push_str` of a copy
    /// gives: in place when its string is held once, into a new one when
    /// another text holds it, and when what is appended is a view of the
    /// same string (it may move as it grows).
    #[test]
    fn texts_handed_over_are_appended_to() {
        let mut t = Text::from("a text longer than a text kept in place");
        let mut want = t.as_str().to_string();
        for k in 0..40 {
            let more = match k % 4 {
                0 => Text::from(","),
                1 => Text::from("é and a piece longer than fourteen"),
                // A view of the very string appended to.
                2 => t.split_byte(b' ', false).swap_remove(1),
                _ => t.clone(),
            };
            want.push_str(more.as_str());
            let held = (k % 5 == 0).then(|| t.clone());
            t = t.concat_taken(&more);
            assert_eq!(t.as_str(), want);
            assert_eq!(t.char_len(), want.chars().count());
            if let Some(h) = held {
                assert!(want.starts_with(h.as_str()));
            }
            if want.len() > 4000 {
                t = Text::from("x");
                want = "x".into();
            }
        }
        let short = Text::from("ab").concat_taken(&Text::from("cd"));
        assert_eq!((short.as_str(), short.is_inline()), ("abcd", true));
    }

    /// Whole numbers are written as `Display` writes them, kept in place
    /// when 14 characters or fewer.
    #[test]
    fn whole_numbers_are_written_as_display_writes_them() {
        let mut ns = vec![0, 1, -1, 9, -9, 10, i64::MAX, i64::MIN, i64::MIN + 1];
        for k in 0..19 {
            let p = 10i64.pow(k);
            ns.extend([p, p - 1, -p, 1 - p, p + 1]);
        }
        for n in ns {
            let t = Text::of_int(n);
            let want = n.to_string();
            assert_eq!(t.as_str(), want);
            assert_eq!(t.is_inline(), want.len() <= INLINE, "{n}");
            assert!(t.same(&Text::from(want.as_str())), "{n}");
        }
    }
}
