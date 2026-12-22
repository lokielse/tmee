//! A track whose file can no longer be written. Its own test binary: it lowers the process-wide
//! file size limit (RLIMIT_FSIZE), which would disturb other tests.

use std::time::Duration;

use tmee_capture::caf::{read_caf, read_caf_info};
use tmee_capture::source::FakeAudioSource;
use tmee_core::health::HealthWarning;
use tmee_core::session::{RecordingSession, SessionConfig, SessionDeps, SessionEvent, Sources};
use tmee_model::{AudioPreset, MeetingStatus, TrackKind};
use tmee_store::Library;

/// Files may not grow beyond this; writes past it fail with EFBIG (SIGXFSZ is ignored).
const FILE_LIMIT: u64 = 150_000;

fn limit_file_size(bytes: u64) {
    // SAFETY: plain libc calls with valid arguments.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        let lim = libc::rlimit { rlim_cur: bytes as libc::rlim_t, rlim_max: libc::RLIM_INFINITY };
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &lim), 0);
    }
}

#[test]
fn a_failed_track_writer_is_reported_and_the_other_track_is_still_finalized() {
    let d = tempfile::tempdir().unwrap();
    let l = Library::open(&d.path().join("tmee.sqlite"), &d.path().join("Library")).unwrap();
    // System (48 kHz stereo, 192 KB/s) hits the limit in < 1 s; the mic (8 kHz mono, 16 KB/s) never does.
    // The limit is process-wide. Checkpoint schema migrations first so the WAL
    // does not hit the test limit before the system audio file does.
    rusqlite::Connection::open(d.path().join("tmee.sqlite")).unwrap()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    limit_file_size(FILE_LIMIT);
    let sys = FakeAudioSource::new(TrackKind::System, 48_000, 2, 480, Duration::from_millis(10));
    let mic = FakeAudioSource::new(TrackKind::Mic, 8_000, 1, 80, Duration::from_millis(10));
    let cfg = SessionConfig { folder: l.inbox(), title: "t".into(), preset: AudioPreset::SystemAndMic, video: None };
    let deps = SessionDeps { encoder: Some(std::sync::Arc::new(CopyEncoder)), disk_free: Box::new(|_| u64::MAX), ..SessionDeps::default() };
    let s = RecordingSession::start_with_deps(&l, cfg, Sources { audio: vec![Box::new(sys), Box::new(mic)], video: None }, deps).unwrap();
    let events = s.events();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut reported = false;
    while let Ok(ev) = events.recv_deadline(deadline) {
        if ev == SessionEvent::Health(HealthWarning::TrackWriteFailed(TrackKind::System)) {
            reported = true;
            break;
        }
    }
    assert!(reported, "TrackWriteFailed(System) not emitted");
    std::thread::sleep(Duration::from_millis(300));
    let id = s.stop().expect("a writer failure does not fail the stop");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !matches!(events.recv_deadline(deadline), Ok(SessionEvent::Finalized { .. }) | Err(_)) {}

    let m = l.meeting(&id).unwrap();
    assert_eq!(m.status, MeetingStatus::Ready, "not Failed");
    let tracks = l.tracks(&id).unwrap();
    let file = |k: TrackKind| tracks.iter().find(|t| t.kind == k).map(|t| t.file_name.clone());
    assert_eq!(file(TrackKind::Mic).as_deref(), Some("mic.m4a"), "the healthy track is finalized");
    assert_eq!(file(TrackKind::System).as_deref(), Some("system.caf"), "the failed track keeps its CAF");
    let dir = l.meeting_dir(&id);
    let sys = read_caf(&dir.join("system.caf")).unwrap();
    assert!(sys.samples.len() > 10_000, "the CAF holds the audio up to the failure");
    assert!(read_caf_info(&dir.join("mic.m4a")).unwrap().frames > 4_000);
}

/// "Encodes" by copying (the copy is a CAF, so its duration comes from the header).
struct CopyEncoder;
impl tmee_core::finalize::Encoder for CopyEncoder {
    fn encode(&self, src: &std::path::Path, dst: &std::path::Path, _channels: u16) -> tmee_core::Result<()> {
        std::fs::copy(src, dst)?;
        Ok(())
    }
    fn duration_ms(&self, path: &std::path::Path) -> Option<u64> {
        read_caf_info(path).ok().map(|i| i.duration_ms())
    }
}
