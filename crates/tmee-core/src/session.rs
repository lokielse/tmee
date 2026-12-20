//! Recording session: owns the meeting, the sources, one writer per audio track and the pause state.
//!
//! Clock rule: the session clock starts at `host_time_now_ns()` captured in `start` immediately
//! before the audio sources are started (the same host clock capture stamps frames with), so it
//! does not depend on which track's frame arrives first. A track's `start_offset_ms` is its first
//! frame's host time relative to that instant; a small negative value is allowed. Tracks that never
//! produced a frame are registered at stop with offset 0.
//!
//! Video rule: the screen track is registered at stop. Its `start_offset_ms` is the session-clock
//! offset of the video's first written frame (the MP4's time zero, `first_frame_host_ns`), falling
//! back to the instant right before the video source started. Pause/resume also pause the video,
//! which cuts the paused time from the file like the audio writers do. A video that failed midway is still kept if it has a
//! playable duration (`VideoSource::recorded_duration_ms` > 0); otherwise its file is deleted and
//! the meeting is marked as having no video. A video failure never stops audio.
//!
//! Health rule: the monitor thread feeds a `HealthMonitor` (RMS and frame counts from the frames it
//! receives, free disk space every 10 s) and emits `SessionEvent::Health`. On `DiskCritical` it
//! emits that event, then a helper thread stops the session through the normal shutdown path
//! (files finalized, status `Ready`) and emits `SessionEvent::Stopped`; the owner's `stop()` after
//! that returns the same outcome. While paused nothing is evaluated.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use tmee_capture::source::{AudioSource, CaptureError, VideoSource};
use tmee_capture::writer::TrackWriter;
use tmee_model::bus::FrameBus;
use tmee_model::clock::host_time_now_ns;
use tmee_model::{AudioPreset, FolderId, MeetingId, MeetingStatus, TrackKind, VideoTargetKind};
use tmee_store::{Library, NewMeeting, TrackRecord};

use crate::clock::SessionClock;
use crate::health::{HealthConfig, HealthMonitor, HealthWarning};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("store: {0}")]
    Store(#[from] tmee_store::Error),
    #[error("capture: {0}")]
    Capture(#[from] CaptureError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub folder: FolderId,
    pub title: String,
    pub preset: AudioPreset,
    pub video: Option<VideoTargetKind>,
}

pub struct Sources {
    pub audio: Vec<Box<dyn AudioSource>>,
    pub video: Option<Box<dyn VideoSource>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    /// The video source failed to start or died later; audio is unaffected.
    VideoFailed(String),
    /// The first audio frame of this track arrived.
    TrackStarted(TrackKind),
    /// A health rule fired (each warning once until its condition clears).
    Health(HealthWarning),
    /// The session stopped itself (disk critical); files are finalized. Not sent for a plain `stop()`.
    Stopped,
}

/// Injectable environment of a session; `Default` is the production setup.
pub struct SessionDeps {
    /// Free bytes on the volume holding the given meeting directory.
    pub disk_free: Box<dyn Fn(&Path) -> u64 + Send>,
    pub health: HealthConfig,
}

impl Default for SessionDeps {
    fn default() -> Self {
        Self { disk_free: Box::new(statvfs_free), health: HealthConfig::default() }
    }
}

/// Free space available to unprivileged users; `u64::MAX` when it cannot be read (never a false alarm).
fn statvfs_free(path: &Path) -> u64 {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return u64::MAX };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `st` is a properly sized out parameter.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Ordering::Relaxed) {
            eprintln!("tmee: cannot read free disk space of {}: {}; disk protection is off", path.display(), std::io::Error::last_os_error());
        }
        return u64::MAX;
    }
    (st.f_bavail as u64).saturating_mul(st.f_frsize as u64)
}

/// Pause sync, health polling and video checks run at most this often.
const HOUSEKEEPING_EVERY: Duration = Duration::from_millis(100);
const DISK_CHECK_EVERY: Duration = Duration::from_secs(10);

