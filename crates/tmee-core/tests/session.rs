mod common;

use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use tmee_capture::caf::read_caf;
use tmee_capture::source::{AudioSource, CaptureError, FakeAudioSource, VideoSource};
use tmee_core::health::{HealthConfig, HealthWarning};
use tmee_core::session::{RecordingSession, SessionConfig, SessionDeps, SessionEvent, Sources};
use tmee_model::clock::host_time_now_ns;
use tmee_model::{AudioPreset, MeetingId, MeetingStatus, TrackKind, VideoTargetKind};
use tmee_store::Library;

fn lib() -> (tempfile::TempDir, Library) {
    let d = tempfile::tempdir().unwrap();
    let l = Library::open(&d.path().join("tmee.sqlite"), &d.path().join("Library")).unwrap();
    (d, l)
}

fn cfg(l: &Library, video: Option<VideoTargetKind>) -> SessionConfig {
    SessionConfig { folder: l.inbox(), title: "t".into(), preset: AudioPreset::SystemAndMic, video }
}

/// Deps that keep the CAFs as final media (no encoder), so tests can read them after `stop`.
fn caf_deps() -> SessionDeps {
    SessionDeps { encoder: None, ..SessionDeps::default() }
}

fn start_caf(l: &Library, cfg: SessionConfig, sources: Sources) -> tmee_core::Result<RecordingSession> {
    RecordingSession::start_with_deps(l, cfg, sources, caf_deps())
}

/// 10 ms ticks of 480 frames at 48 kHz: real-time rate.
fn fake(kind: TrackKind, channels: u16) -> Box<dyn AudioSource> {
    Box::new(FakeAudioSource::new(kind, 48_000, channels, 480, Duration::from_millis(10)))
}

/// Stops the session. Also returns how many seconds its tracks may have: from what was recorded
/// before the stop to that plus the time the stop took, because sources are stopped one by one.
/// Sleeps can take much longer than asked on a busy machine, so a test compares with this and not
/// with how long it slept.
fn stop_timed(s: RecordingSession) -> (MeetingId, RangeInclusive<f64>) {
    let secs = s.elapsed().as_secs_f64();
    let stopping = Instant::now();
    let id = s.stop().unwrap();
    (id, secs - 0.1..=secs + stopping.elapsed().as_secs_f64() + 0.1)
}

struct FailingVideo;
impl VideoSource for FailingVideo {
    fn start(&mut self, _out: &Path) -> Result<(), CaptureError> {
        Err(CaptureError::PermissionDenied("screen recording".into()))
    }
    fn stop(&mut self) -> Result<(), CaptureError> {
        Ok(())
    }
    fn failed(&self) -> Option<String> {
        None
    }
    fn recorded_duration_ms(&self, _out: &Path) -> Option<u64> {
        None
    }
    fn set_paused(&mut self, _paused: bool) {}
    fn first_frame_host_ns(&self) -> Option<u64> {
        None
    }
}

struct DyingVideo(Arc<AtomicBool>);
impl VideoSource for DyingVideo {
    fn start(&mut self, _out: &Path) -> Result<(), CaptureError> {
        Ok(())
    }
    fn stop(&mut self) -> Result<(), CaptureError> {
        Ok(())
    }
    fn failed(&self) -> Option<String> {
        self.0.load(Ordering::Relaxed).then(|| "window closed".to_string())
    }
    fn recorded_duration_ms(&self, _out: &Path) -> Option<u64> {
        None
    }
    fn set_paused(&mut self, _paused: bool) {}
    fn first_frame_host_ns(&self) -> Option<u64> {
        None
    }
}

/// Creates `out` on start (with content when `write`, empty otherwise) and can die on demand.
/// Its "duration" is 1500 ms for a non-empty file, so no real mp4 is needed. With
/// `first_frame_after`, it reports a first frame that long after `start` (else none). Every
/// `set_paused` call is recorded in `pauses`.
struct FileVideo {
    write: bool,
    /// The duration probe fails (times out) even though the file has content.
    unreadable: bool,
    dead: Arc<AtomicBool>,
    first_frame_after: Option<Duration>,
    started_ns: u64,
    pauses: Arc<Mutex<Vec<bool>>>,
}
impl FileVideo {
    fn new(write: bool, dead: Arc<AtomicBool>) -> Self {
        Self { write, unreadable: false, dead, first_frame_after: None, started_ns: 0, pauses: Arc::default() }
    }
}
impl VideoSource for FileVideo {
    fn start(&mut self, out: &Path) -> Result<(), CaptureError> {
        self.started_ns = host_time_now_ns();
        let bytes: &[u8] = if self.write { b"fake video" } else { b"" };
        std::fs::write(out, bytes).map_err(|e| CaptureError::Other(e.to_string()))
    }
    fn stop(&mut self) -> Result<(), CaptureError> {
        Ok(())
    }
    fn failed(&self) -> Option<String> {
        self.dead.load(Ordering::Relaxed).then(|| "stream stopped".to_string())
    }
    fn recorded_duration_ms(&self, out: &Path) -> Option<u64> {
        if self.unreadable {
            return None;
        }
        std::fs::metadata(out).ok().filter(|m| m.len() > 0).map(|_| 1500)
    }
    fn set_paused(&mut self, paused: bool) {
        self.pauses.lock().unwrap().push(paused);
    }
    fn first_frame_host_ns(&self) -> Option<u64> {
        self.first_frame_after.map(|d| self.started_ns + d.as_nanos() as u64)
    }
}

