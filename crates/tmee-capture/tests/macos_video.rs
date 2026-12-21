//! Live macOS screen capture tests. The ignored one needs the Screen Recording permission for the
//! process running it (a granted terminal, or the bundled test runner):
//! `cargo test -p tmee-capture --test macos_video -- --include-ignored`
#![cfg(target_os = "macos")]

use std::time::Duration;

use tmee_capture::macos::{ScreenRecorder, list_capture_targets, media_duration_ms};
use tmee_capture::source::VideoSource;
use tmee_model::VideoTargetKind;

#[test]
fn list_targets_includes_a_display() {
    let targets = list_capture_targets();
    let displays: Vec<_> = targets.iter().filter(|t| t.kind == VideoTargetKind::Display).collect();
    assert!(!displays.is_empty(), "no display listed: {targets:?}");
    for d in displays {
        assert!(d.id != 0 && !d.title.is_empty(), "{d:?}");
    }
}

#[test]
fn media_duration_of_missing_or_invalid_file_is_none() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(media_duration_ms(&dir.path().join("missing.mp4")), None);
    let junk = dir.path().join("junk.mp4");
    std::fs::write(&junk, b"not a movie").unwrap();
    assert_eq!(media_duration_ms(&junk), None);
}

#[test]
fn media_duration_of_real_file() {
    // `say` writes an AAC .m4a without needing any permission: same AVURLAsset path as an mp4.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("speech.m4a");
    let ok = std::process::Command::new("/usr/bin/say")
        .args(["--data-format=aac", "-o"])
        .arg(&path)
        .arg("one two three four five six seven eight")
        .status()
        .expect("run say")
        .success();
    assert!(ok, "say failed");
    let dur = media_duration_ms(&path);
    eprintln!("speech.m4a: {dur:?} ms");
    assert!(dur.is_some_and(|d| (500..20_000).contains(&d)), "duration {dur:?}");
}

#[test]
#[ignore = "needs Screen Recording permission"]
fn records_display_two_seconds() {
    let target = list_capture_targets()
        .into_iter()
        .find(|t| t.kind == VideoTargetKind::Display)
        .expect("a display");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("screen.mp4");
    let mut rec = ScreenRecorder::new(target);
    rec.start(&path).expect("start screen recording");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(rec.failed(), None);
    rec.stop().expect("stop");
    rec.stop().expect("second stop is a no-op");

    let size = std::fs::metadata(&path).expect("screen.mp4 exists").len();
    let dur = media_duration_ms(&path);
    eprintln!("screen.mp4: {size} bytes, {dur:?} ms");
    assert!(size > 10 * 1024, "size {size}");
    assert!(dur.is_some_and(|d| d >= 1500), "duration {dur:?}");
    assert_eq!(rec.recorded_duration_ms(&path), dur);
}
