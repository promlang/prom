//! Bytes kept packed in the binary and unpacked the first time they are
//! needed (spec/typed.md §6.67): the parts of the selfhost programs a
//! native `prom` reads only off its usual paths (their trees, the text of
//! their sources, the TIR and registers of their flows). Raw deflate
//! (`miniz_oxide`), after a magic word and the length unpacked, so that
//! bytes that are not packed (the empty files of `prom-stage0`, a build
//! that packs nothing) are told apart and used as they are.

/// What packed bytes start with.
const MAGIC: &[u8; 4] = b"prz\x01";

/// The magic word and the length unpacked.
const HEAD: usize = MAGIC.len() + 8;

/// `bytes` packed: [`MAGIC`], their length (`u64`, little-endian), then
/// raw deflate at the highest level. The same bytes on every machine.
pub fn pack(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEAD + bytes.len() / 2);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(&miniz_oxide::deflate::compress_to_vec(bytes, 10));
    out
}

/// Whether `bytes` are packed ([`pack`]).
pub fn is_packed(bytes: &[u8]) -> bool {
    bytes.len() >= HEAD && bytes.starts_with(MAGIC)
}

/// `bytes` unpacked, in memory aligned to 8 that is kept for the rest of
/// the process (parts of it are used where they are, as in the binary);
/// `bytes` themselves when they are not packed. `None` when they are
/// packed but not whole.
pub fn unpacked(bytes: &'static [u8]) -> Option<&'static [u8]> {
    if !is_packed(bytes) {
        return Some(bytes);
    }
    let mut len = [0; 8];
    len.copy_from_slice(&bytes[MAGIC.len()..HEAD]);
    let n = usize::try_from(u64::from_le_bytes(len)).ok()?;
    let words: &'static mut [u64] = Box::leak(vec![0u64; n.div_ceil(8)].into_boxed_slice());
    // SAFETY: the words' bytes, as many as they have or fewer; any byte
    // is a `u8`, and `u8` needs no alignment.
    let out: &'static mut [u8] =
        unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), n) };
    let got = miniz_oxide::inflate::decompress_slice_iter_to_slice(
        out,
        std::iter::once(&bytes[HEAD..]),
        false,
        true,
    )
    .ok()?;
    (got == n).then_some(&*out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_bytes_unpack_to_themselves() {
        for bytes in [
            vec![],
            b"flow main\n  finish 1\n".to_vec(),
            (0..100_000u32)
                .flat_map(|n| (n % 251).to_le_bytes())
                .collect(),
        ] {
            let packed: &'static [u8] = Box::leak(pack(&bytes).into_boxed_slice());
            assert!(is_packed(packed));
            let back = unpacked(packed).expect("whole");
            assert_eq!(back, &bytes[..]);
            assert_eq!(back.as_ptr().addr() % 8, 0);
            // Cut short, they are refused.
            let cut: &'static [u8] = Box::leak(packed[..packed.len() - 1].into());
            assert!(bytes.is_empty() || unpacked(cut).is_none());
        }
        // Bytes that are not packed are used as they are.
        assert_eq!(unpacked(&[0]), Some(&[0u8][..]));
        assert_eq!(unpacked(&[]), Some(&[][..]));
    }
}