/// Writes a partial `out`, then fails to start.
struct PartialStartVideo;
impl VideoSource for PartialStartVideo {
    fn start(&mut self, out: &Path) -> Result<(), CaptureError> {
        std::fs::write(out, b"partial").unwrap();
        Err(CaptureError::Other("encoder setup failed".into()))
    }
    fn stop(&mut self) -> Result<(), CaptureError> {
        Ok(())
    }
    fn failed(&self) -> Option<String> {
        None
    }
    fn recorded_duration_ms(&self, out: &Path) -> Option<u64> {
        out.exists().then_some(1500)
    }
    fn set_paused(&mut self, _paused: bool) {}
    fn first_frame_host_ns(&self) -> Option<u64> {
        None
    }
}

fn wait_video_failed(s: &RecordingSession) {
    for _ in 0..50 {
        if s.events().try_iter().any(|e| matches!(e, SessionEvent::VideoFailed(_))) {
            return;
        }
        sleep(Duration::from_millis(100));
    }
    panic!("VideoFailed not emitted");
}

#[test]
fn records_two_tracks() {
    let (_d, l) = lib();
    let s = start_caf(
        &l,
        cfg(&l, None),
        Sources { audio: vec![fake(TrackKind::System, 2), fake(TrackKind::Mic, 1)], video: None },
    )
    .unwrap();
    sleep(Duration::from_secs(1));
    let (id, secs) = stop_timed(s);

    let dir = l.meeting_dir(&id);
    let sys = read_caf(&dir.join("system.caf")).unwrap();
    let mic = read_caf(&dir.join("mic.caf")).unwrap();
    assert!(secs.contains(&(sys.samples.len() as f64 / 96_000.0)), "system frames {} in {secs:?} s", sys.samples.len() / 2);
    assert!(secs.contains(&(mic.samples.len() as f64 / 48_000.0)), "mic frames {} in {secs:?} s", mic.samples.len());

    let tracks = l.tracks(&id).unwrap();
    assert_eq!(tracks.len(), 2);
    let sys_t = tracks.iter().find(|t| t.kind == TrackKind::System).unwrap();
    let mic_t = tracks.iter().find(|t| t.kind == TrackKind::Mic).unwrap();
    assert_eq!((sys_t.file_name.as_str(), sys_t.sample_rate, sys_t.channels), ("system.caf", 48_000, 2));
    assert_eq!((mic_t.file_name.as_str(), mic_t.sample_rate, mic_t.channels), ("mic.caf", 48_000, 1));
    for t in [sys_t, mic_t] {
        assert!((-50..500).contains(&t.start_offset_ms), "offset {}", t.start_offset_ms);
    }

    let m = l.meeting(&id).unwrap();
    assert_eq!(m.status, MeetingStatus::Ready);
    assert!(m.ended_at.is_some());
    assert!(secs.contains(&(m.duration_ms.unwrap() as f64 / 1000.0)));
    assert!(!m.has_video);
}

/// Delays `start` of the wrapped source, simulating a track that begins later.
/// Puts the delay it really took into the last field.
struct DelayedStart(Box<dyn AudioSource>, Duration, Arc<Mutex<Duration>>);
impl AudioSource for DelayedStart {
    fn kind(&self) -> TrackKind {
        self.0.kind()
    }
    fn format(&self) -> (u32, u16) {
        self.0.format()
    }
    fn start(&mut self, bus: tmee_model::bus::FrameBus) -> Result<(), CaptureError> {
        let t = Instant::now();
        sleep(self.1);
        *self.2.lock().unwrap() = t.elapsed();
        self.0.start(bus)
    }
    fn stop(&mut self) -> Result<(), CaptureError> {
        self.0.stop()
    }
}

#[test]
fn start_offsets_reflect_real_start_gap() {
    let (_d, l) = lib();
    let delay = Arc::new(Mutex::new(Duration::ZERO));
    let s = start_caf(
        &l,
        cfg(&l, None),
        Sources { audio: vec![fake(TrackKind::System, 2), Box::new(DelayedStart(fake(TrackKind::Mic, 1), Duration::from_millis(200), delay.clone()))], video: None },
    )
    .unwrap();
    sleep(Duration::from_millis(500));
    let id = s.stop().unwrap();
    let tracks = l.tracks(&id).unwrap();
    let sys = tracks.iter().find(|t| t.kind == TrackKind::System).unwrap().start_offset_ms;
    let mic = tracks.iter().find(|t| t.kind == TrackKind::Mic).unwrap().start_offset_ms;
    assert!((-50..100).contains(&sys), "system offset {sys}");
    let delay = delay.lock().unwrap().as_millis() as i64;
    assert!((mic - sys - delay).abs() <= 100, "mic {mic} vs system {sys}, started {delay} ms later");
}

#[test]
fn emits_track_started() {
    let (_d, l) = lib();
    let s = start_caf(&l, cfg(&l, None), Sources { audio: vec![fake(TrackKind::Mic, 1)], video: None }).unwrap();
    let ev = s.events().recv_timeout(Duration::from_secs(15)).unwrap();
    assert!(matches!(ev, SessionEvent::TrackStarted(TrackKind::Mic)));
    s.stop().unwrap();
}

#[test]
fn media_clock_follows_pause() {
    let (_d, l) = lib();
    let mut s = start_caf(&l, cfg(&l, None), Sources { audio: vec![fake(TrackKind::Mic, 1)], video: None }).unwrap();
    let clock = s.media_clock();
    sleep(Duration::from_millis(200));
    s.pause();
    assert_eq!(clock.media_ms(host_time_now_ns()), None);
    sleep(Duration::from_millis(300));
    s.resume();
    sleep(Duration::from_millis(200));
    let media = clock.media_ms(host_time_now_ns()).expect("running");
    let el = s.elapsed().as_millis() as i64;
    assert!((media - el).abs() <= 50, "media {media} ms vs elapsed {el} ms");
    s.stop().unwrap();
}

