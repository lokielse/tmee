//! Free disk space through TmeeKit (`tmee_volume_available_bytes`).

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::ffi;

/// Bytes available for important writes on the volume holding `path` (which must exist), APFS
/// purgeable space included. `None` when it cannot be read. macOS answers 0 where it cannot tell,
/// so this alone does not say that a disk is full.
pub fn volume_available_bytes(path: &Path) -> Option<u64> {
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `c` is a NUL-terminated string alive for the call; TmeeKit does not keep it.
    let n = unsafe { ffi::tmee_volume_available_bytes(c.as_ptr()) };
    u64::try_from(n).ok()
}
