#[cfg(target_os = "macos")]
#[test]
fn volume_available_bytes_reads_the_temp_volume() {
    use tmee_capture::macos::volume_available_bytes;
    let dir = tempfile::tempdir().unwrap();
    // What it says may be 0 where macOS cannot tell (a busy Mac, a volume without purgeable
    // space): `tmee_core::session::disk_free` asks the file system as well.
    volume_available_bytes(dir.path()).expect("readable");
    assert_eq!(volume_available_bytes(&dir.path().join("missing/nowhere")), None);
}