#[test]
fn pause_cuts_time() {
    let (_d, l) = lib();
    // Sleeps can take much longer than asked on a busy machine, so the recorded time is compared
    // with the time that really passed: `inner` is certainly recorded, `outer` is the most possible.
    let before_start = Instant::now();
    let mut s = start_caf(&l, cfg(&l, None), Sources { audio: vec![fake(TrackKind::Mic, 1)], video: None }).unwrap();
    let after_start = Instant::now();
    sleep(Duration::from_millis(300));
    let before_pause = Instant::now();
    s.pause();
    let after_pause = Instant::now();
    assert!(s.is_paused());
    sleep(Duration::from_millis(500));
    let before_resume = Instant::now();
    s.resume();
    let after_resume = Instant::now();
    assert!(!s.is_paused());
    sleep(Duration::from_millis(300));
    let before_read = Instant::now();
    let el = s.elapsed();
    let after_read = Instant::now();
    let inner = (before_pause - after_start) + (before_read - after_resume);
    let outer = (after_pause - before_start) + (after_read - before_resume);
    assert!(inner <= el && el <= outer, "elapsed {el:?}, expected {inner:?} to {outer:?}");
    let (id, expected) = stop_timed(s);
    let mic = read_caf(&l.meeting_dir(&id).join("mic.caf")).unwrap();
    let secs = mic.samples.len() as f64 / 48_000.0;
    assert!(expected.contains(&secs), "recorded {secs} s, expected {expected:?}");
}

#[test]
fn slow_subscriber_does_not_block_writer() {
    let (_d, l) = lib();
    let s = start_caf(&l, cfg(&l, None), Sources { audio: vec![fake(TrackKind::Mic, 1)], video: None }).unwrap();
    let bus = s.bus();
    let _slow = bus.subscribe(1); // never read
    sleep(Duration::from_secs(1));
    let dropped = bus.dropped();
    let (id, secs) = stop_timed(s);
    // subscribers: session internals first, then the slow one last.
    assert!(*dropped.last().unwrap() > 0, "slow subscriber should drop: {dropped:?}");
    let mic = read_caf(&l.meeting_dir(&id).join("mic.caf")).unwrap();
    assert!(secs.contains(&(mic.samples.len() as f64 / 48_000.0)), "mic frames {} in {secs:?} s", mic.samples.len());
}

#[test]
fn video_failure_keeps_audio() {
    let (_d, l) = lib();
    let s = start_caf(
        &l,
        cfg(&l, Some(VideoTargetKind::Display)),
        Sources { audio: vec![fake(TrackKind::Mic, 1)], video: Some(Box::new(FailingVideo)) },
    )
    .unwrap();
    let evs: Vec<_> = s.events().try_iter().collect();
    assert!(evs.iter().any(|e| matches!(e, SessionEvent::VideoFailed(m) if m.contains("screen recording"))), "{evs:?}");
    sleep(Duration::from_millis(500));
    let id = s.stop().unwrap();
    let mic = read_caf(&l.meeting_dir(&id).join("mic.caf")).unwrap();
    assert!(mic.samples.len() > 20_000);
    let m = l.meeting(&id).unwrap();
    assert!(!m.has_video);
    assert_eq!(m.status, MeetingStatus::Ready);
}

#[test]
fn video_dying_midway_emits_event_and_audio_continues() {
    let (_d, l) = lib();
    let dead = Arc::new(AtomicBool::new(false));
    let s = start_caf(
        &l,
        cfg(&l, Some(VideoTargetKind::Window)),
        Sources { audio: vec![fake(TrackKind::Mic, 1)], video: Some(Box::new(DyingVideo(dead.clone()))) },
    )
    .unwrap();
    sleep(Duration::from_millis(200));
    dead.store(true, Ordering::Relaxed);
    let mut got = false;
    for _ in 0..50 {
        if s.events().try_iter().any(|e| matches!(e, SessionEvent::VideoFailed(m) if m == "window closed")) {
            got = true;
            break;
        }
        sleep(Duration::from_millis(100));
    }
    assert!(got, "VideoFailed not emitted");
    let id = s.stop().unwrap();
    assert!(read_caf(&l.meeting_dir(&id).join("mic.caf")).unwrap().samples.len() > 5_000);
}

#[test]
fn same_format_tracks_do_not_mix() {
    let (_d, l) = lib();
    // Same rate and channel count; constant-ish content can't be told apart, so use different pitches.
    let sys = FakeAudioSource::new(TrackKind::System, 48_000, 2, 480, Duration::from_millis(10)).with_frequency(440.0);
    let mic = FakeAudioSource::new(TrackKind::Mic, 48_000, 2, 480, Duration::from_millis(10)).with_frequency(1000.0);
    let s = start_caf(&l, cfg(&l, None), Sources { audio: vec![Box::new(sys), Box::new(mic)], video: None }).unwrap();
    sleep(Duration::from_secs(1));
    let (id, recorded) = stop_timed(s);
    let dir = l.meeting_dir(&id);
    for (file, hz) in [("system.caf", 440.0f64), ("mic.caf", 1000.0)] {
        let a = read_caf(&dir.join(file)).unwrap();
        let frames = a.samples.len() / 2;
        assert!(recorded.contains(&(frames as f64 / 48_000.0)), "{file}: {frames} frames in {recorded:?} s");
        // Zero crossings of left channel ~ 2 * hz * seconds; a mixed file would show both pitches.
        let left: Vec<i16> = a.samples.iter().step_by(2).copied().collect();
        let crossings = left.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count() as f64;
        let secs = frames as f64 / 48_000.0;
        assert!((crossings / secs - hz).abs() < hz * 0.05, "{file}: {} Hz", crossings / secs);
    }
}

