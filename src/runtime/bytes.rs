//! What the built-ins on `bytes` work out (spec/system.md §5): one Rust
//! function each, which the typed virtual machine, native code (through
//! the kernel), the flows run with every value `dyn` and the playground
//! all call, so that every engine gives the same result, the same failure
//! and the same message (spec/typed.md §6.77).

use super::says;
use crate::value::{Bytes, Value};

/// A kind of integer of fixed width (spec/system.md §5.4): `signed 16 bit
/// little endian`, `unsigned 8 bit`, `float 64 bit big endian`, ...
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntKind {
    /// In bytes: 1, 2, 4 or 8 (4 or 8 for `float`).
    pub width: u8,
    pub signed: bool,
    pub float: bool,
    /// `big endian`; `little endian` otherwise.
    pub big: bool,
    /// Whether the order is written (the checker wants it above 8 bits:
    /// E0404).
    pub ordered: bool,
}

impl IntKind {
    /// The kind its words name, as the parser writes them in the names of
    /// the built-ins (`unsigned 32 bit little endian`).
    pub fn of_words(s: &str) -> Option<IntKind> {
        let mut w = s.split(' ');
        let (signed, float) = match w.next()? {
            "signed" => (true, false),
            "unsigned" => (false, false),
            "float" => (true, true),
            _ => return None,
        };
        let width = match (w.next()?, float) {
            ("8", false) => 1,
            ("16", false) => 2,
            ("32", _) => 4,
            ("64", _) => 8,
            _ => return None,
        };
        if w.next()? != "bit" {
            return None;
        }
        let (big, ordered) = match w.next() {
            None => (false, false),
            Some("little") => (false, true),
            Some("big") => (true, true),
            Some(_) => return None,
        };
        if ordered && w.next()? != "endian" {
            return None;
        }
        w.next().is_none().then_some(IntKind {
            width,
            signed,
            float,
            big,
            ordered,
        })
    }

    /// The kind as a number, kept in the TIR (`KFn::IntAt` and the others).
    pub fn code(self) -> u32 {
        u32::from(self.width)
            | (u32::from(self.signed) << 4)
            | (u32::from(self.float) << 5)
            | (u32::from(self.big) << 6)
            | (u32::from(self.ordered) << 7)
    }

    /// The kind [`IntKind::code`] gives that number for.
    pub fn of_code(c: u32) -> Option<IntKind> {
        let k = IntKind {
            width: (c & 15) as u8,
            signed: c & 16 != 0,
            float: c & 32 != 0,
            big: c & 64 != 0,
            ordered: c & 128 != 0,
        };
        // What `of_words` makes: a width of 1, 2, 4 or 8 bytes (4 or 8 for
        // a float, which is signed), never big endian without an order.
        let width = match k.width {
            1 | 2 => !k.float,
            4 | 8 => true,
            _ => false,
        };
        let ok = c < 256 && width && (!k.float || k.signed) && (k.ordered || !k.big);
        ok.then_some(k)
    }

    /// The words of the kind, as a program writes them.
    pub fn words(self) -> String {
        let sign = match (self.float, self.signed) {
            (true, _) => "float",
            (false, true) => "signed",
            (false, false) => "unsigned",
        };
        let order = match (self.ordered, self.big) {
            (false, _) => "",
            (true, false) => " little endian",
            (true, true) => " big endian",
        };
        format!("{sign} {} bit{order}", u32::from(self.width) * 8)
    }

    /// What a value of the kind holds, as a message says it.
    fn holds(self) -> String {
        let bits = u32::from(self.width) * 8;
        match (self.float, self.signed) {
            (true, _) => "numbers up to about 3.4e38".to_string(),
            (false, true) => format!(
                "{} to {}",
                -(1i128 << (bits - 1)),
                (1i128 << (bits - 1)) - 1
            ),
            (false, false) if bits == 64 => "0 to 9223372036854775807".to_string(),
            (false, false) => format!("0 to {}", (1u64 << bits) - 1),
        }
    }

    /// The bytes `i..i + width` of `b` (`i` counted from 1), or the
    /// message that they are not all there.
    fn place(self, b: &[u8], i: i64, what: impl Fn() -> String) -> Result<&[u8], String> {
        let w = usize::from(self.width);
        usize::try_from(i)
            .ok()
            .and_then(|i| i.checked_sub(1))
            .and_then(|s| b.get(s..s.checked_add(w)?))
            .ok_or_else(|| says::bytes_not_there(&what(), i, w, b.len()))
    }

