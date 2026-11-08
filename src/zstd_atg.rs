use std::io::{Cursor, Error};
use zstd::bulk::{Compressor, decompress as bulk_decompress};
use zstd::zstd_safe::CParameter;

/// DirectStorage / Microsoft ATG L2/L3 Cache Limit (2^18 = 256 KB)
pub const ZSTD_ATG_WINDOW_LOG: u32 = 18;
const ZSTD_MAGIC_NUMBER: u32 = 0xFD2FB528;

pub struct ZstdAtgCompressor;

impl ZstdAtgCompressor {
    /// Compresses a buffer with WindowLog = 18 and prepends the 4-byte uncompressed length
    /// for instant, single-pass zero-allocation bulk decompression.
    pub fn compress_atg(data: &[u8], level: i32) -> Result<Vec<u8>, Error> {
        if data.is_empty() {
            return Ok(Vec::new());
        }

        let mut compressor = Compressor::new(level.clamp(1, 19))?;
        compressor
            .set_parameter(CParameter::WindowLog(ZSTD_ATG_WINDOW_LOG))
            .map_err(|e| Error::other(e.to_string()))?;

        let compressed = compressor.compress(data)?;

        let mut output = Vec::with_capacity(4 + compressed.len());
        output.extend_from_slice(&(data.len() as u32).to_le_bytes());
        output.extend_from_slice(&compressed);
        Ok(output)
    }

    /// Decompresses an ATG-compressed chunk directly into a single target buffer.
    pub fn decompress_atg(data: &[u8]) -> Result<Vec<u8>, Error> {
        if data.is_empty() {
            return Ok(Vec::new());
        }

        if data.len() >= 4 {
            let prefix = u32::from_le_bytes(data[0..4].try_into().unwrap());

            // If data begins with standard Zstd magic header (0xFD2FB528), decode directly
            if prefix == ZSTD_MAGIC_NUMBER {
                return zstd::stream::decode_all(Cursor::new(data));
            }

            // Otherwise, treat prefix as our 4-byte uncompressed length header
            let orig_len = prefix as usize;
            if orig_len > 0 && orig_len <= 128 * 1024 * 1024 {
                if let Ok(decompressed) = bulk_decompress(&data[4..], orig_len) {
                    return Ok(decompressed);
                }
                // Fallback: decode raw stream stripping the 4-byte prefix so header parsing succeeds
                if let Ok(decompressed) = zstd::stream::decode_all(Cursor::new(&data[4..])) {
                    return Ok(decompressed);
                }
            }
        }

        // Ultimate fallback
        zstd::stream::decode_all(Cursor::new(data))
    }
}
