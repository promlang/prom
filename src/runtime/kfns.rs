//! The kernel functions written in prom (`selfhost/kernel.prom`,
//! spec/system.md §14.4), as both engines call them: native code through
//! the kernel's table (`tnative::kernel_table`), the typed VM from its
//! instructions. Each is the code compiled when prom was built and linked
//! into it (`tnative::bare`), or, where there is none (the browser
//! playground, a build without the native engine, a target the code is
//! not made for) and with `PROM_KERNEL=rust`, the Rust function it
//! replaced, kept here, which the tests compare it with.
//!
//! What the prom functions ask of Rust (`foreign` flows of kernel.prom)
//! is here too, as C functions named `prom_kernel_*`: making a counted
//! string, whose allocator and layout stay Rust until the memory of
//! system.md §17 S12 is written in prom, and the slow paths those need.

use crate::typed::large_c as L;
use crate::value::Text;
use std::sync::OnceLock;

/// `k_text_eq`: whether two texts are the same (1) or not (0).
pub(crate) type TextEq = unsafe extern "C" fn(*const Text, *const Text) -> i64;
/// `k_text_test`: `starts_with` (0), `ends_with` (1) or `contains` (2).
pub(crate) type TextTest = unsafe extern "C" fn(*const Text, *const Text, i64) -> i64;
/// `k_text_of_int`: `text_of n` into the text at the first address.
pub(crate) type TextOfInt = unsafe extern "C" fn(*mut Text, i64);
/// `k_integer_of`: `integer_of t` into an optional integer (see
/// [`rust_integer_of`]).
pub(crate) type IntegerOf = unsafe extern "C" fn(*mut u8, *const Text, u64, u64);
/// `k_concat` (the texts at the second and third addresses lent) and
/// `k_concat_take` (the second given): `a + b` into the first.
pub(crate) type Concat = unsafe extern "C" fn(*mut Text, *const Text, *const Text);
/// `k_text_drop`: the text at the address given back.
pub(crate) type TextDrop = unsafe extern "C" fn(*mut Text);

/// `k_large_alloc`: a large block of the first argument's bytes, zeroed
/// when the second is not 0, its pages past the third faulted in ahead;
/// null when there is no memory (src/typed/mem.rs, `large`).
pub(crate) type LargeAlloc = unsafe extern "C" fn(usize, u64, usize) -> *mut u8;
/// `k_large_free`: the large block given back.
pub(crate) type LargeFree = unsafe extern "C" fn(*mut u8);
/// `k_large_grow`: the large block of the second argument's bytes made the
/// third's long, or null.
pub(crate) type LargeGrow = unsafe extern "C" fn(*mut u8, usize, usize) -> *mut u8;

/// The kernel functions written in prom, as they are called.
pub(crate) struct Kernel {
    pub text_eq: TextEq,
    pub text_test: TextTest,
    pub text_of_int: TextOfInt,
    pub integer_of: IntegerOf,
    pub concat: Concat,
    pub concat_take: Concat,
    /// Only native code gives texts back through the kernel.
    #[cfg_attr(any(not(prom_native), target_arch = "wasm32"), allow(dead_code))]
    pub text_drop: TextDrop,
    /// Large blocks are macOS's only (`typed::mem`).
    #[cfg_attr(not(all(target_os = "macos", not(miri))), allow(dead_code))]
    pub large_alloc: LargeAlloc,
    #[cfg_attr(not(all(target_os = "macos", not(miri))), allow(dead_code))]
    pub large_free: LargeFree,
    #[cfg_attr(not(all(target_os = "macos", not(miri))), allow(dead_code))]
    pub large_grow: LargeGrow,
}

/// Whether `PROM_KERNEL=rust` puts the Rust functions back.
fn rust_asked() -> bool {
    std::env::var_os("PROM_KERNEL").is_some_and(|v| v == "rust")
}

/// The kernel functions, found once: the prom ones when their code is
/// linked into prom, else (or with `PROM_KERNEL=rust`) the Rust ones.
pub(crate) fn kernel() -> &'static Kernel {
    static K: OnceLock<Kernel> = OnceLock::new();
    K.get_or_init(|| {
        let rust = rust_asked();
        Kernel {
            text_eq: pick("k_text_eq", rust, rust_text_eq as TextEq),
            text_test: pick("k_text_test", rust, rust_text_test as TextTest),
            text_of_int: pick("k_text_of_int", rust, rust_text_of_int as TextOfInt),
            integer_of: pick("k_integer_of", rust, rust_integer_of as IntegerOf),
            concat: pick("k_concat", rust, rust_concat as Concat),
            concat_take: pick("k_concat_take", rust, rust_concat_take as Concat),
            text_drop: pick("k_text_drop", rust, rust_text_drop as TextDrop),
            large_alloc: pick("k_large_alloc", rust, L::alloc as LargeAlloc),
            large_free: pick("k_large_free", rust, L::free as LargeFree),
            large_grow: pick("k_large_grow", rust, L::grow as LargeGrow),
        }
    })
}

/// The code of the exported flow `symbol` as a function of type `F` (a
/// function pointer of its signature), or `rust`.
fn pick<F: Copy>(symbol: &str, rust_asked: bool, rust: F) -> F {
    const { assert!(size_of::<F>() == size_of::<*const u8>()) };
    #[cfg(all(not(target_arch = "wasm32"), prom_native))]
    if !rust_asked && let Some(f) = crate::selfhost::exported(symbol) {
        // SAFETY: the code of the exported flow `symbol`, a C function
        // whose signature `F` is (kernel.prom declares it so).
        return unsafe { std::mem::transmute_copy::<*const u8, F>(&f) };
    }
    let _ = (symbol, rust_asked);
    rust
}

/// [`TextEq`] in Rust (`Text::same`).
unsafe extern "C" fn rust_text_eq(a: *const Text, b: *const Text) -> i64 {
    // SAFETY: two texts, as the caller promises.
    i64::from(unsafe { (*a).same(&*b) })
}

/// [`TextTest`] in Rust.
unsafe extern "C" fn rust_text_test(a: *const Text, b: *const Text, f: i64) -> i64 {
    // SAFETY: two texts, as the caller promises.
    let (x, y) = unsafe { (&*a, (*b).as_str()) };
    i64::from(match f {
        0 => x.starts_with(y),
        1 => x.ends_with(y),
        _ => x.contains(y),
    })
}

/// [`TextOfInt`] in Rust (`Text::of_int`).
unsafe extern "C" fn rust_text_of_int(dst: *mut Text, n: i64) {
    // SAFETY: room for a text, as the caller promises.
    unsafe { std::ptr::write(dst, Text::of_int(n)) }
}

/// `integer_of(t)` of the text at `t` into `dst`, an optional integer of
/// `size` bytes whose flag (1: `missing`) is at byte `shape >> 32` and the
/// integer at byte `shape & 0xffff_ffff`, the other bytes zero.
unsafe extern "C" fn rust_integer_of(dst: *mut u8, t: *const Text, shape: u64, size: u64) {
    let (flag, at) = ((shape >> 32) as usize, (shape & 0xffff_ffff) as usize);
    // SAFETY: room for the optional integer, a text, as the caller
    // promises.
    unsafe {
        std::ptr::write_bytes(dst, 0, size as usize);
        match super::tvm::integer_of((*t).as_str()) {
            Some(n) => (dst.add(at) as *mut i64).write_unaligned(n),
            None => *dst.add(flag) = 1,
        }
    }
}

