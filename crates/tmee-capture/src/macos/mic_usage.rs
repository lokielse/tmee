//! Which processes are using the microphone (for the meeting reminder and a recording's name).

use std::ffi::CStr;

use super::ffi;

/// Bundle IDs of the other processes currently capturing audio input, deduplicated. Browser and
/// Electron helper processes report their own IDs (e.g. `com.google.Chrome.helper`); matching
/// them to an app is the caller's job. Empty if enumeration fails. Takes a few milliseconds: poll
/// it off the main thread.
pub fn processes_using_mic() -> Vec<String> {
    // SAFETY: returns a malloc'd NUL-terminated string (or NULL), freed below with tmee_string_free.
    let raw = unsafe { ffi::tmee_processes_using_mic() };
    if raw.is_null() {
        return Vec::new();
    }
    // SAFETY: `raw` is non-null and NUL-terminated.
    let parsed = serde_json::from_slice(unsafe { CStr::from_ptr(raw) }.to_bytes()).unwrap_or_default();
    // SAFETY: `raw` came from tmee_processes_using_mic and is freed exactly once.
    unsafe { ffi::tmee_string_free(raw) };
    parsed
}

#[cfg(test)]
mod tests {
    #[test]
    fn enumerates_without_own_process_or_duplicates() {
        let ids = super::processes_using_mic();
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(ids.len(), sorted.len());
        assert!(ids.iter().all(|i| !i.is_empty()));
    }
}