/// Writer queue length in messages, sized so that it holds at least 30 s of audio. Capture
/// callbacks may be as small as 128 frames (Core Audio often uses 128-512), so the capacity
/// assumes that minimum message size: bigger messages only lengthen the queue beyond 30 s.
/// Never below 64 messages.
pub fn writer_queue_capacity(sample_rate: u32) -> usize {
    const ASSUMED_FRAMES_PER_MESSAGE: usize = 128;
    const SECONDS: usize = 30;
    (SECONDS * sample_rate as usize / ASSUMED_FRAMES_PER_MESSAGE).max(64)
}

const VIDEO_POLL: Duration = Duration::from_millis(50);
const SCREEN_FILE: &str = "screen.mp4";

type SharedVideo = Arc<Mutex<Box<dyn VideoSource>>>;

struct TrackPlan {
    file_name: &'static str,
    sample_rate: u32,
    channels: u16,
}

struct MonitorResult {
    registered: Vec<TrackKind>,
    errors: Vec<tmee_store::Error>,
}

struct Inner {
    lib: Library,
    id: MeetingId,
    bus: FrameBus,
    events_tx: Sender<SessionEvent>,
    events_rx: Receiver<SessionEvent>,
    plans: HashMap<TrackKind, TrackPlan>,
    writers: Vec<(TrackKind, TrackWriter)>,
    sources: Vec<Box<dyn AudioSource>>,
    video: Option<SharedVideo>,
    /// Set once the monitor and sources are about to start.
    clock: Option<SessionClock>,
    /// Session-clock offset of the video start: the screen offset when no first-frame time is known.
    video_offset_ms: i64,
    monitor_stop: Arc<AtomicBool>,
    monitor: Option<JoinHandle<MonitorResult>>,
    started: Instant,
    paused_total: Duration,
    paused_since: Option<Instant>,
    paused_flag: Arc<AtomicBool>,
    /// Recorded time frozen at shutdown.
    final_elapsed: Option<Duration>,
    done: bool,
    /// Result of the first shutdown, returned again by later calls.
    outcome: Option<std::result::Result<MeetingId, String>>,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn file_name(kind: TrackKind) -> Option<&'static str> {
    match kind {
        TrackKind::System => Some("system.caf"),
        TrackKind::Mic => Some("mic.caf"),
        TrackKind::Screen => None,
    }
}

pub struct RecordingSession {
    id: MeetingId,
    bus: FrameBus,
    events_rx: Receiver<SessionEvent>,
    inner: Arc<Mutex<Inner>>,
}

impl RecordingSession {
    pub fn start(lib: &Library, cfg: SessionConfig, sources: Sources) -> Result<RecordingSession> {
        Self::start_with_deps(lib, cfg, sources, SessionDeps::default())
    }