/// [`Concat`] in Rust, `a` lent: its copy, `b` appended.
unsafe extern "C" fn rust_concat(dst: *mut Text, a: *const Text, b: *const Text) {
    // SAFETY: two texts, room for one, as the caller promises.
    unsafe {
        let mut t = (*a).clone();
        t.push_str((*b).as_str());
        std::ptr::write(dst, t);
    }
}

/// [`Concat`] in Rust, `a` given (`Text::concat_taken`): appended to in
/// place when nothing else holds its string.
unsafe extern "C" fn rust_concat_take(dst: *mut Text, a: *const Text, b: *const Text) {
    // SAFETY: two texts, the first given; room for one.
    unsafe {
        let t = std::ptr::read(a).concat_taken(&*b);
        std::ptr::write(dst, t);
    }
}

/// [`TextDrop`] in Rust (`Drop for Text`).
unsafe extern "C" fn rust_text_drop(t: *mut Text) {
    // SAFETY: a text given back, as the caller promises.
    unsafe { std::ptr::drop_in_place(t) }
}

/// For kernel.prom (`text_free`): frees the shared string at `d`, whose
/// last count was given back.
///
/// # Safety
///
/// `d` is the string of a text, which nothing holds any more.
#[cfg(all(not(target_arch = "wasm32"), prom_native))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn prom_kernel_text_free(d: *const u8) {
    // SAFETY: as the caller promises.
    unsafe { crate::value::free_string(d) }
}

/// For kernel.prom (`concat_slow`): [`rust_concat`].
///
/// # Safety
///
/// As [`rust_concat`].
#[cfg(all(not(target_arch = "wasm32"), prom_native))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn prom_kernel_concat(dst: *mut Text, a: *const Text, b: *const Text) {
    // SAFETY: as the caller promises.
    unsafe { rust_concat(dst, a, b) }
}

/// For kernel.prom (`concat_take_slow`): [`rust_concat_take`].
///
/// # Safety
///
/// As [`rust_concat_take`].
#[cfg(all(not(target_arch = "wasm32"), prom_native))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn prom_kernel_concat_take(dst: *mut Text, a: *const Text, b: *const Text) {
    // SAFETY: as the caller promises.
    unsafe { rust_concat_take(dst, a, b) }
}

/// For kernel.prom (`text_of_long`): `text_of n` of a number of 15
/// characters or more, a counted string, into the text at `dst`.
///
/// # Safety
///
/// `dst` is room for a text.
#[cfg(all(not(target_arch = "wasm32"), prom_native))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn prom_kernel_text_of_long(dst: *mut Text, n: i64) {
    // SAFETY: as the caller promises.
    unsafe { rust_text_of_int(dst, n) }
}

/// For kernel.prom (`integer_of_slow`): `integer_of` of a text that is not
/// a sign and 1 to 18 digits, as [`rust_integer_of`] reads it (as
/// `number_of` does, when it is a whole number), into `dst`.
///
/// # Safety
///
/// As [`rust_integer_of`].
#[cfg(all(not(target_arch = "wasm32"), prom_native))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn prom_kernel_integer_of(
    dst: *mut u8,
    t: *const Text,
    shape: u64,
    size: u64,
) {
    let (flag, at) = ((shape >> 32) as usize, (shape & 0xffff_ffff) as usize);
    // SAFETY: as the caller promises.
    unsafe {
        std::ptr::write_bytes(dst, 0, size as usize);
        match crate::runtime::number_of((*t).as_str()) {
            Some(crate::value::Value::Int(n)) => (dst.add(at) as *mut i64).write_unaligned(n),
            _ => *dst.add(flag) = 1,
        }
    }
}

/// For kernel.prom (`contains_long`): whether the text at `b` is in the
/// text at `a` (1) or not (0), as `str::contains` finds it (16 bytes at a
/// time, with vector instructions, which prom has not).
///
/// # Safety
///
/// `a` and `b` are texts.
#[cfg(all(not(target_arch = "wasm32"), prom_native))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn prom_kernel_contains(a: *const Text, b: *const Text) -> i64 {
    // SAFETY: as the caller promises.
    unsafe { rust_text_test(a, b, 2) }
}

/// What kernel code calls in place of a C function the target's C library
/// has not (`build.rs`, `POSIX_ONLY`): never run, as what calls it is
/// only run where there is the function.
#[cfg(all(not(target_arch = "wasm32"), prom_native, windows))]
#[unsafe(no_mangle)]
pub extern "C" fn prom_kernel_unavailable() -> ! {
    std::process::abort()
}

#[cfg(all(test, not(target_arch = "wasm32"), prom_native))]
mod tests {
    //! Each kernel function written in prom against the Rust one it
    //! replaces, on inputs made here: every way a text is kept (in the
    //! value, views of a long string at any start, long texts of their
    //! own, constants), empty, one byte apart, not ASCII, long and huge.
    use super::*;

    /// The prom kernel, as linked into prom; `None` (and the test passes)
    /// where no code is linked, and then there must be none.
    fn linked() -> Option<Kernel> {
        let all = [
            "k_text_eq",
            "k_text_test",
            "k_text_of_int",
            "k_integer_of",
            "k_concat",
            "k_concat_take",
            "k_text_drop",
            "k_large_alloc",
            "k_large_free",
            "k_large_grow",
        ];
        let found: Vec<_> = all.iter().map(|s| crate::selfhost::exported(s)).collect();
        if found.iter().all(Option::is_none) {
            assert!(
                !crate::selfhost::has_linked_code(),
                "the selfhost code is linked without the kernel"
            );
            return None;
        }
        for (s, f) in all.iter().zip(&found) {
            assert!(f.is_some(), "`{s}` is not linked into prom");
        }
        Some(Kernel {
            text_eq: pick("k_text_eq", false, rust_text_eq as TextEq),
            text_test: pick("k_text_test", false, rust_text_test as TextTest),
            text_of_int: pick("k_text_of_int", false, rust_text_of_int as TextOfInt),
            integer_of: pick("k_integer_of", false, rust_integer_of as IntegerOf),
            concat: pick("k_concat", false, rust_concat as Concat),
            concat_take: pick("k_concat_take", false, rust_concat_take as Concat),
            text_drop: pick("k_text_drop", false, rust_text_drop as TextDrop),
            large_alloc: pick("k_large_alloc", false, L::alloc as LargeAlloc),
            large_free: pick("k_large_free", false, L::free as LargeFree),
            large_grow: pick("k_large_grow", false, L::grow as LargeGrow),
        })
    }

    /// A small generator of numbers, the same every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// Texts of every way a text is kept: in the value (0 to 14 bytes),
    /// views of a long string (short and long, at any start), long texts
    /// of their own and constants.
    fn texts() -> Vec<Text> {
        let long = "héllo, a text longer than what is kept in place, wörld!".repeat(3);
        let whole = Text::new(long.clone());
        let mut out = vec![];
        for n in 0..=16 {
            out.push(Text::from(&"abcdefghijklmnopq"[..n]));
            out.push(Text::from(&"abcdefghijklmnopX"[..n]));
        }
        let chars = long.chars().count();
        for from in [1, 2, 3, 8, 9] {
            for len in [0, 1, 7, 8, 9, 14, 15, 16, 17, 40, 100] {
                let to = (from + len).min(chars + 1) - 1;
                out.push(whole.chars_range(from, to));
                let own: String = long.chars().skip(from - 1).take(to + 1 - from).collect();
                out.push(Text::new(own));
            }
        }
        out.push(Text::constant(
            "a constant text of more than fourteen bytes",
        ));
        out.push(Text::new(
            "a constant text of more than fourteen bytes".to_string(),
        ));
        out.push(Text::new(long.replace('w', "W")));
        // The same length, a byte apart at each place: one of any length
        // from 1 to 40 bytes changed at its first, middle and last byte
        // (`shifted left by` and `rotated left by`).
        for n in 1..=40usize {
            let base: String = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGH"[..n].to_string();
            out.push(Text::new(base.clone()));
            for at in [0, n / 2, n - 1] {
                let mut b = base.clone().into_bytes();
                b[at] = b'#';
                out.push(Text::new(String::from_utf8(b).unwrap()));
            }
        }
        out.push(Text::new("shifted left by".to_string()));
        out.push(Text::new("rotated left by".to_string()));
        out.push(whole);
        out
    }