#[test]
fn video_registers_screen_track_at_stop() {
    let (_d, l) = lib();
    let video = FileVideo::new(true, Arc::new(AtomicBool::new(false)));
    let s = start_caf(
        &l,
        cfg(&l, Some(VideoTargetKind::Display)),
        Sources { audio: vec![fake(TrackKind::Mic, 1)], video: Some(Box::new(video)) },
    )
    .unwrap();
    assert!(l.tracks(s.id()).unwrap().iter().all(|t| t.kind != TrackKind::Screen), "registered before stop");
    sleep(Duration::from_millis(300));
    let id = s.stop().unwrap();
    let m = l.meeting(&id).unwrap();
    assert!(m.has_video);
    assert_eq!(m.status, MeetingStatus::Ready);
    let tracks = l.tracks(&id).unwrap();
    let screen = tracks.iter().find(|t| t.kind == TrackKind::Screen).expect("screen track");
    assert_eq!((screen.file_name.as_str(), screen.sample_rate, screen.channels), ("screen.mp4", 0, 0));
    assert!((-50..500).contains(&screen.start_offset_ms), "offset {}", screen.start_offset_ms);
    assert!(l.meeting_dir(&id).join("screen.mp4").exists());
}

#[test]
fn video_dying_midway_keeps_what_was_recorded() {
    let (_d, l) = lib();
    let dead = Arc::new(AtomicBool::new(false));
    let video = FileVideo::new(true, dead.clone());
    let s = start_caf(
        &l,
        cfg(&l, Some(VideoTargetKind::Window)),
        Sources { audio: vec![fake(TrackKind::Mic, 1)], video: Some(Box::new(video)) },
    )
    .unwrap();
    sleep(Duration::from_millis(200));
    dead.store(true, Ordering::Relaxed);
    wait_video_failed(&s);
    sleep(Duration::from_millis(200)); // audio keeps recording after the video died
    let id = s.stop().unwrap();
    let m = l.meeting(&id).unwrap();
    assert!(m.has_video, "a non-empty screen.mp4 must be kept");
    assert_eq!(m.status, MeetingStatus::Ready);
    let tracks = l.tracks(&id).unwrap();
    assert!(tracks.iter().any(|t| t.kind == TrackKind::Screen && t.file_name == "screen.mp4"), "{tracks:?}");
    assert!(l.meeting_dir(&id).join("screen.mp4").exists());
    assert!(read_caf(&l.meeting_dir(&id).join("mic.caf")).unwrap().samples.len() > 15_000);
}

#[test]
fn video_dying_midway_without_media_drops_video() {
    let (_d, l) = lib();
    let dead = Arc::new(AtomicBool::new(false));
    let video = FileVideo::new(false, dead.clone());
    let s = start_caf(
        &l,
        cfg(&l, Some(VideoTargetKind::Display)),
        Sources { audio: vec![fake(TrackKind::Mic, 1)], video: Some(Box::new(video)) },
    )
    .unwrap();
    sleep(Duration::from_millis(200));
    dead.store(true, Ordering::Relaxed);
    wait_video_failed(&s);
    let id = s.stop().unwrap();
    let m = l.meeting(&id).unwrap();
    assert!(!m.has_video);
    assert_eq!(m.status, MeetingStatus::Ready);
    assert!(l.tracks(&id).unwrap().iter().all(|t| t.kind != TrackKind::Screen));
    assert!(!l.meeting_dir(&id).join("screen.mp4").exists(), "empty screen.mp4 must be deleted");
    assert!(read_caf(&l.meeting_dir(&id).join("mic.caf")).unwrap().samples.len() > 5_000);
}

#[test]
fn screen_offset_is_measured_at_first_video_frame() {
    let (_d, l) = lib();
    let mut video = FileVideo::new(true, Arc::new(AtomicBool::new(false)));
    video.first_frame_after = Some(Duration::from_millis(300));
    let s = start_caf(
        &l,
        cfg(&l, Some(VideoTargetKind::Display)),
        Sources { audio: vec![fake(TrackKind::Mic, 1)], video: Some(Box::new(video)) },
    )
    .unwrap();
    sleep(Duration::from_millis(400));
    let id = s.stop().unwrap();
    let tracks = l.tracks(&id).unwrap();
    let screen = tracks.iter().find(|t| t.kind == TrackKind::Screen).expect("screen track").start_offset_ms;
    assert!((280..420).contains(&screen), "screen offset {screen}, expected ~300 (first frame)");
}

#[test]
fn pause_and_resume_reach_the_video_source() {
    let (_d, l) = lib();
    let video = FileVideo::new(true, Arc::new(AtomicBool::new(false)));
    let pauses = video.pauses.clone();
    let mut s = start_caf(
        &l,
        cfg(&l, Some(VideoTargetKind::Display)),
        Sources { audio: vec![fake(TrackKind::Mic, 1)], video: Some(Box::new(video)) },
    )
    .unwrap();
    s.pause();
    s.pause(); // already paused: not forwarded again
    s.resume();
    s.resume();
    assert_eq!(*pauses.lock().unwrap(), vec![true, false]);
    s.stop().unwrap();
}

#[test]
fn video_start_error_removes_leftover_file() {
    let (_d, l) = lib();
    let s = start_caf(
        &l,
        cfg(&l, Some(VideoTargetKind::Display)),
        Sources { audio: vec![fake(TrackKind::Mic, 1)], video: Some(Box::new(PartialStartVideo)) },
    )
    .unwrap();
    assert!(s.events().try_iter().any(|e| matches!(e, SessionEvent::VideoFailed(m) if m.contains("encoder setup"))));
    let dir = l.meeting_dir(s.id());
    assert!(!dir.join("screen.mp4").exists(), "leftover screen.mp4 after a failed start");
    let id = s.stop().unwrap();
    let m = l.meeting(&id).unwrap();
    assert!(!m.has_video);
    assert!(l.tracks(&id).unwrap().iter().all(|t| t.kind != TrackKind::Screen));
}

