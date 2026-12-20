#[cfg(target_os = "macos")]
#[test]
fn volume_available_bytes_reads_the_temp_volume() {
    use tmee_capture::macos::volume_available_bytes;
    let dir = tempfile::tempdir().unwrap();
    let free = volume_available_bytes(dir.path()).expect("readable");
    assert!(free > 0, "{free}");
    assert_eq!(volume_available_bytes(&dir.path().join("missing/nowhere")), None);
}