    /// A text of `n` characters drawn from `alphabet`.
    fn random(rng: &mut Rng, alphabet: &[&str], n: usize) -> String {
        (0..n)
            .map(|_| alphabet[rng.below(alphabet.len())])
            .collect()
    }

    /// Texts and, for each, texts to look for in it: parts of it (at its
    /// start, its end, its middle, as views and as texts of their own),
    /// texts that differ from those in one byte, and others. Made from
    /// small alphabets, so that the first byte of what is looked for is
    /// found in many places; with characters of 2, 3 and 4 bytes; with
    /// NUL; and huge ones.
    fn pairs() -> Vec<(Text, Vec<Text>)> {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let alphabets: [&[&str]; 5] = [
            &["a", "b"],
            &["a", "b", "c", "d", "e", "f", "g", " "],
            &["é", "a", "€", "𝄞", "b"],
            &["\0", "a", "\u{1}", "ÿ"],
            &["x"],
        ];
        let mut out = vec![];
        let mut lengths: Vec<usize> = (0..=70).collect();
        lengths.extend([100, 127, 128, 129, 255, 256, 1000, 4096]);
        for alphabet in alphabets {
            for &n in &lengths {
                let s = random(&mut rng, alphabet, n);
                let whole = Text::new(format!("{}{s}{}", "#".repeat(20), "#".repeat(20)));
                let chars = s.chars().count();
                // The text itself, in place or of its own, and as a view.
                let views = [Text::from(s.as_str()), whole.chars_range(20, 20 + chars)];
                let mut needles = vec![];
                for cut in [0, 1, 2, 3, 7, 8, 9, 15, 16, 17, 31, 33, 64] {
                    if cut > chars {
                        continue;
                    }
                    let c: Vec<char> = s.chars().collect();
                    let head: String = c[..cut].iter().collect();
                    let tail: String = c[chars - cut..].iter().collect();
                    let from = (chars - cut) / 2;
                    let mid: String = c[from..from + cut].iter().collect();
                    for part in [head, tail, mid] {
                        needles.push(Text::from(part.as_str()));
                        let mut b = part.clone().into_bytes();
                        if let Some(last) = b.last_mut() {
                            *last ^= 1;
                            if let Ok(t) = String::from_utf8(b) {
                                needles.push(Text::from(t.as_str()));
                            }
                        }
                    }
                }
                // What a view of the text itself gives too.
                needles.push(whole.chars_range(20 + chars / 3, 20 + chars / 2));
                needles.push(Text::from(random(&mut rng, alphabet, 3).as_str()));
                needles.push(Text::from(random(&mut rng, alphabet, 12).as_str()));
                needles.push(Text::from(""));
                needles.push(Text::from(s.as_str()));
                needles.push(Text::from(format!("{s}a").as_str()));
                for v in views {
                    out.push((v, needles.clone()));
                }
            }
        }
        // Huge: a megabyte, what is looked for near its end.
        let big = random(&mut rng, &["a", "b"], 1 << 20);
        let near_end = Text::from(&big[big.len() - 40..]);
        let absent = Text::from(format!("{}c", &big[..30]).as_str());
        out.push((Text::from(big.as_str()), vec![near_end, absent]));
        out
    }

    #[test]
    fn text_eq_in_prom_is_the_rust_one() {
        let Some(prom) = linked() else { return };
        let mut all = texts();
        for (t, needles) in pairs().into_iter().take(400) {
            all.push(t);
            all.extend(needles.into_iter().take(4));
        }
        let mut same = 0;
        for a in &all {
            for b in &all {
                // SAFETY: two texts alive here.
                let (want, got) = unsafe { (rust_text_eq(a, b), (prom.text_eq)(a, b)) };
                assert_eq!(got, want, "{:?} and {:?}", a.as_str(), b.as_str());
                same += want;
            }
        }
        assert!(same > all.len() as i64, "pairs that are the same: {same}");
    }

    #[test]
    fn text_test_in_prom_is_the_rust_one() {
        let Some(prom) = linked() else { return };
        let mut yes = [0; 3];
        let mut pairs_seen = 0;
        let check = |a: &Text, b: &Text, yes: &mut [i64; 3]| {
            for f in 0..3 {
                // SAFETY: two texts alive here.
                let (want, got) = unsafe { (rust_text_test(a, b, f), (prom.text_test)(a, b, f)) };
                assert_eq!(
                    got,
                    want,
                    "test {f} of {:?} and {:?}",
                    a.as_str(),
                    b.as_str()
                );
                yes[f as usize] += want;
            }
        };
        for (t, needles) in pairs() {
            for n in &needles {
                check(&t, n, &mut yes);
                check(n, &t, &mut yes);
                pairs_seen += 2;
            }
        }
        let all = texts();
        for a in &all {
            for b in &all {
                check(a, b, &mut yes);
                pairs_seen += 1;
            }
        }
        assert!(yes.iter().all(|&n| n > 1000), "{yes:?} of {pairs_seen}");
    }

    /// The 24 bytes of a text kept in the value, or its string and that it
    /// is not.
    fn shape(t: &Text) -> (Option<[u64; 2]>, String) {
        (t.words(), t.as_str().to_string())
    }

    #[test]
    fn text_of_int_in_prom_is_the_rust_one() {
        let Some(prom) = linked() else { return };
        let mut ns = vec![0, 1, -1, i64::MAX, i64::MIN, i64::MAX - 1, i64::MIN + 1];
        let mut p: i64 = 1;
        for _ in 0..18 {
            p *= 10;
            ns.extend([p - 1, p, p + 1, -p + 1, -p, -p - 1]);
        }
        let mut rng = Rng(0x2545_f491_4f6c_dd1d);
        for _ in 0..200_000 {
            let bits = rng.below(64) as u32;
            let n = (rng.next() >> (63 - bits.min(62))) as i64;
            ns.push(if rng.below(2) == 0 { n } else { -n });
        }
        for n in ns {
            let mut a = std::mem::MaybeUninit::<Text>::uninit();
            let mut b = std::mem::MaybeUninit::<Text>::uninit();
            // SAFETY: room for a text each; both written, then dropped.
            let (want, got) = unsafe {
                rust_text_of_int(a.as_mut_ptr(), n);
                (prom.text_of_int)(b.as_mut_ptr(), n);
                (a.assume_init(), b.assume_init())
            };
            assert_eq!(shape(&got), shape(&want), "{n}");
            assert_eq!(got.is_shared(), want.is_shared(), "{n}");
        }
    }