    pub fn start_with_deps(lib: &Library, cfg: SessionConfig, sources: Sources, deps: SessionDeps) -> Result<RecordingSession> {
        // Validate before touching the library.
        let mut plans = HashMap::new();
        for s in &sources.audio {
            let kind = s.kind();
            let file_name = file_name(kind).ok_or_else(|| Error::Invalid(format!("{kind:?} is not an audio track")))?;
            let (sample_rate, channels) = s.format();
            if plans.insert(kind, TrackPlan { file_name, sample_rate, channels }).is_some() {
                return Err(Error::Invalid(format!("duplicate {kind:?} source")));
            }
        }

        let video_kind = cfg.video.filter(|_| sources.video.is_some());
        let meeting = lib.create_meeting(NewMeeting {
            folder: cfg.folder,
            title: cfg.title,
            started_at: now_ms(),
            audio_preset: cfg.preset,
            video: video_kind,
        })?;
        let id = meeting.id;
        let dir = lib.meeting_dir(&id);
        let bus = FrameBus::new();
        let (events_tx, events_rx) = unbounded();

        let self_slot: Arc<OnceLock<Weak<Mutex<Inner>>>> = Arc::new(OnceLock::new());
        let mut s = Inner {
            lib: lib.clone(),
            id: id.clone(),
            bus: bus.clone(),
            events_tx,
            events_rx,
            plans,
            writers: Vec::new(),
            sources: Vec::new(),
            video: None,
            clock: None,
            video_offset_ms: 0,
            monitor_stop: Arc::new(AtomicBool::new(false)),
            monitor: None,
            started: Instant::now(),
            paused_total: Duration::ZERO,
            paused_since: None,
            paused_flag: Arc::new(AtomicBool::new(false)),
            final_elapsed: None,
            done: false,
            outcome: None,
        };

        // Any failure from here on tears down what exists and marks the meeting failed.
        let setup = (|| -> Result<()> {
            let mut kinds: Vec<_> = s.plans.keys().copied().collect();
            kinds.sort_by_key(|k| k.as_str());
            // Subscribers, in order: one writer per track, then the monitor.
            for kind in &kinds {
                let p = &s.plans[kind];
                let rx = bus.subscribe_track(writer_queue_capacity(p.sample_rate), *kind);
                let w = TrackWriter::start(&dir.join(p.file_name), p.sample_rate, p.channels, rx)?;
                s.writers.push((*kind, w));
            }
            let max_rate = s.plans.values().map(|p| p.sample_rate).max().unwrap_or(48_000);
            let mon_rx = bus.subscribe(writer_queue_capacity(max_rate));
            s.video = sources.video.map(|v| Arc::new(Mutex::new(v)));
            // Captured right before the monitor and sources start (writers, the slow part, are ready).
            let clock = SessionClock::new(host_time_now_ns());
            s.clock = Some(clock);
            let ctx = MonitorCtx {
                clock,
                lib: s.lib.clone(),
                id: s.id.clone(),
                rx: mon_rx,
                events: s.events_tx.clone(),
                stop: s.monitor_stop.clone(),
                video: s.video.clone(),
                plans: s.plans.iter().map(|(k, p)| (*k, (p.file_name, p.sample_rate, p.channels))).collect(),
                dir: dir.clone(),
                deps,
                paused: s.paused_flag.clone(),
                self_slot: self_slot.clone(),
            };
            s.monitor = Some(std::thread::Builder::new().name("tmee-session-monitor".into()).spawn(move || monitor(ctx))?);
            s.started = Instant::now();
            for mut src in sources.audio {
                if let Err(e) = src.start(bus.clone()) {
                    let _ = src.stop(); // release anything a partial start acquired
                    return Err(e.into());
                }
                s.sources.push(src);
            }
            Ok(())
        })();
        if let Err(e) = setup {
            let _ = s.teardown();
            s.done = true;
            let _ = s.lib.set_status(&s.id, MeetingStatus::Failed);
            return Err(e);
        }

        // Video starts last so it can never delay audio; its failure only costs the video.
        if let Some(v) = s.video.clone() {
            let out = dir.join(SCREEN_FILE);
            if let Some(clock) = s.clock {
                s.video_offset_ms = clock.offset_ms(host_time_now_ns());
            }
            let res = v.lock().unwrap_or_else(|p| p.into_inner()).start(&out);
            if let Err(e) = res {
                s.video = None;
                let _ = std::fs::remove_file(&out); // whatever a partial start left behind
                let _ = s.lib.clear_video(&s.id);
                let _ = s.events_tx.send(SessionEvent::VideoFailed(e.to_string()));
            }
        }
        let (id, bus, events_rx) = (s.id.clone(), s.bus.clone(), s.events_rx.clone());
        let inner = Arc::new(Mutex::new(s));
        let _ = self_slot.set(Arc::downgrade(&inner));
        Ok(RecordingSession { id, bus, events_rx, inner })
    }

