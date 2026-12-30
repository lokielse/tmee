//! Multi-track audio player (AVPlayer over an AVMutableComposition) tests.
//!
//! AVPlayer readies its item, advances playback and completes seeks through the main queue, which
//! libtest's main thread never services, so this file has its own harness (`harness = false`): the
//! tests run in order on a worker thread (like the app, which opens the player off the main thread)
//! while the main thread runs `dispatch_main`. Arguments: an optional name filter, `--ignored`,
//! `--include-ignored`; other flags are accepted and ignored.

#[cfg(target_os = "macos")]
mod common;

#[cfg(target_os = "macos")]
mod tests {
    use std::path::{Path, PathBuf};
    use std::thread::sleep;
    use std::time::Duration;

    use tmee_capture::caf::CafWriter;
    use tmee_capture::macos::player::{FRAME_FORMAT, Player, VideoFrame};

    /// (name, ignored, test)
    pub const ALL: &[(&str, bool, fn())] = &[
        ("duration_covers_offset_track", false, duration_covers_offset_track),
        ("screen_uses_its_offset", false, screen_uses_its_offset),
        ("bad_screen_keeps_audio", false, bad_screen_keeps_audio),
        ("pictures_of_the_screen_come_once_each", false, pictures_of_the_screen_come_once_each),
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

    fn screen_uses_its_offset() {
        let dir = tempfile::tempdir().unwrap();
        let audio = silent_caf(dir.path(), "system.caf", 1000);
        // One second of blue frames, generated with ffmpeg -f lavfi -i color=blue:s=64x64:r=5:d=1 -c:v libx264 blue.mp4
        let screen = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blue.mp4");
        let player = Player::open_with_video(&[(audio, 0)], &screen, 750).unwrap();
        assert!(player.has_video());
        assert_near(player.duration_ms(), 1750, "timeline including screen");
        player.seek(1500);
        sleep(Duration::from_millis(300));
        assert_near(player.position_ms(), 1500, "seek beyond audio");
    }

    /// Asks for a picture until there is one, for at most two seconds.
    fn picture(player: &Player) -> Option<VideoFrame> {
        (0..100).find_map(|_| {
            sleep(Duration::from_millis(20));
            player.frame()
        })
    }

    fn pictures_of_the_screen_come_once_each() {
        let dir = tempfile::tempdir().unwrap();
        let audio = silent_caf(dir.path(), "system.caf", 2000);
        let screen = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blue.mp4");
        // The video starts half a second into the recording.
        let player = Player::open_with_video(&[(audio.clone(), 0)], &screen, 500).unwrap();
        player.seek(800);
        let first = picture(&player).expect("a picture while paused");
        assert_eq!((first.size(), first.pixel_format()), ((64, 64), FRAME_FORMAT));
        // Nothing moved: there is nothing new to draw.
        sleep(Duration::from_millis(100));
        assert!(player.frame().is_none());
        // Playing brings more, and each can outlive the player.
        player.play();
        let later = picture(&player).expect("a picture while playing");
        player.pause();
        drop(player);
        assert_eq!(later.size(), (64, 64));

        // Without video there is none.
        let player = Player::open(&[(audio, 0)]).unwrap();
        sleep(Duration::from_millis(100));
        assert!(player.frame().is_none());
    }

    fn bad_screen_keeps_audio() {
        let dir = tempfile::tempdir().unwrap();
        let audio = [(silent_caf(dir.path(), "system.caf", 1000), 0)];
        let screen = dir.path().join("screen.mp4");
        for contents in [None, Some(b"broken")] {
            if let Some(bytes) = contents {
                std::fs::write(&screen, bytes).unwrap();
            }
            let player = Player::open_with_video(&audio, &screen, 750).unwrap();
            assert!(!player.has_video());
            assert_near(player.duration_ms(), 1000, "audio duration");
        }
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
    common::run(tests::ALL)
}

#[cfg(not(target_os = "macos"))]
fn main() {}