    #[test]
    fn integer_of_in_prom_is_the_rust_one() {
        let Some(prom) = linked() else { return };
        let mut ts: Vec<String> = vec![];
        for s in [
            "",
            "-",
            "+",
            "0",
            "-0",
            "+1",
            "00",
            "007",
            " 1",
            "1 ",
            "1_000",
            "1.0",
            "1.5",
            "1e3",
            "--1",
            "1-",
            "٣",
            "１",
            "9223372036854775807",
            "-9223372036854775808",
            "9223372036854775808",
            "-9223372036854775809",
            "999999999999999999",
            "-999999999999999999",
            "1000000000000000000",
            "12345678901234567890",
            "0x10",
            "NaN",
            "inf",
            "a",
            "é1",
            "1é",
        ] {
            ts.push(s.to_string());
        }
        let mut rng = Rng(0xdead_beef_cafe_f00d);
        let digits = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
        let other = ["/", ":", "a", "_", ".", " ", "-", "é", "e"];
        for _ in 0..100_000 {
            let n = rng.below(24);
            let mut s = random(&mut rng, &digits, n);
            if rng.below(3) == 0 {
                s.insert(0, '-');
            }
            if rng.below(4) == 0 && !s.is_empty() {
                let at = rng.below(s.len());
                if s.is_char_boundary(at) {
                    s.insert_str(at, other[rng.below(other.len())]);
                }
            }
            ts.push(s);
        }
        // Optional integers as the layouts make them: the flag after the
        // integer, or before it.
        let shapes: [(u64, u64); 3] = [(8 << 32, 16), (8, 16), (8 << 32, 9)];
        let whole = Text::new(format!("{}{}", "#".repeat(20), ts.concat()));
        let mut at = 20;
        let mut found = 0;
        for s in &ts {
            let n = s.chars().count();
            let view = whole.chars_range(at, at + n);
            at += n;
            for t in [Text::from(s.as_str()), view] {
                assert_eq!(t.as_str(), s);
                for &(shape, size) in &shapes {
                    let (mut a, mut b) = ([0xa5u8; 16], [0x5au8; 16]);
                    // SAFETY: 16 bytes of room each, a text.
                    unsafe {
                        rust_integer_of(a.as_mut_ptr(), &t, shape, size);
                        (prom.integer_of)(b.as_mut_ptr(), &t, shape, size);
                    }
                    let size = size as usize;
                    assert_eq!(b[..size], a[..size], "{s:?}");
                    assert_eq!(b[size..], [0x5au8; 16][size..], "{s:?}: past the value");
                    found += i64::from(a[(shape >> 32) as usize] == 0);
                }
            }
        }
        assert!(found > 100_000, "{found}");
    }

    /// The count of the shared string of `t`, if it is a view.
    fn count_of(t: &Text) -> Option<i64> {
        let data = unsafe { ((t as *const Text as *const u8).add(16) as *const *const i64).read() };
        // SAFETY: a view's string starts with its count.
        (!data.is_null()).then(|| unsafe { data.read() })
    }

    /// Makes the string of the view `t` counted by one thread alone: a
    /// count of 1 (`value::count`), as a string no other thread sees.
    fn make_local(t: &Text) {
        let data = unsafe { ((t as *const Text as *const u8).add(16) as *const *mut i64).read() };
        assert!(!data.is_null());
        // SAFETY: a view's string starts with its count; this test's alone.
        unsafe { data.write(1) };
    }

    /// A text as `k_text_eq` and the tests compare it: its two words when
    /// kept in the value, else its string; and whether it is a view.
    fn whole(t: &Text) -> (Option<[u64; 2]>, String, bool) {
        (t.words(), t.as_str().to_string(), t.is_shared())
    }

    /// Texts of every kind for the texts' operations: [`texts`], parts of
    /// [`pairs`], empty texts, and shared strings of each count: held once
    /// by one thread (1), by several (above 1), shared between threads
    /// (below 0), and never freed (0, constants).
    fn kinds() -> Vec<Text> {
        let mut all = texts();
        for (t, needles) in pairs().into_iter().take(300) {
            all.push(t);
            all.extend(needles.into_iter().take(3));
        }
        let shared = Text::new("a text shared between threads, all ASCII".to_string());
        let plain = Text::new("a text of one thread, é and ü in it".to_string());
        make_local(&plain);
        all.push(plain.clone());
        all.push(plain.clone());
        all.push(shared.clone());
        all.push(Text::constant(
            "a constant text of more than fourteen bytes",
        ));
        all.push(Text::from(""));
        all
    }

    #[test]
    fn concat_in_prom_is_the_rust_one() {
        let Some(prom) = linked() else { return };
        let all = kinds();
        let mut pairs_seen = 0;
        for a in &all {
            for b in all.iter().step_by(3) {
                let (ca, cb) = (count_of(a), count_of(b));
                let mut x = std::mem::MaybeUninit::<Text>::uninit();
                let mut y = std::mem::MaybeUninit::<Text>::uninit();
                // SAFETY: two texts lent, room for one each.
                let (want, got) = unsafe {
                    rust_concat(x.as_mut_ptr(), a, b);
                    (prom.concat)(y.as_mut_ptr(), a, b);
                    (x.assume_init(), y.assume_init())
                };
                assert_eq!(
                    whole(&got),
                    whole(&want),
                    "{:?} + {:?}",
                    a.as_str(),
                    b.as_str()
                );
                drop((want, got));
                assert_eq!((count_of(a), count_of(b)), (ca, cb));
                // Handed over: each side given its own copy.
                let (a1, a2) = (Text::from(a.as_str()), Text::from(a.as_str()));
                let (a1, a2) = if a.is_shared() {
                    (a.clone(), a.clone())
                } else {
                    (a1, a2)
                };
                let (a1, a2) = (
                    std::mem::ManuallyDrop::new(a1),
                    std::mem::ManuallyDrop::new(a2),
                );
                let mut x = std::mem::MaybeUninit::<Text>::uninit();
                let mut y = std::mem::MaybeUninit::<Text>::uninit();
                // SAFETY: the first given, the second lent, room for one.
                let (want, got) = unsafe {
                    rust_concat_take(x.as_mut_ptr(), &*a1, b);
                    (prom.concat_take)(y.as_mut_ptr(), &*a2, b);
                    (x.assume_init(), y.assume_init())
                };
                assert_eq!(
                    whole(&got),
                    whole(&want),
                    "{:?} + {:?}, taken",
                    a.as_str(),
                    b.as_str()
                );
                drop((want, got));
                assert_eq!((count_of(a), count_of(b)), (ca, cb));
                pairs_seen += 1;
            }
        }
        assert!(pairs_seen > 100_000, "{pairs_seen}");
        eprintln!("concat: {} texts, {pairs_seen} pairs", all.len());
    }

    /// `a + b` written where `a` or `b` is (`set a to a + x`, `set b to a +
    /// b`, `set a to a + a`), lent and handed over: the same text as Rust
    /// makes, read before it is written over.
    #[test]
    fn concat_in_place_in_prom_is_the_rust_one() {
        let Some(prom) = linked() else { return };
        let all = kinds();
        let mut seen = 0;
        type Join = unsafe extern "C" fn(*mut Text, *const Text, *const Text);
        // Each of `a` and `b` in the slot where the result goes, or apart;
        // a text in the slot is handed over to the call (the engines do not
        // give it back after).
        let run = |f: Join, a: &Text, b: &Text, into_a: bool, into_b: bool| -> Text {
            let mut slot = std::mem::MaybeUninit::<Text>::uninit();
            let p = slot.as_mut_ptr();
            // SAFETY: the slot holds a text of its own before the call, and
            // the text made after.
            unsafe {
                let held = if into_a { a } else { b };
                std::ptr::write(p, held.clone());
                let x: *const Text = if into_a { p } else { a };
                let y: *const Text = if into_b { p } else { b };
                f(p, x, y);
                slot.assume_init()
            }
        };
        for a in all.iter().step_by(2) {
            for b in all.iter().step_by(5) {
                for (into_a, into_b) in [(true, false), (false, true)] {
                    let want = run(rust_concat, a, b, into_a, into_b);
                    let got = run(prom.concat, a, b, into_a, into_b);
                    assert_eq!(
                        whole(&got),
                        whole(&want),
                        "{:?} + {:?} {into_a}",
                        a.as_str(),
                        b.as_str()
                    );
                    if into_a {
                        let want = run(rust_concat_take, a, b, true, false);
                        let got = run(prom.concat_take, a, b, true, false);
                        assert_eq!(
                            whole(&got),
                            whole(&want),
                            "{:?} + {:?}, taken",
                            a.as_str(),
                            b.as_str()
                        );
                    }
                    seen += 1;
                }
            }
            // `set a to a + a`.
            let want = run(rust_concat, a, a, true, true);
            let got = run(prom.concat, a, a, true, true);
            assert_eq!(whole(&got), whole(&want), "{:?} twice", a.as_str());
        }
        assert!(seen > 100_000, "{seen}");
    }

