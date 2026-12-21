#[cfg(target_os = "macos")]
#[test]
fn kit_abi_version_is_1() {
    assert_eq!(tmee_capture::macos::kit_abi_version(), 1);
}
