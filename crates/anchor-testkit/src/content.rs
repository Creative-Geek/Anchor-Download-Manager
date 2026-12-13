//! Deterministic content: every byte of a test file is a pure function of
//! `(seed, offset)`, so any file (even multi-GiB) can be verified by streaming,
//! and the first wrong offset is reported. No reference file is ever stored.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

/// Verification and generation work in windows of this size.
pub const CHUNK: usize = 1 << 20;

/// SplitMix64 finalizer.
pub fn splitmix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The byte at offset `i` of the stream identified by `seed`.
pub fn byte_at(seed: u64, i: u64) -> u8 {
    splitmix64(seed ^ (i / 8)).to_le_bytes()[(i % 8) as usize]
}

/// Fill `buf` with the stream bytes starting at offset `start`.
/// Always equal to calling [`byte_at`] per byte, but much faster.
pub fn fill(seed: u64, start: u64, buf: &mut [u8]) {
    let mut idx = 0usize;
    while idx < buf.len() {
        let off = start + idx as u64;
        let word = splitmix64(seed ^ (off / 8)).to_le_bytes();
        let k = (off % 8) as usize;
        let n = (8 - k).min(buf.len() - idx);
        buf[idx..idx + n].copy_from_slice(&word[k..k + n]);
        idx += n;
    }
}

/// Offset (absolute, not relative to `data`) of the first byte of `data` that
/// differs from the stream, assuming `data` begins at stream offset `start`.
pub fn first_mismatch(seed: u64, start: u64, data: &[u8]) -> Option<u64> {
    let mut want = vec![0u8; data.len().min(CHUNK)];
    for (n, window) in data.chunks(CHUNK).enumerate() {
        let off = start + (n * CHUNK) as u64;
        let expected = &mut want[..window.len()];
        fill(seed, off, expected);
        if let Some(i) = window.iter().zip(expected.iter()).position(|(a, b)| a != b) {
            return Some(off + i as u64);
        }
    }
    None
}

#[derive(Debug, thiserror::Error)]
pub enum VerifyError {
    #[error("i/o error while verifying: {0}")]
    Io(#[from] io::Error),
    #[error("wrong length: expected {expected} bytes, found {actual}")]
    WrongLength { expected: u64, actual: u64 },
    #[error("content mismatch at offset {offset}")]
    Mismatch { offset: u64 },
}

/// Stream `path` and check it is exactly the first `len` bytes of the `seed` stream.
pub fn verify_file(path: &Path, seed: u64, len: u64) -> Result<(), VerifyError> {
    let mut file = File::open(path)?;
    let actual = file.metadata()?.len();
    if actual != len {
        return Err(VerifyError::WrongLength {
            expected: len,
            actual,
        });
    }
    let mut buf = vec![0u8; CHUNK];
    let mut pos = 0u64;
    while pos < len {
        let n = (len - pos).min(CHUNK as u64) as usize;
        file.read_exact(&mut buf[..n])?;
        if let Some(offset) = first_mismatch(seed, pos, &buf[..n]) {
            return Err(VerifyError::Mismatch { offset });
        }
        pos += n as u64;
    }
    Ok(())
}

/// Write the first `len` bytes of the `seed` stream to `path` (for tests that need a file on disk).
pub fn generate_file(path: &Path, seed: u64, len: u64) -> io::Result<()> {
    let mut file = File::create(path)?;
    let mut buf = vec![0u8; CHUNK];
    let mut pos = 0u64;
    while pos < len {
        let n = (len - pos).min(CHUNK as u64) as usize;
        fill(seed, pos, &mut buf[..n]);
        file.write_all(&buf[..n])?;
        pos += n as u64;
    }
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_matches_byte_at_for_aligned_and_unaligned_windows() {
        for seed in [0u64, 7, u64::MAX] {
            for start in [0u64, 1, 7, 8, 9, 1_000_003] {
                for len in [0usize, 1, 7, 8, 9, 100, 4099] {
                    let mut buf = vec![0u8; len];
                    fill(seed, start, &mut buf);
                    for (i, b) in buf.iter().enumerate() {
                        assert_eq!(
                            *b,
                            byte_at(seed, start + i as u64),
                            "seed={seed} start={start} i={i}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn content_is_deterministic_and_seed_sensitive() {
        let mut a = vec![0u8; 256];
        let mut b = vec![0u8; 256];
        fill(1, 0, &mut a);
        fill(1, 0, &mut b);
        assert_eq!(a, b);
        fill(2, 0, &mut b);
        assert_ne!(a, b);
    }

    #[test]
    fn first_mismatch_reports_absolute_offset() {
        let mut data = vec![0u8; 100];
        fill(5, 1000, &mut data);
        assert_eq!(first_mismatch(5, 1000, &data), None);
        data[37] ^= 0xFF;
        assert_eq!(first_mismatch(5, 1000, &data), Some(1037));
    }

    #[test]
    fn verify_file_accepts_correct_file_including_empty_and_unaligned() {
        let dir = tempfile::tempdir().unwrap();
        for len in [0u64, 1, 8, CHUNK as u64, CHUNK as u64 + 13] {
            let p = dir.path().join(format!("f{len}"));
            generate_file(&p, 42, len).unwrap();
            verify_file(&p, 42, len).unwrap();
        }
    }

    /// M0 exit test: verify_file catches a single flipped byte and names its offset.
    #[test]
    fn verify_file_catches_flipped_byte_at_exact_offset() {
        let dir = tempfile::tempdir().unwrap();
        let len = CHUNK as u64 + 13;
        // first byte, a mid-chunk byte, the last byte of chunk 1, the first byte of chunk 2, the very last byte
        for offset in [0u64, 700_001, CHUNK as u64 - 1, CHUNK as u64, len - 1] {
            let p = dir.path().join(format!("flip{offset}"));
            generate_file(&p, 9, len).unwrap();
            let mut bytes = std::fs::read(&p).unwrap();
            bytes[offset as usize] ^= 0x01;
            std::fs::write(&p, bytes).unwrap();
            match verify_file(&p, 9, len) {
                Err(VerifyError::Mismatch { offset: got }) => assert_eq!(got, offset),
                other => panic!("expected Mismatch at {offset}, got {other:?}"),
            }
        }
    }

    #[test]
    fn verify_file_rejects_wrong_length() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("short");
        generate_file(&p, 3, 1000).unwrap();
        assert!(matches!(
            verify_file(&p, 3, 1001),
            Err(VerifyError::WrongLength {
                expected: 1001,
                actual: 1000
            })
        ));
    }
}