    /// Texts given back (`k_text_drop`): each text of [`kinds`] copied 1 to
    /// 6 times and the copies given back by prom and by Rust in turn, the
    /// count of its string after each the same as Rust leaves it; then
    /// 200,000 strings of every count made and the last holder given back
    /// by prom (in the value, views, one thread's, shared, never freed,
    /// empty, huge, not ASCII), none left and none freed twice.
    #[test]
    fn text_drop_in_prom_is_the_rust_one() {
        let Some(prom) = linked() else { return };
        let all = kinds();
        let mut drops = 0;
        for t in &all {
            let before = count_of(t);
            for k in 1..=6 {
                let copies: Vec<_> = (0..k).map(|_| t.clone()).collect();
                let mut want = count_of(t);
                for (i, c) in copies.into_iter().enumerate() {
                    let mut c = std::mem::ManuallyDrop::new(c);
                    // SAFETY: a copy of `t`, given back once.
                    unsafe {
                        match i % 2 {
                            0 => (prom.text_drop)(&mut *c),
                            _ => rust_text_drop(&mut *c),
                        }
                    }
                    // One holder less, as `value::count::release` leaves it.
                    want = match want {
                        Some(n) if n > 1 => Some(n - 1),
                        Some(n) if n < -1 => Some(n + 1),
                        other => other,
                    };
                    assert_eq!(count_of(t), want, "{:?} after {i}", t.as_str());
                    drops += 1;
                }
                assert_eq!(count_of(t), before, "{:?}", t.as_str());
            }
        }
        // The last holder, given back by prom: the string freed once.
        let live = crate::value::live::strings();
        let mut rng = Rng(11);
        let big = "ü".repeat(1 << 20);
        for i in 0..200_000usize {
            let s = match i % 5 {
                0 => random(&mut rng, &["a", "é", "語", "😀"], 15 + i % 40),
                1 => random(&mut rng, &["x"], 15 + i % 300),
                2 => "a".repeat(15 + i % 17),
                3 => String::new(),
                _ if i % 1000 == 4 => big.clone(),
                _ => random(&mut rng, &["ab", "c"], 1 + i % 30),
            };
            let t = Text::new(s.clone());
            let held = match i % 3 {
                // One thread's alone: a count of 1.
                0 if t.is_shared() => {
                    make_local(&t);
                    vec![t]
                }
                // Several holders, shared between threads, or a view.
                1 => {
                    let v = t.chars_range(1, s.chars().count().min(40));
                    vec![t, v]
                }
                _ => vec![t.clone(), t],
            };
            for t in held {
                let mut t = std::mem::ManuallyDrop::new(t);
                // SAFETY: each held text given back once.
                unsafe { (prom.text_drop)(&mut *t) };
                drops += 1;
            }
        }
        let constant = Text::constant("a constant text of more than fourteen bytes");
        for _ in 0..1000 {
            let mut t = std::mem::ManuallyDrop::new(constant.clone());
            // SAFETY: a copy given back once; a constant is never freed.
            unsafe { (prom.text_drop)(&mut *t) };
        }
        assert_eq!(
            constant.as_str(),
            "a constant text of more than fourteen bytes"
        );
        assert_eq!(
            crate::value::live::strings(),
            live,
            "strings left or freed twice"
        );
        assert!(drops > 300_000, "{drops}");
        eprintln!("text_drop: {} texts, {drops} drops", all.len());
    }

    /// On arm64 with the large-system extensions, kernel code gives back a
    /// shared string's count with the release order and fences with the
    /// acquire one (`ldaddl`, `dmb ishld`), as Rust does, not with
    /// Cranelift's sequentially consistent `ldaddal` and `dmb ish`
    /// (`tnative::bare`, `Ordered`).
    #[test]
    #[cfg(all(target_arch = "aarch64", target_feature = "lse"))]
    fn text_drop_in_prom_uses_the_orders_written() {
        let Some(f) = crate::selfhost::exported("k_text_drop") else {
            return;
        };
        // SAFETY: the function's code, followed by the other kernel code
        // and the stubs: readable, in words.
        let words: Vec<u32> = (0..256)
            .map(|k| unsafe { (f as *const u32).add(k).read_unaligned() })
            .collect();
        let ret = words
            .iter()
            .rposition(|&w| w == 0xd65f_03c0)
            .expect("a return");
        let code = &words[..=ret];
        assert!(code.contains(&0xf860_0020), "ldaddl x0, x0, [x1]");
        assert!(code.contains(&0xd503_39bf), "dmb ishld");
        assert!(
            !code.iter().any(|&w| w & 0xffe0_fc00 == 0xf8e0_0000),
            "no ldaddal"
        );
        assert!(!code.contains(&0xd503_3bbf), "no dmb ish");
    }

    /// Strings shared between threads, copied and given back on 8 threads
    /// at once, half by prom and half by Rust, 100,000 times each: the
    /// count back where it was, and the last holder, on another thread,
    /// frees it once.
    #[test]
    fn text_drop_in_prom_races_as_rust_does() {
        let Some(prom) = linked() else { return };
        let live = crate::value::live::strings();
        for round in 0..4 {
            let t = Text::new(format!("a string every thread holds, round {round}, é"));
            assert!(t.is_shared());
            let before = count_of(&t);
            std::thread::scope(|sc| {
                for k in 0..8 {
                    let t = &t;
                    sc.spawn(move || {
                        for _ in 0..100_000 {
                            let mut c = std::mem::ManuallyDrop::new(t.clone());
                            // SAFETY: a copy, given back once.
                            unsafe {
                                match k % 2 {
                                    0 => (prom.text_drop)(&mut *c),
                                    _ => rust_text_drop(&mut *c),
                                }
                            }
                        }
                    });
                }
            });
            assert_eq!(count_of(&t), before);
            // Each of 8 threads holds a copy and gives it back, prom giving
            // back the last: it frees the string.
            let copies: Vec<_> = (0..8).map(|_| t.clone()).collect();
            drop(t);
            let freed: isize = std::thread::scope(|sc| {
                let threads: Vec<_> = copies
                    .into_iter()
                    .map(|c| {
                        sc.spawn(move || {
                            let mut t = std::mem::ManuallyDrop::new(c);
                            // SAFETY: this thread's copy, given back once.
                            unsafe { (prom.text_drop)(&mut *t) };
                            crate::value::live::strings()
                        })
                    })
                    .collect();
                threads.into_iter().map(|h| h.join().unwrap()).sum()
            });
            // Freed once, on one of the threads.
            assert_eq!(freed, -1, "round {round}");
        }
        // Made here, freed on the threads.
        assert_eq!(crate::value::live::strings(), live + 4);
    }

