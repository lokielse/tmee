//! Multi-track audio player (AVPlayer over an AVMutableComposition) tests.
//!
//! AVPlayer readies its item, advances playback and completes seeks through the main queue, which
//! libtest's main thread never services, so this file has its own harness (`harness = false`): the
//! tests run in order on a worker thread (like the app, which opens the player off the main thread)
//! while the main thread runs `dispatch_main`. Arguments: an optional name filter, `--ignored`,
//! `--include-ignored`; other flags are accepted and ignored.

#[cfg(target_os = "macos")]
mod tests {
    use std::path::{Path, PathBuf};
    use std::thread::sleep;
    use std::time::Duration;

    use tmee_capture::caf::CafWriter;
    use tmee_capture::macos::player::Player;

    /// (name, ignored, test)
    pub const ALL: &[(&str, bool, fn())] = &[
        ("duration_covers_offset_track", false, duration_covers_offset_track),
        ("seek_sets_position", false, seek_sets_position),
        ("negative_offset_starts_at_zero", false, negative_offset_starts_at_zero),
        ("play_advances_and_pause_stops", false, play_advances_and_pause_stops),
        ("missing_file_is_an_error", false, missing_file_is_an_error),
    ];

    /// `Player` moves to the thread that drives it.
    const _: fn() = || {
        fn assert_send<T: Send>() {}
        assert_send::<Player>();
    };

    /// Writes `ms` of silence as a 48 kHz mono CAF named `name` in `dir`.
    fn silent_caf(dir: &Path, name: &str, ms: u32) -> PathBuf {
        let path = dir.join(name);
        let mut w = CafWriter::create(&path, 48_000, 1).expect("create caf");
        w.write_f32(&vec![0.0; (48 * ms) as usize]).expect("write caf");
        w.finish().expect("finish caf");
        path
    }

    fn assert_near(actual: i64, expected: i64, what: &str) {
        assert!((actual - expected).abs() <= 30, "{what}: expected {expected} ± 30, got {actual}");
    }

    fn duration_covers_offset_track() {
        let dir = tempfile::tempdir().unwrap();
        let a = silent_caf(dir.path(), "a.caf", 2000);
        let b = silent_caf(dir.path(), "b.caf", 1000);
        let player = Player::open(&[(a, 0), (b, 1500)]).expect("open");
        assert_near(player.duration_ms(), 2500, "duration");
        assert!(!player.is_playing());
        assert_near(player.position_ms(), 0, "initial position");
    }

    fn seek_sets_position() {
        let dir = tempfile::tempdir().unwrap();
        let a = silent_caf(dir.path(), "a.caf", 2000);
        let player = Player::open(&[(a, 0)]).expect("open");
        player.seek(1200);
        assert_near(player.position_ms(), 1200, "position right after seek");
        sleep(Duration::from_millis(300));
        assert_near(player.position_ms(), 1200, "position after the seek settled");
        assert!(!player.is_playing());
    }

    fn negative_offset_starts_at_zero() {
        let dir = tempfile::tempdir().unwrap();
        let a = silent_caf(dir.path(), "a.caf", 1000);
        let player = Player::open(&[(a, -500)]).expect("open");
        assert_near(player.duration_ms(), 1000, "duration");
    }

    fn play_advances_and_pause_stops() {
        let dir = tempfile::tempdir().unwrap();
        let a = silent_caf(dir.path(), "a.caf", 3000);
        let player = Player::open(&[(a, 0)]).expect("open");
        player.set_rate(2.0);
        player.play();
        assert!(player.is_playing());
        sleep(Duration::from_millis(500));
        player.pause();
        assert!(!player.is_playing());
        let pos = player.position_ms();
        // 500 ms at 2x is ~1000 ms of media; allow for start-up latency.
        assert!((400..=1300).contains(&pos), "position after playing 500 ms at 2x: {pos}");
        sleep(Duration::from_millis(200));
        // The pause lands a few samples late; anything more means it kept playing.
        assert!((player.position_ms() - pos).abs() <= 10, "position moved while paused: {pos} → {}", player.position_ms());
    }

    fn missing_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let a = silent_caf(dir.path(), "a.caf", 1000);
        let err = Player::open(&[(a, 0), (dir.path().join("missing.caf"), 0)]).expect_err("missing file must fail");
        assert!(err.contains("missing.caf"), "error should name the file: {err:?}");
        assert!(Player::open(&[]).is_err(), "no tracks must fail");
        let junk = dir.path().join("junk.caf");
        std::fs::write(&junk, b"not audio").unwrap();
        assert!(Player::open(&[(junk, 0)]).is_err(), "an unreadable file must fail");
    }
}

#[cfg(target_os = "macos")]
fn main() {
    use std::panic::catch_unwind;

    unsafe extern "C" {
        fn dispatch_main() -> !;
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let only_ignored = args.iter().any(|a| a == "--ignored");
    let include_ignored = args.iter().any(|a| a == "--include-ignored");
    let filter = args.iter().find(|a| !a.starts_with('-')).cloned();

    std::thread::spawn(move || {
        let selected: Vec<_> = tests::ALL.iter().filter(|(name, _, _)| filter.as_ref().is_none_or(|f| name.contains(f.as_str()))).collect();
        println!("\nrunning {} tests", selected.len());
        let (mut passed, mut failed, mut ignored) = (0, Vec::new(), 0);
        for (name, is_ignored, test) in selected {
            if (*is_ignored && !include_ignored && !only_ignored) || (!is_ignored && only_ignored) {
                println!("test {name} ... ignored");
                ignored += 1;
            } else if catch_unwind(test).is_ok() {
                println!("test {name} ... ok");
                passed += 1;
            } else {
                println!("test {name} ... FAILED");
                failed.push(*name);
            }
        }
        let result = if failed.is_empty() { "ok" } else { "FAILED" };
        if !failed.is_empty() {
            println!("\nfailures:\n    {}", failed.join("\n    "));
        }
        println!("\ntest result: {result}. {passed} passed; {} failed; {ignored} ignored\n", failed.len());
        std::process::exit(if failed.is_empty() { 0 } else { 101 });
    });
    // SAFETY: services the main queue for AVPlayer; the worker thread exits the process when the
    // tests are done.
    unsafe { dispatch_main() }
}

#[cfg(not(target_os = "macos"))]
fn main() {}
