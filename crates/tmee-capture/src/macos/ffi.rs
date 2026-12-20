//! `extern "C"` declarations mirroring `macos/TmeeKit/Sources/TmeeKit/include/tmeekit.h`.
//! Keep both files in sync.

unsafe extern "C" {
    pub fn tmee_kit_abi_version() -> u32;
}