    /// Nanoseconds a call of `f` on each of `inputs` takes, the best of 15
    /// rounds of `rounds` passes.
    fn time<T>(inputs: &[T], rounds: usize, mut f: impl FnMut(&T) -> i64) -> f64 {
        let mut best = f64::MAX;
        let mut sink = 0i64;
        for _ in 0..15 {
            let t = std::time::Instant::now();
            for _ in 0..rounds {
                for x in inputs {
                    sink = sink.wrapping_add(f(std::hint::black_box(x)));
                }
            }
            let ns = t.elapsed().as_nanos() as f64 / (rounds * inputs.len()) as f64;
            best = best.min(ns);
        }
        std::hint::black_box(sink);
        best
    }

    /// The speed of each prom kernel function against the Rust one, on
    /// inputs of the kinds programs give them (`cargo test --release --lib
    /// kfns -- --ignored --nocapture`).
    #[test]
    #[ignore = "a measure, not a test"]
    fn kernel_speed() {
        let Some(prom) = linked() else { return };
        // Both called through a pointer, as the engines call them.
        let prom = std::hint::black_box(prom);
        let rust = std::hint::black_box(Kernel {
            text_eq: rust_text_eq,
            text_test: rust_text_test,
            text_of_int: rust_text_of_int,
            integer_of: rust_integer_of,
            concat: rust_concat,
            concat_take: rust_concat_take,
            text_drop: rust_text_drop,
            large_alloc: L::alloc,
            large_free: L::free,
            large_grow: L::grow,
        });
        let mut rng = Rng(7);
        let long = "héllo, a text longer than what is kept in place, wörld! ".repeat(4);
        let whole = Text::new(long.clone());
        let n = long.chars().count();
        let views: Vec<Text> = (0..64)
            .map(|k| {
                let from = rng.below(n / 2);
                whole.chars_range(from, from + 1 + k % 60)
            })
            .collect();
        let consts: Vec<Text> = ["a", "héllo", "text longer", "", "wörld! héllo, a text"]
            .iter()
            .map(|s| Text::from(*s))
            .collect();
        let mut eq_pairs = vec![];
        for v in &views {
            for c in &consts {
                eq_pairs.push((v.clone(), c.clone()));
            }
            eq_pairs.push((v.clone(), v.clone()));
        }
        let kinds: [(&str, Vec<(Text, Text)>); 5] = [
            ("short/short", {
                let words = [
                    "check",
                    "selfhost",
                    "flow",
                    "set",
                    "x",
                    "lower.prom",
                    "E0117",
                ];
                words
                    .iter()
                    .flat_map(|a| words.iter().map(|b| (Text::from(*a), Text::from(*b))))
                    .collect()
            }),
            ("views/consts", eq_pairs.clone()),
            ("line/word", {
                let lines = [
                    "    set x to run same_bytes with p: p wrapping plus k, q: q, n: m",
                    "flow k_text_test a as address and b as address and f as signed 64 bit",
                    "# Whether the `m` bytes at `q` are somewhere in the `n` bytes at `p`",
                ];
                lines
                    .iter()
                    .flat_map(|l| {
                        ["set", "address", "`", "bytes at", "zz", "run same"]
                            .iter()
                            .map(|w| (Text::new(l.to_string()), Text::from(*w)))
                    })
                    .collect()
            }),
            ("4 KB/word", {
                let big = Text::new(random(&mut rng, &["a", "b", "c", " ", "é"], 4096));
                let tail = Text::from(&big.as_str()[big.as_str().len() - 6..]);
                vec![
                    (big.clone(), tail),
                    (big.clone(), Text::from("zz")),
                    (big.clone(), Text::from("abcabc")),
                ]
            }),
            ("a^n b", {
                let a = "a".repeat(1000);
                vec![(
                    Text::new(a.clone()),
                    Text::from(format!("{}b", &a[..40]).as_str()),
                )]
            }),
        ];
        for (name, pairs) in &kinds {
            let rounds = (200_000 / pairs.len()).max(1);
            // SAFETY (all below): texts alive here.
            let r = time(pairs, rounds, |(a, b)| unsafe { (rust.text_eq)(a, b) });
            let p = time(pairs, rounds, |(a, b)| unsafe { (prom.text_eq)(a, b) });
            eprintln!("text_eq       {name:12} rust {r:7.2} ns  prom {p:7.2} ns");
            for (f, fname) in ["starts_with", "ends_with", "contains"].iter().enumerate() {
                let f = f as i64;
                let r = time(pairs, rounds, |(a, b)| unsafe { (rust.text_test)(a, b, f) });
                let p = time(pairs, rounds, |(a, b)| unsafe { (prom.text_test)(a, b, f) });
                eprintln!("{fname:13} {name:12} rust {r:7.2} ns  prom {p:7.2} ns");
            }
        }
        let small: Vec<i64> = (0..1000).map(|k| k * 37 - 500).collect();
        let mid: Vec<i64> = (0..1000).map(|_| rng.next() as i64 >> 24).collect();
        let large: Vec<i64> = (0..1000).map(|_| rng.next() as i64).collect();
        for (name, ns) in [("small", &small), ("mid", &mid), ("large", &large)] {
            let run = |k: &Kernel| {
                time(ns, 200, |&n| {
                    let mut t = std::mem::MaybeUninit::<Text>::uninit();
                    // SAFETY: room for a text, written, then dropped.
                    let t = unsafe {
                        (k.text_of_int)(t.as_mut_ptr(), n);
                        t.assume_init()
                    };
                    t.as_str().len() as i64
                })
            };
            let (r, p) = (run(&rust), run(&prom));
            eprintln!("text_of_int   {name:12} rust {r:7.2} ns  prom {p:7.2} ns");
        }
        let numbers: Vec<Text> = ["0", "42", "-17", "123456789", "-9999999999", "2027", "7"]
            .iter()
            .map(|s| Text::from(*s))
            .collect();
        let others: Vec<Text> = ["abc", "1.5", "", "1_000", "-", "12a"]
            .iter()
            .map(|s| Text::from(*s))
            .chain(views.iter().take(8).cloned())
            .collect();
        for (name, texts) in [("numbers", &numbers), ("others", &others)] {
            let run = |k: &Kernel| {
                time(texts, 20_000, |t| {
                    let mut out = [0u8; 16];
                    // SAFETY: 16 bytes of room, a text.
                    unsafe { (k.integer_of)(out.as_mut_ptr(), t, 8 << 32, 16) };
                    out[0] as i64
                })
            };
            let (r, p) = (run(&rust), run(&prom));
            eprintln!("integer_of    {name:12} rust {r:7.2} ns  prom {p:7.2} ns");
        }
        // Texts made and given back: `a + b` of short texts, of a long
        // one; a part of a text all ASCII, of one with accents.
        let short: Vec<(Text, Text)> = (0..64)
            .map(|k| {
                (
                    Text::from(&"abcdefgh"[..k % 8]),
                    Text::from(&"xyz"[..k % 4]),
                )
            })
            .collect();
        let long_pairs: Vec<(Text, Text)> = views
            .iter()
            .map(|v| (v.clone(), Text::from("abc")))
            .collect();
        for (name, pairs) in [("short", &short), ("views", &long_pairs)] {
            let run = |k: &Kernel| {
                time(pairs, 5_000, |(a, b)| {
                    let mut out = std::mem::MaybeUninit::<Text>::uninit();
                    // SAFETY: two texts, room for one; dropped after.
                    unsafe {
                        (k.concat)(out.as_mut_ptr(), a, b);
                        std::ptr::drop_in_place(out.as_mut_ptr());
                    }
                    0
                })
            };
            let (r, p) = (run(&rust), run(&prom));
            eprintln!("concat + drop {name:12} rust {r:7.2} ns  prom {p:7.2} ns");
        }
        // A text grown in place a byte at a time (`set line to line +
        // "x"`), handed over each time, up to 8 bytes.
        let grow = |k: &Kernel| {
            let x = Text::from("x");
            time(&[0u8], 200_000, |_| {
                let mut slot = std::mem::MaybeUninit::<Text>::new(Text::from(""));
                let p = slot.as_mut_ptr();
                // SAFETY: the text in the slot handed over, the result
                // written back there; dropped after.
                unsafe {
                    for _ in 0..8 {
                        (k.concat_take)(p, p, &x);
                    }
                    std::ptr::drop_in_place(p);
                }
                0
            }) / 8.0
        };
        let (r, p) = (grow(&rust), grow(&prom));
        eprintln!("concat in place, grown     rust {r:7.2} ns  prom {p:7.2} ns");
        let grow_lent = |k: &Kernel| {
            let x = Text::from("x");
            time(&[0u8], 200_000, |_| {
                let mut slot = std::mem::MaybeUninit::<Text>::new(Text::from(""));
                let p = slot.as_mut_ptr();
                // SAFETY: as above; a text kept in the value holds nothing.
                unsafe {
                    for _ in 0..8 {
                        (k.concat)(p, p, &x);
                    }
                    std::ptr::drop_in_place(p);
                }
                0
            }) / 8.0
        };
        let (r, p) = (grow_lent(&rust), grow_lent(&prom));
        eprintln!("concat in place, lent      rust {r:7.2} ns  prom {p:7.2} ns");
        // Texts given back: a view copied and given back (its string
        // shared between threads, as every text's is); the copy of a string
        // of one thread; a string made and given back by its last holder.
        let drop_copy = |k: &Kernel| {
            time(&views, 20_000, |v| {
                let mut c = std::mem::ManuallyDrop::new(v.clone());
                // SAFETY: a copy, given back once.
                unsafe { (k.text_drop)(&mut *c) };
                0
            })
        };
        let (r, p) = (drop_copy(&rust), drop_copy(&prom));
        eprintln!("text_drop     view copied  rust {r:7.2} ns  prom {p:7.2} ns");
        let local = Text::new("a text of one thread, é and ü in it".to_string());
        make_local(&local);
        let drop_local = |k: &Kernel| {
            time(&[&local], 1_000_000, |v| {
                let mut c = std::mem::ManuallyDrop::new((*v).clone());
                // SAFETY: a copy, given back once.
                unsafe { (k.text_drop)(&mut *c) };
                0
            })
        };
        let (r, p) = (drop_local(&rust), drop_local(&prom));
        eprintln!("text_drop     one thread's rust {r:7.2} ns  prom {p:7.2} ns");
        let strings: Vec<String> = (0..64).map(|k| "x".repeat(15 + k)).collect();
        let drop_last = |k: &Kernel| {
            time(&strings, 5_000, |s| {
                let mut t = std::mem::ManuallyDrop::new(Text::new(s.clone()));
                // SAFETY: the last holder, given back once.
                unsafe { (k.text_drop)(&mut *t) };
                0
            })
        };
        let (r, p) = (drop_last(&rust), drop_last(&prom));
        eprintln!("text_drop     made, freed  rust {r:7.2} ns  prom {p:7.2} ns");
    }

