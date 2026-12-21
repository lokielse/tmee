//! AAC encoding through TmeeKit (`tmee_encode_aac`).

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::source::CaptureError;

use super::ffi;

/// AAC bit rate for a track: 96 kbps stereo, 64 kbps mono.
pub fn aac_bitrate(channels: u16) -> u32 {
    if channels >= 2 { 96_000 } else { 64_000 }
}

/// Encodes the 16-bit PCM CAF `src` to an AAC `.m4a` at `dst` (replaced) at `bitrate` bits/s.
/// Synchronous and may take seconds for a long meeting: call it off the main thread.
/// On error no file is left at `dst`.
pub fn encode_aac(src: &Path, dst: &Path, bitrate: u32) -> Result<(), CaptureError> {
    let bad_path = |p: &Path| CaptureError::Other(format!("path contains NUL: {}", p.display()));
    let s = CString::new(src.as_os_str().as_bytes()).map_err(|_| bad_path(src))?;
    let d = CString::new(dst.as_os_str().as_bytes()).map_err(|_| bad_path(dst))?;
    // SAFETY: both are NUL-terminated strings alive for the call; TmeeKit does not keep them.
    let code = unsafe { ffi::tmee_encode_aac(s.as_ptr(), d.as_ptr(), bitrate) };
    if code == ffi::TMEE_OK {
        Ok(())
    } else {
        Err(CaptureError::Other(format!("AAC encode of {} failed (code {code})", src.display())))
    }
}
