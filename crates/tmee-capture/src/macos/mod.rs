pub mod ffi;

/// ABI version of the linked TmeeKit Swift library.
pub fn kit_abi_version() -> u32 {
    // SAFETY: pure function with no arguments or side effects.
    unsafe { ffi::tmee_kit_abi_version() }
}
