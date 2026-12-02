//! A small binary format: unsigned numbers as LEB128, signed ones zigzagged,
//! text as its length then its UTF-8 bytes. The reader never panics on bad
//! input: every read gives `None` when the bytes run out or do not make
//! sense, and a length is never trusted beyond the bytes that are left.

/// FNV-1a, 64 bits, started from `seed`.
pub fn fnv(seed: u64, bytes: &[u8]) -> u64 {
    let mut h = seed;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// The usual start of FNV-1a 64.
pub const FNV_START: u64 = 0xcbf2_9ce4_8422_2325;

#[derive(Default)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn u8(&mut self, b: u8) {
        self.buf.push(b);
    }

    pub fn bool(&mut self, b: bool) {
        self.buf.push(b as u8);
    }

    pub fn uint(&mut self, mut n: u64) {
        loop {
            let low = (n & 0x7f) as u8;
            n >>= 7;
            if n == 0 {
                self.buf.push(low);
                return;
            }
            self.buf.push(low | 0x80);
        }
    }

    pub fn int(&mut self, n: i64) {
        self.uint(((n << 1) ^ (n >> 63)) as u64);
    }

    pub fn f64(&mut self, f: f64) {
        self.buf.extend_from_slice(&f.to_bits().to_le_bytes());
    }

    pub fn str(&mut self, s: &str) {
        self.uint(s.len() as u64);
        self.buf.extend_from_slice(s.as_bytes());
    }

    pub fn len(&mut self, n: usize) {
        self.uint(n as u64);
    }
}

pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    /// How deep the item being read is nested, so a reader can refuse bytes
    /// nested deeper than it has stack for.
    pub depth: u32,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Reader {
            data,
            pos: 0,
            depth: 0,
        }
    }

    pub fn at_end(&self) -> bool {
        self.pos == self.data.len()
    }

    pub fn u8(&mut self) -> Option<u8> {
        let b = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    pub fn bool(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    pub fn uint(&mut self) -> Option<u64> {
        let mut n: u64 = 0;
        for shift in (0..64).step_by(7) {
            let b = self.u8()?;
            n |= u64::from(b & 0x7f).checked_shl(shift)?;
            if b & 0x80 == 0 {
                return Some(n);
            }
        }
        None
    }

    pub fn u32(&mut self) -> Option<u32> {
        u32::try_from(self.uint()?).ok()
    }

    pub fn int(&mut self) -> Option<i64> {
        let n = self.uint()?;
        Some(((n >> 1) as i64) ^ -((n & 1) as i64))
    }

    pub fn f64(&mut self) -> Option<f64> {
        let bytes = self.bytes(8)?;
        Some(f64::from_bits(u64::from_le_bytes(bytes.try_into().ok()?)))
    }

    pub fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let out = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(out)
    }

    /// Every byte not read yet.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn rest(&mut self) -> &'a [u8] {
        let out = &self.data[self.pos..];
        self.pos = self.data.len();
        out
    }

    pub fn str(&mut self) -> Option<&'a str> {
        let n = self.len()?;
        std::str::from_utf8(self.bytes(n)?).ok()
    }

    pub fn string(&mut self) -> Option<String> {
        self.str().map(String::from)
    }

    /// A count of items: each item takes at least one byte, so a count
    /// above the bytes left is wrong.
    pub fn len(&mut self) -> Option<usize> {
        let n = usize::try_from(self.uint()?).ok()?;
        (n <= self.data.len() - self.pos).then_some(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_text_round_trip() {
        let mut w = Writer::default();
        for n in [0u64, 1, 127, 128, 300, u64::MAX] {
            w.uint(n);
        }
        for n in [0i64, -1, 1, i64::MIN, i64::MAX] {
            w.int(n);
        }
        w.f64(-1.5);
        w.str("héllo");
        let mut r = Reader::new(&w.buf);
        for n in [0u64, 1, 127, 128, 300, u64::MAX] {
            assert_eq!(r.uint(), Some(n));
        }
        for n in [0i64, -1, 1, i64::MIN, i64::MAX] {
            assert_eq!(r.int(), Some(n));
        }
        assert_eq!(r.f64(), Some(-1.5));
        assert_eq!(r.str(), Some("héllo"));
        assert!(r.at_end());
        assert_eq!(r.u8(), None);
    }

    #[test]
    fn bad_bytes_give_none() {
        assert_eq!(Reader::new(&[0xff; 11]).uint(), None);
        assert_eq!(Reader::new(&[5, b'a']).str(), None);
        assert_eq!(Reader::new(&[2, 0xff, 0xfe]).str(), None);
        assert_eq!(Reader::new(&[2]).bool(), None);
    }
}