    pub fn id(&self) -> &MeetingId {
        &self.id
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn pause(&mut self) {
        self.inner().pause();
    }

    pub fn resume(&mut self) {
        self.inner().resume();
    }

    pub fn is_paused(&self) -> bool {
        self.inner().paused_since.is_some()
    }

    /// Recorded time: wall time since start minus time spent paused.
    pub fn elapsed(&self) -> Duration {
        self.inner().elapsed()
    }

    pub fn bus(&self) -> FrameBus {
        self.bus.clone()
    }

    pub fn events(&self) -> Receiver<SessionEvent> {
        self.events_rx.clone()
    }

    /// Stops sources, closes the track files and marks the meeting finished.
    /// An I/O failure in a track writer still finishes everything else, then marks the meeting
    /// `Failed` and returns the error (the files written so far stay on disk).
    /// After the session stopped itself (`SessionEvent::Stopped`) this returns that outcome.
    pub fn stop(self) -> Result<MeetingId> {
        self.inner().shutdown()
    }
}

impl Drop for RecordingSession {
    /// A session dropped without `stop` still closes its files and finishes the meeting.
    fn drop(&mut self) {
        let mut g = self.inner();
        if !g.done {
            let _ = g.shutdown();
        }
    }
}

impl Inner {
    fn pause(&mut self) {
        if self.paused_since.is_none() && !self.done {
            self.paused_since = Some(Instant::now());
            self.paused_flag.store(true, Ordering::Release);
            for (_, w) in &self.writers {
                w.set_paused(true);
            }
            self.set_video_paused(true);
        }
    }

    fn resume(&mut self) {
        if self.done {
            return;
        }
        if let Some(since) = self.paused_since.take() {
            self.paused_flag.store(false, Ordering::Release);
            self.paused_total += since.elapsed();
            for (_, w) in &self.writers {
                w.set_paused(false);
            }
            self.set_video_paused(false);
        }
    }

    fn set_video_paused(&self, paused: bool) {
        if let Some(v) = &self.video {
            v.lock().unwrap_or_else(|p| p.into_inner()).set_paused(paused);
        }
    }

    fn elapsed(&self) -> Duration {
        if let Some(d) = self.final_elapsed {
            return d;
        }
        let paused = self.paused_total + self.paused_since.map(|s| s.elapsed()).unwrap_or_default();
        self.started.elapsed().saturating_sub(paused)
    }

    fn shutdown(&mut self) -> Result<MeetingId> {
        if let Some(o) = &self.outcome {
            return o.clone().map_err(Error::Invalid);
        }
        let r = self.shutdown_once();
        self.outcome = Some(r.as_ref().map(|id| id.clone()).map_err(|e| e.to_string()));
        r
    }

    fn shutdown_once(&mut self) -> Result<MeetingId> {
        let duration = self.elapsed();
        self.final_elapsed = Some(duration);
        self.done = true;
        let (writer_err, store_errs) = self.teardown();
        // Keep going after a failure so the meeting is always finished; report the first error.
        let mut errs: Vec<Error> = writer_err.into_iter().map(Error::Io).collect();
        errs.extend(store_errs.into_iter().map(Error::from));
        if let Err(e) = self.lib.finish_meeting(&self.id, now_ms(), duration.as_millis() as u64) {
            errs.push(e.into());
        }
        if errs.is_empty() {
            let r = self
                .lib
                .set_status(&self.id, MeetingStatus::Finalizing)
                .map_err(Error::from)
                .and_then(|_| after_stop(&self.lib, &self.id));
            if let Err(e) = r {
                errs.push(e);
            }
        }
        match errs.into_iter().next() {
            None => Ok(self.id.clone()),
            Some(e) => {
                let _ = self.lib.set_status(&self.id, MeetingStatus::Failed);
                Err(e)
            }
        }
    }