    /// `<kind> at i of b`: an integer, or a number for `float`.
    pub fn read(self, b: &[u8], i: i64) -> Result<Value, String> {
        let what = || format!("{} at", self.words());
        let p = self.place(b, i, what)?;
        let mut raw = [0u8; 8];
        let w = p.len();
        if self.big {
            raw[8 - w..].copy_from_slice(p);
            raw.reverse();
        } else {
            raw[..w].copy_from_slice(p);
        }
        let bits = u64::from_le_bytes(raw);
        if self.float {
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
        Ok(Value::Int(if self.signed {
            ((bits << shift) as i64) >> shift
        } else if bits > i64::MAX as u64 {
            let signed = IntKind {
                signed: true,
                ..self
            };
            return Err(says::unsigned_too_large(&what(), &signed.words()));
        } else {
            bits as i64
        }))
    }

    /// The bytes of `n` as the kind keeps it (`width` of them, at the
    /// start), or the message that it does not fit. `n` is an integer, or
    /// a number for `float`.
    pub fn encode(self, n: &Value) -> Result<[u8; 8], String> {
        let w = usize::from(self.width);
        let bits: u64 = if self.float {
            let x = match n {
                Value::Int(k) => *k as f64,
                Value::Num(x) => *x,
                _ => unreachable!("a number"),
            };
            if w == 4 {
                let y = x as f32;
                if !y.is_finite() {
                    return Err(says::does_not_fit(&self.words(), n, &self.holds()));
                }
                u64::from(y.to_bits())
            } else {
                x.to_bits()
            }
        } else {
            let Value::Int(k) = *n else {
                unreachable!("an integer")
            };
            return self
                .int_bytes(k)
                .ok_or_else(|| says::does_not_fit(&self.words(), n, &self.holds()));
        };
        let mut out = bits.to_le_bytes();
        if self.big {
            out[..w].reverse();
        }
        Ok(out)
    }

    /// The bytes of integer `k` as this kind, not `float`, keeps it
    /// (`width` of them, at the start); `None` when it does not fit.
    #[inline]
    pub fn int_bytes(self, k: i64) -> Option<[u8; 8]> {
        let w = usize::from(self.width);
        let bits = 8 * w as u32;
        let fits = match (self.signed, bits) {
            (_, 64) => self.signed || k >= 0,
            (true, _) => (-(1i64 << (bits - 1))..(1i64 << (bits - 1))).contains(&k),
            (false, _) => (0..(1i64 << bits)).contains(&k),
        };
        if !fits {
            return None;
        }
        let mut out = k.to_le_bytes();
        if self.big {
            out[..w].reverse();
        }
        Some(out)
    }

    /// `add <kind> n to buf`: the bytes to add.
    pub fn bytes_of(self, n: &Value) -> Result<Bytes, String> {
        let raw = self.encode(n)?;
        Ok(Bytes::of(&raw[..usize::from(self.width)]))
    }

    /// What `set <kind> at i of buf to n` writes over the bytes of `buf`
    /// (`width` of them, at the start), or why it fails: worked out
    /// before `buf` is changed or taken, so that nothing is when it fails.
    pub fn to_write(self, buf: &[u8], i: i64, n: &Value) -> Result<[u8; 8], String> {
        let raw = self.encode(n)?;
        let what = || format!("set {} at", self.words());
        self.place(buf, i, what)?;
        Ok(raw)
    }

    /// `set <kind> at i of buf to n` once [`IntKind::to_write`] gave `raw`.
    pub fn write(self, buf: &mut Bytes, i: i64, raw: &[u8; 8]) {
        buf.write((i - 1) as usize, &raw[..usize::from(self.width)]);
    }
}

/// `add byte n to buf`: the one byte, or the message that `n` is not one.
pub fn byte_bytes(n: i64) -> Result<Bytes, String> {
    match u8::try_from(n) {
        Ok(b) => Ok(Bytes::of(&[b])),
        Err(_) => Err(says::does_not_fit("byte", &n, "0 to 255")),
    }
}

/// `byte i of b` (`i` counted from 1).
#[inline]
pub fn byte_at(b: &[u8], i: i64) -> Result<i64, String> {
    usize::try_from(i)
        .ok()
        .and_then(|i| i.checked_sub(1))
        .and_then(|i| b.get(i))
        .map(|&x| i64::from(x))
        .ok_or_else(|| says::no_byte(i, b.len()))
}

/// `bytes a to b of data`: clamped as `characters a to b of t`; shares
/// memory.
pub fn part(b: &Bytes, from: i64, to: i64) -> Bytes {
    let (skip, take) = super::part_range(from, to);
    b.range(skip, skip.saturating_add(take))
}

/// `l as bytes`: each integer of the list a byte.
pub fn of_list(items: impl ExactSizeIterator<Item = i64>) -> Result<Bytes, String> {
    let mut out = Vec::with_capacity(items.len());
    for (k, n) in items.enumerate() {
        match u8::try_from(n) {
            Ok(b) => out.push(b),
            Err(_) => return Err(says::not_a_byte_item(k + 1, n)),
        }
    }
    Ok(Bytes::new(out))
}

/// Where `p` first starts in `b` at byte `from` or after, counted from 1,
/// or `None`: as `position of` on text (spec/system.md §3), in bytes.
pub fn position(p: &[u8], b: &[u8], from: i64) -> Option<i64> {
    let skip = usize::try_from(from.max(1) - 1).ok()?;
    if skip > b.len() {
        return None;
    }
    find(&b[skip..], p).map(|at| (skip + at) as i64 + 1)
}

/// Where `p` first starts in `b`, from 0.
fn find(b: &[u8], p: &[u8]) -> Option<usize> {
    match p.len() {
        0 => Some(0),
        1 => b.iter().position(|&x| x == p[0]),
        n => b.windows(n).position(|w| w == p),
    }
}

/// `b contains p`.
pub fn contains(b: &[u8], p: &[u8]) -> bool {
    find(b, p).is_some()
}

/// `digest of b`: the BLAKE3 hash of `b`, 32 bytes (spec/system.md §18
/// Q5).
pub fn digest(b: &[u8]) -> Bytes {
    Bytes::of(blake3::hash(b).as_bytes())
}

/// A built-in on bytes run on `dyn` values (the flows run with every
/// value `dyn`, and values of no known type in typed flows): the same
/// functions as the kernel, so the same results and messages; `None` when
/// `name` is not a built-in of bytes and its values are not bytes (a
/// built-in of text, run as one). The values come in the order the
/// kernel takes them: the bytes first (`byte of`, `bytes of`, `<kind> at`,
/// `set <kind> at`).
pub(crate) fn dyn_call(name: &str, args: &[&Value]) -> Option<Result<Value, String>> {
    let fail = |what: &str, v: &Value| Err(says::works_on(name, what, v.kind()));
    let int = |v: &Value| match v {
        Value::Int(n) => Ok(*n),
        other => Err(says::needs_whole_number(name, other.kind())),
    };
    let bytes = |v: &Value| match v {
        Value::Bytes(b) => Ok(b.clone()),
        other => Err(says::works_on(name, "bytes", other.kind())),
    };
    let is_bytes = |k: usize| matches!(args.get(k), Some(Value::Bytes(_)));
    Some((|| match (name, args) {
        ("empty bytes", []) => Ok(Value::Bytes(Bytes::empty())),
        ("as bytes", [x]) => match x {
            Value::Text(t) => Ok(Value::Bytes(Bytes::of_text(t))),
            Value::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for (k, v) in items.iter().enumerate() {
                    match v {
                        Value::Int(n) => match u8::try_from(*n) {
                            Ok(b) => out.push(b),
                            Err(_) => return Err(says::not_a_byte_item(k + 1, *n)),
                        },
                        other => return fail("text or a list of integers", other),
                    }
                }
                Ok(Value::Bytes(Bytes::new(out)))
            }
            other => fail("text or a list of integers", other),
        },
        ("digest of", [x]) => Ok(Value::Bytes(digest(bytes(x)?.as_slice()))),
        ("byte of", [b, i]) => {
            let i = int(i)?;
            Ok(Value::Int(byte_at(bytes(b)?.as_slice(), i)?))
        }
        ("bytes of", [b, from, to]) => {
            let (from, to) = (int(from)?, int(to)?);
            Ok(Value::Bytes(part(&bytes(b)?, from, to)))
        }
        ("byte", [n]) => Ok(Value::Bytes(byte_bytes(int(n)?)?)),
        ("count", [Value::Bytes(b)]) => Ok(Value::Int(b.len() as i64)),
        ("text_of", [Value::Bytes(b)]) => Ok(b.to_text().map_or(Value::Missing, Value::Text)),
        ("as hex", [Value::Bytes(b)]) => Ok(Value::text(crate::value::hex_of(b.as_slice()))),
        ("starts_with" | "ends_with" | "contains", [x, p]) if is_bytes(0) => {
            let (x, p) = (bytes(x)?, bytes(p)?);
            let (x, p) = (x.as_slice(), p.as_slice());
            Ok(Value::Bool(match name {
                "starts_with" => x.starts_with(p),
                "ends_with" => x.ends_with(p),
                _ => contains(x, p),
            }))
        }
        ("position of", [p, x, from]) if is_bytes(1) => {
            let (p, x, from) = (bytes(p)?, bytes(x)?, int(from)?);
            Ok(position(p.as_slice(), x.as_slice(), from).map_or(Value::Missing, Value::Int))
        }
        _ => {
            let (set, words) = match name.strip_prefix("set ") {
                Some(rest) => (true, rest.strip_suffix(" at").ok_or(())),
                None => (false, Ok(name.strip_suffix(" at").unwrap_or(name))),
            };
            let at = set || name.ends_with(" at");
            let Some(k) = words.ok().and_then(IntKind::of_words) else {
                return Err(String::new());
            };
            let number = |v: &Value| match (k.float, v) {
                (false, Value::Int(_)) | (true, Value::Int(_) | Value::Num(_)) => Ok(v.clone()),
                (false, other) => Err(says::needs_whole_number(name, other.kind())),
                (true, other) => Err(says::works_on(name, "a number", other.kind())),
            };
            match (set, at, args) {
                (true, _, [b, i, n]) => {
                    let (i, mut b, n) = (int(i)?, bytes(b)?, number(n)?);
                    let raw = k.to_write(b.as_slice(), i, &n)?;
                    k.write(&mut b, i, &raw);
                    Ok(Value::Bytes(b))
                }
                (false, true, [b, i]) => {
                    let i = int(i)?;
                    k.read(bytes(b)?.as_slice(), i)
                }
                (false, false, [n]) => Ok(Value::Bytes(k.bytes_of(&number(n)?)?)),
                _ => Err(String::new()),
            }
        }
    })())
    .filter(|r| !matches!(r, Err(e) if e.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_are_named_by_their_words() {
        for s in [
            "signed 8 bit",
            "unsigned 8 bit",
            "unsigned 16 bit little endian",
            "signed 32 bit big endian",
            "unsigned 64 bit big endian",
            "float 32 bit little endian",
            "float 64 bit big endian",
            "unsigned 32 bit",
        ] {
            let k = IntKind::of_words(s).expect(s);
            assert_eq!(k.words(), s);
            assert_eq!(IntKind::of_code(k.code()), Some(k));
        }
        for s in [
            "float 8 bit",
            "signed 12 bit",
            "unsigned 32",
            "signed 8 bit little",
            "",
        ] {
            assert_eq!(IntKind::of_words(s), None, "{s}");
        }
        // A number is a kind exactly when its words name it back.
        for c in 0..300 {
            let named = IntKind::of_code(c).and_then(|k| IntKind::of_words(&k.words()));
            assert_eq!(IntKind::of_code(c), named, "{c}");
            if let Some(k) = IntKind::of_code(c) {
                assert_eq!(k.code(), c);
            }
        }
    }

    #[test]
    fn fixed_widths_at_their_edges() {
        let k = |s: &str| IntKind::of_words(s).unwrap();
        let round = |s: &str, n: i64| {
            let b = k(s).bytes_of(&Value::Int(n)).unwrap();
            k(s).read(b.as_slice(), 1).unwrap()
        };
        assert_eq!(round("signed 8 bit", -128), Value::Int(-128));
        assert_eq!(
            round("unsigned 16 bit big endian", 65535),
            Value::Int(65535)
        );
        assert_eq!(
            round("signed 64 bit little endian", i64::MIN),
            Value::Int(i64::MIN)
        );
        assert!(k("unsigned 8 bit").bytes_of(&Value::Int(256)).is_err());
        assert!(
            k("signed 16 bit big endian")
                .bytes_of(&Value::Int(32768))
                .is_err()
        );
        assert!(
            k("unsigned 64 bit little endian")
                .bytes_of(&Value::Int(-1))
                .is_err()
        );
        let b = k("unsigned 32 bit big endian")
            .bytes_of(&Value::Int(0x0102_0304))
            .unwrap();
        assert_eq!(b.as_slice(), &[1, 2, 3, 4]);
        let all = [0xff; 8];
        assert!(k("unsigned 64 bit little endian").read(&all, 1).is_err());
        assert_eq!(
            k("signed 64 bit little endian").read(&all, 1),
            Ok(Value::Int(-1))
        );
        assert!(k("unsigned 16 bit little endian").read(&all, 8).is_err());
        assert!(k("unsigned 16 bit little endian").read(&all, 0).is_err());
    }

    #[test]
    fn positions_and_digests() {
        assert_eq!(position(b"ca", b"abcab", 1), Some(3));
        assert_eq!(position(b"", b"abc", 4), Some(4));
        assert_eq!(position(b"", b"abc", 5), None);
        assert_eq!(position(b"a", b"abc", i64::MIN), Some(1));
        assert_eq!(
            crate::value::hex_of(digest(b"").as_slice()),
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
        );
    }
}