    /// What a large block's mapping says of it, and where it is: its
    /// head (length, how many bytes were ever used, how far its pages were
    /// asked to be faulted in ahead).
    #[cfg(all(target_os = "macos", not(miri)))]
    fn large_head(b: *mut u8) -> [usize; 3] {
        // SAFETY: a large block, its mapping 32 bytes before it.
        unsafe {
            let p = b.sub(32) as *const usize;
            assert_eq!(
                p.add(1).read(),
                0x7072_6f6d_6c61_7267,
                "a large block's mark"
            );
            [p.read(), p.add(2).read(), p.add(3).read()]
        }
    }

    /// Whether the `n` bytes at `b` are all zero.
    #[cfg(all(target_os = "macos", not(miri)))]
    fn zeroed(b: *const u8, n: usize) -> bool {
        // SAFETY: as the caller says, `n` bytes at `b`.
        let s = unsafe { std::slice::from_raw_parts(b, n) };
        let (head, words, tail) = unsafe { s.align_to::<u64>() };
        head.iter().all(|&x| x == 0)
            && words.iter().all(|&x| x == 0)
            && tail.iter().all(|&x| x == 0)
    }

    /// The process's addresses in use, in bytes (`task_info`): every large
    /// block's mapping reserves 1 GB or more, so one left mapped shows.
    #[cfg(all(target_os = "macos", not(miri)))]
    #[allow(deprecated)]
    fn addresses_used() -> u64 {
        // SAFETY: the calling task's own basic information, into room of
        // the size given.
        unsafe {
            let mut info: libc::mach_task_basic_info = std::mem::zeroed();
            let mut n = (size_of::<libc::mach_task_basic_info>() / size_of::<libc::natural_t>())
                as libc::mach_msg_type_number_t;
            let r = libc::task_info(
                libc::mach_task_self(),
                libc::MACH_TASK_BASIC_INFO,
                &mut info as *mut _ as libc::task_info_t,
                &mut n,
            );
            assert_eq!(r, 0, "task_info");
            info.virtual_size
        }
    }