    /// Stops everything, registers tracks that never got a frame and keeps or drops the video.
    /// Idempotent.
    fn teardown(&mut self) -> (Option<std::io::Error>, Vec<tmee_store::Error>) {
        for src in &mut self.sources {
            let _ = src.stop();
        }
        self.sources.clear();
        // Stopped video: `Some(start_offset_ms)` to keep it (playable duration > 0), `None` to drop it.
        let video = self.video.take().map(|v| {
            let mut g = v.lock().unwrap_or_else(|p| p.into_inner());
            let _ = g.stop();
            let out = self.lib.meeting_dir(&self.id).join(SCREEN_FILE);
            let playable = g.recorded_duration_ms(&out).is_some_and(|d| d > 0) && out.exists();
            let first = g.first_frame_host_ns().zip(self.clock).map(|(ns, c)| c.offset_ms(ns));
            playable.then(|| first.unwrap_or(self.video_offset_ms))
        });
        self.monitor_stop.store(true, Ordering::Release);
        let mut res = match self.monitor.take().map(|h| h.join()) {
            Some(Ok(r)) => r,
            Some(Err(_)) => {
                eprintln!("tmee: session monitor thread panicked");
                MonitorResult { registered: vec![], errors: vec![] }
            }
            None => MonitorResult { registered: vec![], errors: vec![] },
        };
        // The store is the source of truth for what is registered (the monitor may have died midway).
        match self.lib.tracks(&self.id) {
            Ok(t) => res.registered.extend(t.into_iter().map(|t| t.kind)),
            Err(e) => res.errors.push(e),
        }
        let mut writer_err = None;
        for (_, w) in self.writers.drain(..) {
            if let Err(e) = w.stop() {
                writer_err.get_or_insert(e);
            }
        }
        for (kind, p) in &self.plans {
            if !res.registered.contains(kind) {
                let r = self.lib.add_track(
                    &self.id,
                    TrackRecord { kind: *kind, file_name: p.file_name.into(), start_offset_ms: 0, sample_rate: p.sample_rate, channels: p.channels },
                );
                match r {
                    Ok(()) => res.registered.push(*kind),
                    Err(e) => res.errors.push(e),
                }
            }
        }
        match video {
            Some(Some(start_offset_ms)) if !res.registered.contains(&TrackKind::Screen) => {
                let rec = TrackRecord {
                    kind: TrackKind::Screen,
                    file_name: SCREEN_FILE.into(),
                    start_offset_ms,
                    sample_rate: 0,
                    channels: 0,
                };
                if let Err(e) = self.lib.add_track(&self.id, rec) {
                    res.errors.push(e);
                }
            }
            Some(None) => {
                let _ = std::fs::remove_file(self.lib.meeting_dir(&self.id).join(SCREEN_FILE));
                if let Err(e) = self.lib.clear_video(&self.id) {
                    res.errors.push(e);
                }
            }
            _ => {}
        }
        (writer_err, res.errors)
    }
}

/// Seam for Task 8: the finalizer takes over here (transcode, then `Ready`).
/// Until it exists the `.caf` files are the final media and the meeting is ready immediately.
fn after_stop(lib: &Library, id: &MeetingId) -> Result<()> {
    lib.set_status(id, MeetingStatus::Ready)?;
    Ok(())
}

struct MonitorCtx {
    clock: SessionClock,
    lib: Library,
    id: MeetingId,
    rx: Receiver<tmee_model::AudioFrame>,
    events: Sender<SessionEvent>,
    stop: Arc<AtomicBool>,
    video: Option<SharedVideo>,
    plans: HashMap<TrackKind, (&'static str, u32, u16)>,
    dir: std::path::PathBuf,
    deps: SessionDeps,
    paused: Arc<AtomicBool>,
    /// Filled once the session is shared; lets the monitor ask it to stop itself.
    self_slot: Arc<OnceLock<Weak<Mutex<Inner>>>>,
}

fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

/// Stops the session from its own helper thread (the monitor cannot join itself).
fn spawn_auto_stop(session: Arc<Mutex<Inner>>) {
    let spawned = std::thread::Builder::new().name("tmee-session-autostop".into()).spawn(move || {
        let mut g = session.lock().unwrap_or_else(|p| p.into_inner());
        if !g.done {
            let _ = g.shutdown();
            let _ = g.events_tx.send(SessionEvent::Stopped);
        }
    });
    if let Err(e) = spawned {
        eprintln!("tmee: cannot start auto-stop thread: {e}");
    }
}

/// Watches the bus: registers each track on its first frame, runs the health rules,
/// and reports a video source that died after starting.
fn monitor(ctx: MonitorCtx) -> MonitorResult {
    let mut out = MonitorResult { registered: vec![], errors: vec![] };
    let mut video_reported = false;
    let origin = Instant::now();
    let mut health = HealthMonitor::new(ctx.deps.health.clone());
    for kind in ctx.plans.keys() {
        health.expect(*kind, Duration::ZERO);
    }
    let mut next_disk = Duration::ZERO;
    let mut next_housekeeping = Duration::ZERO;
    let mut was_paused = false;
    let mut auto_stop_wanted = false;
    let mut auto_stop_started = false;

    let on_frame = |f: tmee_model::AudioFrame, out: &mut MonitorResult, health: &mut HealthMonitor| {
        let frames = (f.samples.len() / f.channels.max(1) as usize) as u64;
        health.observe(f.track, rms(&f.samples), frames, origin.elapsed());
        if out.registered.contains(&f.track) {
            return;
        }
        let Some(&(file_name, sample_rate, channels)) = ctx.plans.get(&f.track) else { return };
        let rec = TrackRecord {
            kind: f.track,
            file_name: file_name.into(),
            start_offset_ms: ctx.clock.offset_ms(f.host_time_ns),
            sample_rate,
            channels,
        };
        match ctx.lib.add_track(&ctx.id, rec) {
            Ok(()) => {
                out.registered.push(f.track);
                let _ = ctx.events.send(SessionEvent::TrackStarted(f.track));
            }
            Err(e) => out.errors.push(e),
        }
    };
    loop {
        if ctx.stop.load(Ordering::Acquire) {
            while let Ok(f) = ctx.rx.try_recv() {
                on_frame(f, &mut out, &mut health);
            }
            return out;
        }
        match ctx.rx.recv_timeout(VIDEO_POLL) {
            Ok(f) => on_frame(f, &mut out, &mut health),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return out,
        }

        let now = origin.elapsed();
        if now < next_housekeeping {
            continue;
        }
        next_housekeeping = now + HOUSEKEEPING_EVERY;
        let paused = ctx.paused.load(Ordering::Acquire);
        if paused != was_paused {
            was_paused = paused;
            if paused {
                health.pause(now);
            } else {
                health.resume(now);
            }
        }
        if now >= next_disk {
            next_disk = now + DISK_CHECK_EVERY;
            health.observe_disk((ctx.deps.disk_free)(&ctx.dir), now);
        }
        for w in health.poll(now) {
            let critical = matches!(w, HealthWarning::DiskCritical { .. });
            let _ = ctx.events.send(SessionEvent::Health(w));
            auto_stop_wanted |= critical;
        }
        if auto_stop_wanted && !auto_stop_started {
            // The session may not be shared yet during `start`; retry on the next iteration.
            if let Some(session) = ctx.self_slot.get().and_then(Weak::upgrade) {
                auto_stop_started = true;
                spawn_auto_stop(session);
            }
        }

        if !video_reported {
            if let Some(v) = &ctx.video {
                // try_lock: never wait on a video source stuck in start/stop.
                if let Ok(g) = v.try_lock() {
                    if let Some(reason) = g.failed() {
                        video_reported = true;
                        let _ = ctx.events.send(SessionEvent::VideoFailed(reason));
                    }
                }
            }
        }
    }
}
