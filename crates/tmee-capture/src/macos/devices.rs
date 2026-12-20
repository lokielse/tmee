//! Audio input devices for the mic picker.

use std::ffi::CStr;

use serde::Deserialize;

use super::ffi;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct InputDevice {
    pub uid: String,
    pub name: String,
    /// Transport is Bluetooth Classic or Bluetooth LE.
    pub is_bluetooth: bool,
    /// Current system default input.
    pub is_default: bool,
}

/// Every Core Audio device with input streams. Empty if enumeration fails.
pub fn list_input_devices() -> Vec<InputDevice> {
    // SAFETY: returns a malloc'd NUL-terminated string (or NULL), freed below with tmee_string_free.
    let raw = unsafe { ffi::tmee_list_input_devices() };
    if raw.is_null() {
        return Vec::new();
    }
    // SAFETY: `raw` is non-null and NUL-terminated.
    let parsed = serde_json::from_slice(unsafe { CStr::from_ptr(raw) }.to_bytes()).unwrap_or_default();
    // SAFETY: `raw` came from tmee_list_input_devices and is freed exactly once.
    unsafe { ffi::tmee_string_free(raw) };
    parsed
}
