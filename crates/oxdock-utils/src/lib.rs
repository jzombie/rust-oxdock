#![doc = include_str!("../README.md")]

pub mod diagnostics;
pub mod tar;

/// Canonical lowercase hex over digest bytes: single heap allocation
/// (pre-sized `String` plus `write!`, no per-byte temporaries). Single
/// home for the encoding half of every digest, so the formatting rule
/// cannot drift between streaming hashers, one-shot digests, and tests.
pub fn hex_encode(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Canonical sha256 hex over raw bytes: hash, then [`hex_encode`].
/// Single home for every digest over raw bytes (tarball integrity,
/// script/stdout echo hashes, assert `--hash` comparisons). Callers
/// holding an already-finalized digest use [`hex_encode`] directly.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex_encode(Sha256::digest(bytes))
}

/// Hash a byte stream to `(hex, len)` in one 64 KiB pass with O(1)
/// memory. Both remote ends re-read staged archives through this, so the
/// byte count and the digest cannot drift apart. Callers hashing
/// incremental state instead (sorted tables, running pumps) keep their
/// own feed and use [`hex_encode`] for the tail.
pub fn hash_stream(mut source: impl std::io::Read) -> std::io::Result<(String, u64)> {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    let mut len = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        let n = source.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        len += n as u64;
    }
    Ok((hex_encode(hasher.finalize()), len))
}