/// Never delivers a frame (a tap without permission).
struct SilentSource(TrackKind);
impl AudioSource for SilentSource {
    fn kind(&self) -> TrackKind {
        self.0
    }
    fn format(&self) -> (u32, u16) {
        (48_000, 2)
    }
    fn start(&mut self, _bus: tmee_model::bus::FrameBus) -> Result<(), CaptureError> {
        Ok(())
    }
    fn stop(&mut self) -> Result<(), CaptureError> {
        Ok(())
    }
}

fn wait_for(s: &RecordingSession, want: impl Fn(&SessionEvent) -> bool) -> bool {
    let rx = s.events();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(ev) if want(&ev) => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

#[test]
fn disk_critical_stops_session() {
    let (_d, l) = lib();
    let deps = SessionDeps { disk_free: Box::new(|_| 400_000_000), ..caf_deps() };
    let s = RecordingSession::start_with_deps(&l, cfg(&l, None), Sources { audio: vec![fake(TrackKind::Mic, 1)], video: None }, deps).unwrap();
    let events: Vec<_> = {
        let rx = s.events();
        let mut seen = vec![];
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(5)) {
            let stopped = ev == SessionEvent::Stopped;
            seen.push(ev);
            if stopped {
                break;
            }
        }
        seen
    };
    let health = events.iter().position(|e| *e == SessionEvent::Health(HealthWarning::DiskCritical { free_bytes: 400_000_000 }));
    let stopped = events.iter().position(|e| *e == SessionEvent::Stopped);
    assert!(health.is_some() && stopped.is_some() && health < stopped, "{events:?}");
    let id = s.id().clone();
    let m = l.meeting(&id).unwrap();
    assert_eq!(m.status, MeetingStatus::Ready);
    let mic = read_caf(&l.meeting_dir(&id).join("mic.caf")).unwrap();
    assert!(!mic.samples.is_empty());
    let frozen = s.elapsed();
    sleep(Duration::from_millis(150));
    assert_eq!(s.elapsed(), frozen, "elapsed stops growing after auto-stop");
    // The owner's stop afterwards is harmless and reports the same meeting.
    assert_eq!(s.stop().unwrap(), id);
}

#[test]
fn disk_low_warns_and_keeps_recording() {
    let (_d, l) = lib();
    let deps = SessionDeps { disk_free: Box::new(|_| 1_500_000_000), ..caf_deps() };
    let s = RecordingSession::start_with_deps(&l, cfg(&l, None), Sources { audio: vec![fake(TrackKind::Mic, 1)], video: None }, deps).unwrap();
    assert!(wait_for(&s, |e| *e == SessionEvent::Health(HealthWarning::DiskLow { free_bytes: 1_500_000_000 })));
    assert_eq!(l.meeting(s.id()).unwrap().status, MeetingStatus::Recording);
    s.stop().unwrap();
}

#[test]
fn no_frames_system_is_reported_while_mic_records() {
    let (_d, l) = lib();
    let health = HealthConfig { no_frames_after: Duration::from_millis(300), ..HealthConfig::default() };
    let deps = SessionDeps { health, ..caf_deps() };
    let sources = Sources { audio: vec![fake(TrackKind::Mic, 1), Box::new(SilentSource(TrackKind::System))], video: None };
    let s = RecordingSession::start_with_deps(&l, cfg(&l, None), sources, deps).unwrap();
    assert!(wait_for(&s, |e| *e == SessionEvent::Health(HealthWarning::NoFrames(TrackKind::System))));
    let id = s.stop().unwrap();
    let mic = read_caf(&l.meeting_dir(&id).join("mic.caf")).unwrap();
    assert!(!mic.samples.is_empty());
}

#[test]
fn paused_session_does_not_report_no_frames() {
    let (_d, l) = lib();
    let health = HealthConfig { no_frames_after: Duration::from_millis(300), ..HealthConfig::default() };
    let deps = SessionDeps { health, ..caf_deps() };
    let sources = Sources { audio: vec![fake(TrackKind::Mic, 1), Box::new(SilentSource(TrackKind::System))], video: None };
    let mut s = RecordingSession::start_with_deps(&l, cfg(&l, None), sources, deps).unwrap();
    s.pause();
    sleep(Duration::from_millis(900));
    let rx = s.events();
    while let Ok(ev) = rx.try_recv() {
        assert!(!matches!(ev, SessionEvent::Health(_)), "{ev:?}");
    }
    s.stop().unwrap();
}

/// Copies like `CopyEncoder`, slowly, so the `Finalizing` state is observable.
struct SlowCopyEncoder;
impl tmee_core::finalize::Encoder for SlowCopyEncoder {
    fn encode(&self, src: &Path, dst: &Path, channels: u16) -> tmee_core::Result<()> {
        sleep(Duration::from_millis(300));
        common::CopyEncoder.encode(src, dst, channels)
    }
    fn duration_ms(&self, path: &Path) -> Option<u64> {
        common::CopyEncoder.duration_ms(path)
    }
}

