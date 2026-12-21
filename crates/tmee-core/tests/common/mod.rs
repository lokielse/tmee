//! Test encoders shared by the integration tests.
#![allow(dead_code)]

use std::path::Path;

use tmee_capture::caf::read_caf_info;
use tmee_core::finalize::Encoder;

/// "Encodes" by copying the bytes; the copy is still a CAF, so its duration comes from the header.
pub struct CopyEncoder;

impl Encoder for CopyEncoder {
    fn encode(&self, src: &Path, dst: &Path, _channels: u16) -> tmee_core::Result<()> {
        std::fs::copy(src, dst)?;
        Ok(())
    }
    fn duration_ms(&self, path: &Path) -> Option<u64> {
        read_caf_info(path).ok().map(|i| i.duration_ms())
    }
}

/// Always fails after leaving a partial output behind.
pub struct FailEncoder;

impl Encoder for FailEncoder {
    fn encode(&self, _src: &Path, dst: &Path, _channels: u16) -> tmee_core::Result<()> {
        std::fs::write(dst, b"partial")?;
        Err(tmee_core::Error::Invalid("encoder exploded".into()))
    }
    fn duration_ms(&self, _path: &Path) -> Option<u64> {
        None
    }
}

/// Writes an output whose duration is half the source's (a truncated encode).
pub struct ShortEncoder;

impl Encoder for ShortEncoder {
    fn encode(&self, _src: &Path, dst: &Path, _channels: u16) -> tmee_core::Result<()> {
        std::fs::write(dst, b"short")?;
        Ok(())
    }
    fn duration_ms(&self, _path: &Path) -> Option<u64> {
        Some(1000)
    }
}