    /// One run of a sequence of large blocks made, written, grown and
    /// given back by `k` (its sizes from `seed`), each step checked (the
    /// bytes written kept, those asked zero zero, the head as it must be)
    /// and described: what the differential test compares.
    #[cfg(all(target_os = "macos", not(miri)))]
    fn large_run(k: &Kernel, seed: u64, steps: usize) -> Vec<String> {
        const MB: usize = 1 << 20;
        let mut rng = Rng(seed);
        let mut live: Vec<(*mut u8, usize, u8)> = vec![];
        let mut out = vec![];
        let size_of = |rng: &mut Rng| match rng.below(8) {
            0 => 2 * MB,
            1 => 2 * MB + 1 + rng.below(16384),
            2..=5 => 2 * MB + rng.below(14 * MB),
            6 => 16 * MB + rng.below(48 * MB),
            _ => 64 * MB + rng.below(64 * MB),
        };
        // The bytes a block holds: its mark at its first, last and some
        // middle bytes (what growing must keep).
        let marks = |b: *mut u8, n: usize, m: u8| {
            // SAFETY: `n` bytes at `b`.
            unsafe {
                for at in [0, n / 3, n / 2, n - 1] {
                    *b.add(at) = m;
                }
            }
        };
        // The marks of a block of `n` bytes, those of its first `keep`.
        let check = |b: *mut u8, n: usize, keep: usize, m: u8| {
            // SAFETY: `keep` bytes at `b`.
            unsafe {
                for at in [0, n / 3, n / 2, n - 1] {
                    if at < keep {
                        assert_eq!(*b.add(at), m, "byte {at} of a block of {n} kept");
                    }
                }
            }
        };
        for step in 0..steps {
            let what = if live.is_empty() { 0 } else { rng.below(3) };
            match what {
                0 => {
                    let n = size_of(&mut rng);
                    let zero = rng.below(2) == 0;
                    let from = [0, 4096, n / 2, n][rng.below(4)];
                    // SAFETY: a large block, given back below.
                    let b = unsafe { (k.large_alloc)(n, u64::from(zero), from) };
                    assert!(!b.is_null(), "a block of {n} bytes");
                    if zero {
                        assert!(zeroed(b, n), "step {step}: a block of {n} bytes zeroed");
                    }
                    let m = (step % 250) as u8 + 1;
                    marks(b, n, m);
                    out.push(format!("alloc {n} {zero} {from}: {:?}", large_head(b)));
                    live.push((b, n, m));
                }
                1 => {
                    let i = rng.below(live.len());
                    let (b, n, m) = live[i];
                    // Within the room reserved after each block (1 GB of
                    // addresses): past it, where the system puts mappings
                    // decides (the next test).
                    let new = match rng.below(4) {
                        0 => n + rng.below(MB),
                        1 => n + n / 4,
                        2 => n * 3,
                        _ => n - rng.below(n - 2 * MB + 1),
                    }
                    .min(600 * MB);
                    // SAFETY: a large block of `n` bytes nothing else holds.
                    let nb = unsafe { (k.large_grow)(b, n, new) };
                    assert!(!nb.is_null(), "a block grown to {new} bytes");
                    check(nb, n, n.min(new), m);
                    marks(nb, new, m);
                    out.push(format!(
                        "grow {n} -> {new}: {} {:?}",
                        if nb == b { "in place" } else { "moved" },
                        large_head(nb)
                    ));
                    live[i] = (nb, new, m);
                }
                _ => {
                    let i = rng.below(live.len());
                    let (b, n, m) = live.swap_remove(i);
                    check(b, n, n, m);
                    out.push(format!("free {n}: {:?}", large_head(b)));
                    // SAFETY: a large block nothing holds any more.
                    unsafe { (k.large_free)(b) };
                }
            }
        }
        for (b, n, m) in live {
            check(b, n, n, m);
            // SAFETY: as above.
            unsafe { (k.large_free)(b) };
        }
        out
    }

    /// Large blocks (macOS's: src/typed/mem.rs, `large`) made, grown and
    /// given back by prom and by Rust, the same steps: the same heads, the
    /// same blocks grown in place, the mapping kept reused the same way;
    /// and each run checks that bytes written are kept and blocks asked
    /// zero are. The mapping kept is the process's: another test that
    /// makes a large block meanwhile changes what one run sees, so a run
    /// that differs is made again (at most three times).
    #[test]
    #[cfg(all(target_os = "macos", not(miri)))]
    fn large_blocks_in_prom_are_the_rust_ones() {
        let Some(prom) = linked() else { return };
        let rust = linked_rust();
        for seed in [3, 17, 91, 1234] {
            let mut same = false;
            for _ in 0..3 {
                crate::typed::large_c::drop_kept();
                let r = large_run(&rust, seed, 400);
                crate::typed::large_c::drop_kept();
                let before = addresses_used();
                let p = large_run(&prom, seed, 400);
                crate::typed::large_c::drop_kept();
                // No mapping of prom's left (each is 1 GB of addresses or
                // more, and a run makes a hundred); another test's large
                // blocks, made meanwhile, may hold a few.
                let after = addresses_used();
                assert!(
                    after < before + (8 << 30),
                    "seed {seed}: prom left mappings ({before} -> {after} bytes of addresses)"
                );
                if r == p {
                    same = true;
                    break;
                }
                let at = r.iter().zip(&p).position(|(a, b)| a != b);
                eprintln!("seed {seed}: first difference at {at:?}, run again");
            }
            assert!(same, "seed {seed}: prom's large blocks are not Rust's");
        }
        crate::typed::large_c::drop_kept();
    }

    /// A large block grown past the room reserved after it (1 GB of
    /// addresses): made longer where it is, or moved, its pages moved
    /// or its bytes copied, by prom as by Rust; every byte kept.
    #[test]
    #[cfg(all(target_os = "macos", not(miri)))]
    fn large_blocks_grow_past_their_room_in_prom() {
        let Some(prom) = linked() else { return };
        const MB: usize = 1 << 20;
        for k in [&prom, &linked_rust()] {
            // SAFETY: a large block, grown, given back.
            unsafe {
                let b = (k.large_alloc)(3 * MB, 1, 0);
                for at in (0..3 * MB).step_by(4096) {
                    *b.add(at) = (at / 4096) as u8;
                }
                let nb = (k.large_grow)(b, 3 * MB, 1100 * MB);
                assert!(!nb.is_null());
                for at in (0..3 * MB).step_by(4096) {
                    assert_eq!(*nb.add(at), (at / 4096) as u8);
                }
                let [len, used, _] = large_head(nb);
                assert!(len >= 1100 * MB + 32 && used == 1100 * MB + 32);
                *nb.add(1100 * MB - 1) = 7;
                (k.large_free)(nb);
            }
        }
        crate::typed::large_c::drop_kept();
    }

    /// The Rust kernel, for the tests that compare it with prom's.
    #[cfg(all(target_os = "macos", not(miri)))]
    fn linked_rust() -> Kernel {
        Kernel {
            text_eq: rust_text_eq,
            text_test: rust_text_test,
            text_of_int: rust_text_of_int,
            integer_of: rust_integer_of,
            concat: rust_concat,
            concat_take: rust_concat_take,
            text_drop: rust_text_drop,
            large_alloc: L::alloc,
            large_free: L::free,
            large_grow: L::grow,
        }
    }

    /// The speed of large blocks in prom against Rust: a block made and
    /// given back (the mapping kept, reused: no system call), and grown in
    /// the room after it.
    #[test]
    #[ignore = "a measure, not a test"]
    #[cfg(all(target_os = "macos", not(miri)))]
    fn large_speed() {
        let Some(prom) = linked() else { return };
        let rust = linked_rust();
        let (prom, rust) = (std::hint::black_box(prom), std::hint::black_box(rust));
        const MB: usize = 1 << 20;
        let round = |k: &Kernel| {
            let n = 20_000;
            let t = std::time::Instant::now();
            for i in 0..n {
                // SAFETY: a large block made and given back.
                unsafe {
                    let b = (k.large_alloc)(4 * MB + (i % 7) * 8, 0, 4 * MB);
                    (k.large_free)(std::hint::black_box(b));
                }
            }
            t.elapsed().as_nanos() as f64 / n as f64
        };
        let grow = |k: &Kernel| {
            let n = 20_000;
            // SAFETY: a large block grown in its room, given back.
            unsafe {
                let mut b = (k.large_alloc)(2 * MB, 0, 2 * MB);
                let t = std::time::Instant::now();
                for i in 0..n {
                    let (old, new) = (2 * MB + i * 8, 2 * MB + (i + 1) * 8);
                    b = (k.large_grow)(b, old, new);
                }
                let ns = t.elapsed().as_nanos() as f64 / n as f64;
                (k.large_free)(b);
                ns
            }
        };
        for (name, f) in [
            ("alloc+free", &round as &dyn Fn(&Kernel) -> f64),
            ("grow", &grow),
        ] {
            let mut best = (f64::MAX, f64::MAX);
            for _ in 0..15 {
                crate::typed::large_c::drop_kept();
                best.0 = best.0.min(f(&rust));
                crate::typed::large_c::drop_kept();
                best.1 = best.1.min(f(&prom));
            }
            eprintln!(
                "large {name:12} rust {:7.2} ns  prom {:7.2} ns",
                best.0, best.1
            );
        }
        crate::typed::large_c::drop_kept();
    }
}