#[test]
fn stop_finalizes_in_background() {
    let (_d, l) = lib();
    let deps = SessionDeps { encoder: Some(Arc::new(SlowCopyEncoder)), ..SessionDeps::default() };
    let sources = Sources { audio: vec![fake(TrackKind::System, 2), fake(TrackKind::Mic, 1)], video: None };
    let s = RecordingSession::start_with_deps(&l, cfg(&l, None), sources, deps).unwrap();
    let events = s.events();
    sleep(Duration::from_millis(500));
    let id = s.stop().unwrap();
    // `stop` returns once the files are closed; encoding is still running.
    assert_eq!(l.meeting(&id).unwrap().status, MeetingStatus::Finalizing);
    let dir = l.meeting_dir(&id);
    assert!(read_caf(&dir.join("mic.caf")).unwrap().samples.len() > 10_000, "CAF is closed and complete at stop");

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut finalized = false;
    while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
        match events.recv_timeout(left) {
            Ok(SessionEvent::Finalized { ok }) => {
                assert!(ok);
                finalized = true;
                break;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert!(finalized, "Finalized not emitted");
    assert_eq!(l.meeting(&id).unwrap().status, MeetingStatus::Ready);
    let mut files: Vec<_> = l.tracks(&id).unwrap().into_iter().map(|t| t.file_name).collect();
    files.sort();
    assert_eq!(files, vec!["mic.m4a", "system.m4a"]);
    assert!(!dir.join("mic.caf").exists() && !dir.join("system.caf").exists());
}

#[test]
fn audio_tracks_are_registered_at_first_frame() {
    let (_d, l) = lib();
    let s = start_caf(&l, cfg(&l, None), Sources { audio: vec![fake(TrackKind::Mic, 1)], video: None }).unwrap();
    assert!(wait_for(&s, |e| *e == SessionEvent::TrackStarted(TrackKind::Mic)));
    // Registered while still recording, so crash recovery knows the real offset.
    let t = l.tracks(s.id()).unwrap();
    assert_eq!(t.len(), 1);
    assert_eq!((t[0].kind, t[0].file_name.as_str(), t[0].sample_rate, t[0].channels), (TrackKind::Mic, "mic.caf", 48_000, 1));
    assert!((-50..500).contains(&t[0].start_offset_ms), "offset {}", t[0].start_offset_ms);
    s.stop().unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn default_deps_encode_to_aac() {
    let (_d, l) = lib();
    let sources = Sources { audio: vec![fake(TrackKind::System, 2), fake(TrackKind::Mic, 1)], video: None };
    let s = RecordingSession::start(&l, cfg(&l, None), sources).unwrap();
    let events = s.events();
    sleep(Duration::from_secs(1));
    let (id, secs) = stop_timed(s);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !matches!(events.recv_deadline(deadline), Ok(SessionEvent::Finalized { .. }) | Err(_)) {}
    assert_eq!(l.meeting(&id).unwrap().status, MeetingStatus::Ready);
    let dir = l.meeting_dir(&id);
    for t in l.tracks(&id).unwrap() {
        assert!(t.file_name.ends_with(".m4a"), "{t:?}");
        let ms = tmee_capture::macos::media_duration_ms(&dir.join(&t.file_name)).unwrap();
        assert!(secs.contains(&(ms as f64 / 1000.0)), "{}: {ms} ms in {secs:?} s", t.file_name);
    }
}

/// Holds the source's bus until the test opens the gate, then starts the inner fake on it.
struct GatedSource {
    inner: Arc<Mutex<FakeAudioSource>>,
    bus: Arc<Mutex<Option<tmee_model::bus::FrameBus>>>,
}
impl AudioSource for GatedSource {
    fn kind(&self) -> TrackKind {
        self.inner.lock().unwrap().kind()
    }
    fn format(&self) -> (u32, u16) {
        self.inner.lock().unwrap().format()
    }
    fn start(&mut self, bus: tmee_model::bus::FrameBus) -> Result<(), CaptureError> {
        *self.bus.lock().unwrap() = Some(bus);
        Ok(())
    }
    fn stop(&mut self) -> Result<(), CaptureError> {
        self.inner.lock().unwrap().stop()
    }
}

#[test]
fn first_frame_registration_failure_is_retried_at_stop() {
    let (d, l) = lib();
    let inner = Arc::new(Mutex::new(FakeAudioSource::new(TrackKind::Mic, 48_000, 1, 480, Duration::from_millis(10))));
    let bus = Arc::new(Mutex::new(None));
    let src = GatedSource { inner: inner.clone(), bus: bus.clone() };
    let s = start_caf(&l, cfg(&l, None), Sources { audio: vec![Box::new(src)], video: None }).unwrap();
    // Another connection holds the write lock, so the first-frame registration fails (busy).
    let blocker = rusqlite::Connection::open(d.path().join("tmee.sqlite")).unwrap();
    blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
    sleep(Duration::from_millis(300));
    let gate = bus.lock().unwrap().clone().unwrap();
    inner.lock().unwrap().start(gate).unwrap();
    let rx = s.events();
    let started = rx.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(started, SessionEvent::TrackStarted(TrackKind::Mic), "TrackStarted is still emitted");
    blocker.execute_batch("ROLLBACK").unwrap();
    assert!(l.tracks(s.id()).unwrap().is_empty(), "registration failed while locked");
    let id = s.stop().unwrap();
    assert_eq!(l.meeting(&id).unwrap().status, MeetingStatus::Ready, "a first-frame store error does not fail the stop");
    let t = l.tracks(&id).unwrap();
    assert_eq!(t.len(), 1);
    // The retry keeps the first frame's offset (~300 ms), not the 0 used for silent tracks.
    assert!((250..600).contains(&t[0].start_offset_ms), "offset {}", t[0].start_offset_ms);
}

/// Real-time 10 ms frames, except that it publishes nothing for `gap` after `gap_after` (a capture
/// restart or Bluetooth profile switch). Like an audio device, it stamps frames with the time of
/// their sound, not of their delivery, so a thread that is woken up late makes no further gaps.
struct GapSource {
    gap_after: Duration,
    gap: Duration,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl GapSource {
    fn new(gap_after: Duration, gap: Duration) -> Self {
        Self { gap_after, gap, stop: Arc::default(), thread: None }
    }
}
impl AudioSource for GapSource {
    fn kind(&self) -> TrackKind {
        TrackKind::Mic
    }
    fn format(&self) -> (u32, u16) {
        (48_000, 1)
    }
    fn start(&mut self, bus: tmee_model::bus::FrameBus) -> Result<(), CaptureError> {
        let (stop, gap_after, gap) = (self.stop.clone(), self.gap_after, self.gap);
        self.thread = Some(std::thread::spawn(move || {
            const TICK: Duration = Duration::from_millis(10);
            let (t0, host0) = (Instant::now(), host_time_now_ns());
            let mut at = Duration::ZERO;
            // When stopped, only the frames that are overdue at that moment are still published.
            let mut end = None;
            loop {
                if end.is_none() && stop.load(Ordering::Relaxed) {
                    end = Some(Instant::now());
                }
                if end.is_some_and(|end| t0 + at >= end) {
                    break;
                }
                if at == gap_after {
                    at += gap;
                    sleep((t0 + at).saturating_duration_since(Instant::now()));
                }
                bus.publish(tmee_model::AudioFrame {
                    track: TrackKind::Mic,
                    host_time_ns: host0 + at.as_nanos() as u64,
                    sample_rate: 48_000,
                    channels: 1,
                    samples: vec![0.25f32; 480].into(),
                });
                at += TICK;
                sleep((t0 + at).saturating_duration_since(Instant::now()));
            }
        }));
        Ok(())
    }
    fn stop(&mut self) -> Result<(), CaptureError> {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        Ok(())
    }
}

#[test]
fn capture_gap_is_filled_with_silence_so_the_track_matches_wall_time() {
    let (_d, l) = lib();
    let src = GapSource::new(Duration::from_millis(300), Duration::from_secs(1));
    let s = start_caf(&l, cfg(&l, None), Sources { audio: vec![Box::new(src)], video: None }).unwrap();
    sleep(Duration::from_millis(1_800));
    let (id, wall_time) = stop_timed(s);
    let mic = read_caf(&l.meeting_dir(&id).join("mic.caf")).unwrap();
    let secs = mic.samples.len() as f64 / 48_000.0;
    assert!(wall_time.contains(&secs), "track {secs} s vs wall time {wall_time:?} s");
    let zeros = mic.samples.iter().filter(|&&v| v == 0).count() as f64 / 48_000.0;
    assert!((zeros - 1.0).abs() <= 0.01, "{zeros} s of silence, expected 1 s");
}

/// Publishes real-time frames of exact zeros (a process tap without the permission).
fn zeros(kind: TrackKind) -> Box<dyn AudioSource> {
    Box::new(FakeAudioSource::new(kind, 48_000, 2, 480, Duration::from_millis(10)).with_amplitude(0.0))
}

#[test]
fn system_digital_silence_while_mic_speaks_reports_blocked() {
    let (_d, l) = lib();
    let health = HealthConfig { blocked_after: Duration::from_millis(500), ..HealthConfig::default() };
    let deps = SessionDeps { health, ..caf_deps() };
    let sources = Sources { audio: vec![zeros(TrackKind::System), fake(TrackKind::Mic, 1)], video: None };
    let s = RecordingSession::start_with_deps(&l, cfg(&l, None), sources, deps).unwrap();
    assert!(wait_for(&s, |e| *e == SessionEvent::Health(HealthWarning::SystemAudioBlocked)));
    let id = s.stop().unwrap();
    assert_eq!(l.meeting(&id).unwrap().status, MeetingStatus::Ready);
}

#[test]
fn real_system_audio_is_not_reported_blocked() {
    let (_d, l) = lib();
    let health = HealthConfig { blocked_after: Duration::from_millis(300), ..HealthConfig::default() };
    let deps = SessionDeps { health, ..caf_deps() };
    let sources = Sources { audio: vec![fake(TrackKind::System, 2), fake(TrackKind::Mic, 1)], video: None };
    let s = RecordingSession::start_with_deps(&l, cfg(&l, None), sources, deps).unwrap();
    sleep(Duration::from_millis(900));
    let evs: Vec<_> = s.events().try_iter().collect();
    assert!(!evs.iter().any(|e| matches!(e, SessionEvent::Health(_))), "{evs:?}");
    s.stop().unwrap();
}

/// Declares 48 kHz but publishes 44.1 kHz frames: the writer drops them all.
struct WrongRateSource(FakeAudioSource);
impl AudioSource for WrongRateSource {
    fn kind(&self) -> TrackKind {
        TrackKind::Mic
    }
    fn format(&self) -> (u32, u16) {
        (48_000, 1)
    }
    fn start(&mut self, bus: tmee_model::bus::FrameBus) -> Result<(), CaptureError> {
        self.0.start(bus)
    }
    fn stop(&mut self) -> Result<(), CaptureError> {
        self.0.stop()
    }
}

#[test]
fn frames_lost_before_the_file_are_reported_once() {
    let (_d, l) = lib();
    let mic = WrongRateSource(FakeAudioSource::new(TrackKind::Mic, 44_100, 1, 441, Duration::from_millis(10)));
    let sources = Sources { audio: vec![fake(TrackKind::System, 2), Box::new(mic)], video: None };
    let s = start_caf(&l, cfg(&l, None), sources).unwrap();
    assert!(wait_for(&s, |e| *e == SessionEvent::Health(HealthWarning::FramesDropped(TrackKind::Mic))));
    sleep(Duration::from_millis(400));
    assert!(!s.events().try_iter().any(|e| e == SessionEvent::Health(HealthWarning::FramesDropped(TrackKind::Mic))), "reported once");
    s.stop().unwrap();
}

/// `start` fails like a device that is gone.
struct FailingStart(TrackKind);
impl AudioSource for FailingStart {
    fn kind(&self) -> TrackKind {
        self.0
    }
    fn format(&self) -> (u32, u16) {
        (48_000, 1)
    }
    fn start(&mut self, _bus: tmee_model::bus::FrameBus) -> Result<(), CaptureError> {
        Err(CaptureError::DeviceUnavailable("headset is off".into()))
    }
    fn stop(&mut self) -> Result<(), CaptureError> {
        Ok(())
    }
}

#[test]
fn one_failed_audio_source_keeps_recording_the_other() {
    let (_d, l) = lib();
    let health = HealthConfig { no_frames_after: Duration::from_millis(300), ..HealthConfig::default() };
    let deps = SessionDeps { health, ..caf_deps() };
    let sources = Sources { audio: vec![fake(TrackKind::System, 2), Box::new(FailingStart(TrackKind::Mic))], video: None };
    let s = RecordingSession::start_with_deps(&l, cfg(&l, None), sources, deps).unwrap();
    let evs: Vec<_> = s.events().try_iter().collect();
    assert!(
        evs.iter().any(|e| matches!(e, SessionEvent::SourceFailed(TrackKind::Mic, r) if r.contains("headset is off"))),
        "{evs:?}"
    );
    sleep(Duration::from_millis(700));
    let evs: Vec<_> = s.events().try_iter().collect();
    assert!(!evs.contains(&SessionEvent::Health(HealthWarning::NoFrames(TrackKind::Mic))), "a failed source is not expected: {evs:?}");
    let id = s.stop().unwrap();
    let dir = l.meeting_dir(&id);
    assert!(read_caf(&dir.join("system.caf")).unwrap().samples.len() > 40_000);
    assert!(!dir.join("mic.caf").exists(), "no empty file for the failed source");
    let kinds: Vec<_> = l.tracks(&id).unwrap().into_iter().map(|t| t.kind).collect();
    assert_eq!(kinds, vec![TrackKind::System]);
    assert_eq!(l.meeting(&id).unwrap().status, MeetingStatus::Ready);
}

#[test]
fn failed_start_leaves_no_meeting_behind() {
    let (_d, l) = lib();
    let sources = Sources { audio: vec![Box::new(FailingStart(TrackKind::Mic))], video: None };
    let err = start_caf(&l, cfg(&l, None), sources).err().expect("no audio source started");
    assert!(matches!(err, tmee_core::Error::Capture(CaptureError::DeviceUnavailable(_))), "{err}");
    assert!(l.list_meetings(None).unwrap().is_empty(), "no Failed meeting row");
    let meetings = std::fs::read_dir(l.meeting_dir(&tmee_model::MeetingId::new()).parent().unwrap()).unwrap().count();
    assert_eq!(meetings, 0, "no meeting directory");
}

#[test]
fn unreadable_video_is_kept_as_partial_not_deleted() {
    let (_d, l) = lib();
    let mut video = FileVideo::new(true, Arc::new(AtomicBool::new(false)));
    video.unreadable = true;
    video.first_frame_after = Some(Duration::from_millis(50));
    let s = start_caf(
        &l,
        cfg(&l, Some(VideoTargetKind::Display)),
        Sources { audio: vec![fake(TrackKind::Mic, 1)], video: Some(Box::new(video)) },
    )
    .unwrap();
    sleep(Duration::from_millis(400));
    let id = s.stop().unwrap();
    let dir = l.meeting_dir(&id);
    assert!(!dir.join("screen.mp4").exists());
    assert_eq!(std::fs::read(dir.join("screen.partial.mp4")).unwrap(), b"fake video", "never deleted at stop");
    let m = l.meeting(&id).unwrap();
    assert!(!m.has_video);
    assert_eq!(m.status, MeetingStatus::Ready);
    assert!(l.tracks(&id).unwrap().iter().all(|t| t.kind != TrackKind::Screen), "a partial video is not registered");
}

#[test]
fn screen_track_is_registered_at_its_first_frame() {
    let (_d, l) = lib();
    let mut video = FileVideo::new(true, Arc::new(AtomicBool::new(false)));
    video.first_frame_after = Some(Duration::from_millis(200));
    let s = start_caf(
        &l,
        cfg(&l, Some(VideoTargetKind::Display)),
        Sources { audio: vec![fake(TrackKind::Mic, 1)], video: Some(Box::new(video)) },
    )
    .unwrap();
    // Registered while recording, so crash recovery knows the real offset. Writing it can wait for
    // the disk.
    let deadline = Instant::now() + Duration::from_secs(10);
    let screen = loop {
        let tracks = l.tracks(s.id()).unwrap();
        if let Some(t) = tracks.iter().find(|t| t.kind == TrackKind::Screen) {
            break t.start_offset_ms;
        }
        assert!(Instant::now() < deadline, "screen registered before stop");
        sleep(Duration::from_millis(20));
    };
    assert!((180..320).contains(&screen), "offset {screen}");
    let id = s.stop().unwrap();
    let screens = l.tracks(&id).unwrap().into_iter().filter(|t| t.kind == TrackKind::Screen).count();
    assert_eq!(screens, 1);
}

#[test]
fn default_disk_probe_reads_the_volume() {
    let dir = tempfile::tempdir().unwrap();
    let free = tmee_core::session::disk_free(dir.path());
    assert!(free > 0 && free < u64::MAX, "{free}");
}
