//! [`Bytes`]: the value of the type `bytes` (spec/system.md §5), with the
//! layout of a [`Text`] (spec/typed.md §6.77).

use super::Text;
use std::fmt;

/// A sequence of whole numbers from 0 to 255, immutable, any length.
///
/// Kept as a [`Text`] is, a character a byte (`Text::raw_bytes`): up to
/// [`super::INLINE`] bytes in the value itself, else a view of a counted
/// string, so that a part of it, or the UTF-8 of a text, shares memory and
/// copies nothing. Never read as `str`: only as `[u8]`.
#[derive(Clone)]
#[repr(transparent)]
pub struct Bytes(Text);

impl Bytes {
    /// No bytes.
    pub fn empty() -> Bytes {
        Bytes(Text::bytes_of(&[]))
    }

    /// The bytes `b`, owned.
    pub fn new(b: Vec<u8>) -> Bytes {
        Bytes(Text::bytes_new(b))
    }

    /// The bytes `b`, copied.
    pub fn of(b: &[u8]) -> Bytes {
        Bytes(Text::bytes_of(b))
    }

    /// Marks its string shared between threads ([`Text::share`]).
    pub(crate) fn share(&self) {
        self.0.share()
    }

    /// The UTF-8 of `t` (`t as bytes`): the same memory.
    pub fn of_text(t: &Text) -> Bytes {
        Bytes(t.bytes_of_text())
    }

    /// The bytes as a text (`b as text`), or `None` when they are not UTF-8.
    pub fn to_text(&self) -> Option<Text> {
        self.0.text_of_bytes()
    }

    #[inline(always)]
    pub fn as_slice(&self) -> &[u8] {
        self.0.raw_bytes()
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes `from..to` (from 0, `to` excluded), clamped: shares memory.
    pub fn range(&self, from: usize, to: usize) -> Bytes {
        Bytes(self.0.bytes_range(from, to))
    }

    /// Appends `more`, in place when nothing else holds these bytes.
    pub fn push(&mut self, more: &[u8]) {
        self.0.bytes_push(more)
    }

    /// `self + more`, `self` handed over: appended in place when nothing
    /// else holds its bytes. When `more` shares them, they are copied
    /// first (the string may move as it grows).
    pub fn concat_taken(mut self, more: &Bytes) -> Bytes {
        if self.0.is_shared() && more.0.is_shared() && self.shares_with(more) {
            let more = more.as_slice().to_vec();
            self.push(&more);
        } else {
            self.push(more.as_slice());
        }
        self
    }

    /// Writes `b` over the bytes from `at` (from 0), which must be there:
    /// in place when nothing else holds these bytes.
    pub fn write(&mut self, at: usize, b: &[u8]) {
        self.0.bytes_write(at, b)
    }

    /// Whether the two are views of the same string.
    fn shares_with(&self, other: &Bytes) -> bool {
        self.0.shared_whole().map(|(a, _)| a) == other.0.shared_whole().map(|(a, _)| a)
    }
}

/// Two lowercase hex digits per byte (`b as hex`).
pub fn hex_of(b: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(2 * b.len());
    for &x in b {
        out.push(DIGITS[(x >> 4) as usize] as char);
        out.push(DIGITS[(x & 15) as usize] as char);
    }
    out
}

impl PartialEq for Bytes {
    fn eq(&self, other: &Bytes) -> bool {
        super::same_bytes(self.as_slice(), other.as_slice())
    }
}

impl Eq for Bytes {}

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "bytes {}", hex_of(self.as_slice()))
    }
}

impl std::hash::Hash for Bytes {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.as_slice().hash(h)
    }
}
