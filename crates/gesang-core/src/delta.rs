//! Streaming Zstd `ref_prefix` binary delta generator and verifier with bomb protection.

use std::io::{Read, Write};

use sha2::{Digest as _, Sha256};

/// Maximum decompressed output size enforced by [`apply_zstd_delta_streaming`] (256 MiB).
pub const DEFAULT_MAX_DELTA_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_WINDOW_LOG: u32 = 27;
const MIN_WINDOW_LOG: u32 = 17;
const CHUNK_SIZE: usize = 64 * 1024;

/// Errors emitted during Zstd binary delta generation or application.
#[derive(Debug, thiserror::Error)]
pub enum DeltaError {
    /// Underlying I/O or Zstd codec failure.
    #[error("delta I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Decompressed output exceeded the configured bomb-protection limit.
    #[error("delta output exceeded maximum allowed size of {max_bytes} bytes")]
    OutputLimitExceeded {
        /// Configured upper bound in bytes.
        max_bytes: u64,
    },
    /// Final SHA-256 digest of reconstructed bytes did not match `expected_sha256`.
    #[error("delta checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch {
        /// Expected lowercase hex SHA-256.
        expected: String,
        /// Actual computed lowercase hex SHA-256.
        actual: String,
    },
}

fn compute_window_log(old_len: usize, new_len: usize) -> u32 {
    let max_len = old_len.max(new_len).max(1);
    max_len
        .next_power_of_two()
        .trailing_zeros()
        .clamp(MIN_WINDOW_LOG, MAX_WINDOW_LOG)
}

/// Generates a Zstd `ref_prefix` binary delta patch transforming `old_bytes` into `new_bytes`.
pub fn create_zstd_delta(
    old_bytes: &[u8],
    new_bytes: &[u8],
    level: i32,
) -> Result<Vec<u8>, DeltaError> {
    let window_log = compute_window_log(old_bytes.len(), new_bytes.len());
    let mut out = Vec::new();
    let mut encoder = zstd::stream::write::Encoder::with_ref_prefix(&mut out, level, old_bytes)?;
    encoder.window_log(window_log)?;
    encoder.long_distance_matching(true)?;
    encoder.include_checksum(true)?;
    encoder.write_all(new_bytes)?;
    encoder.finish()?;
    Ok(out)
}

/// Streams a Zstd `ref_prefix` delta onto `out_writer`, enforcing `max_output_bytes` and verifying
/// the exact final lowercase hex SHA-256 digest.
pub fn apply_zstd_delta_streaming<R: Read, W: Write>(
    old_bytes: &[u8],
    patch_reader: R,
    out_writer: &mut W,
    expected_sha256: &str,
    max_output_bytes: u64,
) -> Result<u64, DeltaError> {
    let mut decoder = zstd::stream::read::Decoder::with_ref_prefix(
        std::io::BufReader::new(patch_reader),
        old_bytes,
    )?;
    decoder.window_log_max(MAX_WINDOW_LOG)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut total: u64 = 0;

    loop {
        let n = decoder.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_output_bytes {
            return Err(DeltaError::OutputLimitExceeded {
                max_bytes: max_output_bytes,
            });
        }
        hasher.update(&buf[..n]);
        out_writer.write_all(&buf[..n])?;
    }
    out_writer.flush()?;

    let digest = hasher.finalize();
    let mut actual = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut actual, "{b:02x}");
    }
    let expected = expected_sha256.trim().to_ascii_lowercase();
    if actual != expected {
        return Err(DeltaError::ChecksumMismatch { expected, actual });
    }
    Ok(total)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_large_binary_with_small_delta_and_rejects_tamper() {
        let mut old_bin = vec![0u8; 2 * 1024 * 1024];
        for (i, b) in old_bin.iter_mut().enumerate() {
            *b = ((i * 31) ^ (i >> 7)) as u8;
        }
        let mut new_bin = old_bin.clone();
        new_bin[512..524].copy_from_slice(b"GESANG-V2.0!");
        new_bin.extend_from_slice(b"TAIL-MARKER");

        let digest = Sha256::digest(&new_bin);
        let mut expected_sha = String::new();
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut expected_sha, "{b:02x}");
        }

        let patch = create_zstd_delta(&old_bin, &new_bin, 9).unwrap();
        assert!(
            patch.len() < new_bin.len() / 10,
            "expected small delta, got {} vs {}",
            patch.len(),
            new_bin.len()
        );

        let mut reconstructed = Vec::new();
        let written = apply_zstd_delta_streaming(
            &old_bin,
            patch.as_slice(),
            &mut reconstructed,
            &expected_sha,
            DEFAULT_MAX_DELTA_OUTPUT_BYTES,
        )
        .unwrap();
        assert_eq!(written, new_bin.len() as u64);
        assert_eq!(reconstructed, new_bin);

        let mut bad_out = Vec::new();
        let err = apply_zstd_delta_streaming(
            &old_bin,
            patch.as_slice(),
            &mut bad_out,
            "0000000000000000000000000000000000000000000000000000000000000000",
            DEFAULT_MAX_DELTA_OUTPUT_BYTES,
        );
        assert!(matches!(err, Err(DeltaError::ChecksumMismatch { .. })));
    }
}
