//! Recording session: owns the meeting, the sources, one writer per audio track and the pause state.
//!
//! Clock rule: the session clock starts at `host_time_now_ns()` captured in `start` immediately
//! before the audio sources are started (the same host clock capture stamps frames with), so it
//! does not depend on which track's frame arrives first. A track's `start_offset_ms` is its first
//! frame's host time relative to that instant; a small negative value is allowed. Tracks that never
//! produced a frame are registered at stop with offset 0.
//!
//! Start rule: every audio source is started; one that fails is dropped (its writer and empty file
//! removed, `SessionEvent::SourceFailed` emitted) and recording goes on with the others. Only when
//! no audio source starts (or the files cannot be created) does `start` fail, and then the meeting
//! row and directory are deleted: nothing was recorded.
//!
//! Video rule: the screen track is registered as soon as the video's first frame is known (the
//! monitor polls `first_frame_host_ns`), else at stop. Its `start_offset_ms` is the session-clock
//! offset of that first written frame (the MP4's time zero), falling back to the instant right
//! before the video source started. Pause/resume also pause the video, which cuts the paused time
//! from the file like the audio writers do. At stop a video with a playable duration
//! (`VideoSource::recorded_duration_ms` > 0) is kept, even if it failed midway. Otherwise the
//! meeting is marked as having no video and the screen track is unregistered; a non-empty file is
//! never deleted at stop but renamed to `screen.partial.mp4` (the duration probe may just have
//! timed out), an empty one is removed. A video failure never stops audio.
//!
//! Health rule: the monitor thread feeds a `HealthMonitor` (levels and frame counts from the frames
//! it receives, each writer's failure flag and lost frames (bus queue full or wrong format), free
//! disk space every 10 s) and emits `SessionEvent::Health`. On `DiskCritical` it emits that event,
//! then a helper thread stops the session through the normal shutdown path (files finalized,
//! status `Ready`) and emits `SessionEvent::Stopped`; the owner's `stop()` after that returns the
//! same outcome. While paused no capture rule is evaluated.
//!
//! Pause rule: pause/resume record host-time intervals in every track writer; frames stamped inside
//! a pause are dropped, so pausing is exact to the frame whatever the queue latency.
//!
//! Writer failure rule: a track whose writer failed (disk full, I/O error) stops saving; the other
//! tracks keep recording. At stop it does not fail the meeting: its CAF (valid up to the failure)
//! stays registered as is and is not encoded, the other tracks are finalized, status `Ready`; the
//! error is logged.
//!
//! Track registration rule: each audio track is registered in the store at its first frame, so
//! crash recovery knows its real offset. A store error there never stops capture: it is logged and
//! the registration (same offset) is retried at stop.
//!
//! Finalize rule: `stop` returns once the files are closed and the meeting is finished, with status
//! `Finalizing`. A background thread then runs the `Finalizer` (CAF → AAC, status `Ready`) and emits
//! `SessionEvent::Finalized { ok }` when it is done (also after an auto-stop, possibly before `Stopped`).
//! With no encoder (`SessionDeps::encoder` = `None`) the CAFs are the final media: the status is
//! set to `Ready` before `stop` returns and `Finalized` is emitted right away.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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

use crate::clock::{MediaClock, SessionClock};
use crate::finalize::{Encoder, Finalizer, default_encoder};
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
    /// This audio source could not start; the recording goes on without it.
    SourceFailed(TrackKind, String),
    /// A health rule fired (each warning once until its condition clears).
    Health(HealthWarning),
    /// The session stopped itself (disk critical); files are finalized. Not sent for a plain `stop()`.
    Stopped,
    /// Background finalization after stop is done. `ok`: the meeting is `Ready` and every track
    /// record points at a playable file (the `.m4a`, or the CAF when encoding failed). `false`: the
    /// store failed while finalizing (logged); the files are on disk but the status may still be
    /// `Finalizing` until the next launch's recovery. Not sent when stop failed (status `Failed`).
    /// A track whose writer failed keeps its CAF and does not make this `false`.
    Finalized { ok: bool },
}

/// Injectable environment of a session; `Default` is the production setup.
pub struct SessionDeps {
    /// Free bytes on the volume holding the given meeting directory.
    pub disk_free: Box<dyn Fn(&Path) -> u64 + Send>,
    pub health: HealthConfig,
    /// Encodes the tracks after stop; `None` keeps the CAFs as the final media.
    pub encoder: Option<Arc<dyn Encoder>>,
}

impl Default for SessionDeps {
    fn default() -> Self {
        Self { disk_free: Box::new(disk_free), health: HealthConfig::default(), encoder: default_encoder() }
    }
}

/// Free space for the disk rules: what macOS has for important writes and what the file system
/// has free, whichever is more.
pub fn disk_free(path: &Path) -> u64 {
    #[cfg(target_os = "macos")]
    let important = tmee_capture::macos::volume_available_bytes(path);
    #[cfg(not(target_os = "macos"))]
    let important = None;
    let plain = statvfs_free(path);
    if important.is_none() && plain.is_none() {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Ordering::Relaxed) {
            eprintln!("tmee: cannot read free disk space of {}: {}; disk protection is off", path.display(), std::io::Error::last_os_error());
        }
    }
    free_space(important, plain)
}

/// What a recording can still write, of what macOS says is available for important writes and
/// what the file system has free.
///
/// The first counts APFS purgeable space, which the system frees on demand, so it is the larger
/// one and the one that matters. But macOS answers 0 where it cannot tell: on volumes that have no
/// such space, and at times on a busy Mac. Taken alone that 0 stopped the recording as if the disk
/// were full. A disk that is full has nothing free either way. `u64::MAX` when neither can be
/// read: never a false alarm.
fn free_space(important: Option<u64>, plain: Option<u64>) -> u64 {
    match (important, plain) {
        (Some(important), Some(plain)) => important.max(plain),
        (Some(only), None) | (None, Some(only)) => only,
        (None, None) => u64::MAX,
    }
}

/// Free space available to unprivileged users; `None` when it cannot be read.
fn statvfs_free(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `st` is a properly sized out parameter.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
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
/// Where an unreadable screen recording is kept at stop.
pub const PARTIAL_SCREEN_FILE: &str = "screen.partial.mp4";

type SharedVideo = Arc<Mutex<Box<dyn VideoSource>>>;

struct TrackPlan {
    file_name: &'static str,
    sample_rate: u32,
    channels: u16,
}

/// What the monitor reads from one track writer.
struct WriterProbe {
    kind: TrackKind,
    failed: Arc<AtomicBool>,
    dropped_mismatch: Arc<AtomicU64>,
    /// Index of the writer's subscription in `FrameBus::dropped()`.
    bus_index: usize,
}

struct MonitorResult {
    registered: Vec<TrackKind>,
    /// First-frame registrations the store rejected; retried at stop with the same offset.
    pending: Vec<TrackRecord>,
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
    /// Same start as `clock`, with pauses cut out; a placeholder until the session starts.
    media_clock: MediaClock,
    /// Session-clock offset of the video start: the screen offset when no first-frame time is known.
    video_offset_ms: i64,
    monitor_stop: Arc<AtomicBool>,
    monitor: Option<JoinHandle<MonitorResult>>,
    encoder: Option<Arc<dyn Encoder>>,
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

    pub fn start_with_deps(lib: &Library, cfg: SessionConfig, sources: Sources, mut deps: SessionDeps) -> Result<RecordingSession> {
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
            media_clock: MediaClock::new(0),
            video_offset_ms: 0,
            monitor_stop: Arc::new(AtomicBool::new(false)),
            monitor: None,
            encoder: deps.encoder.take(),
            started: Instant::now(),
            paused_total: Duration::ZERO,
            paused_since: None,
            paused_flag: Arc::new(AtomicBool::new(false)),
            final_elapsed: None,
            done: false,
            outcome: None,
        };

        // Any failure from here on tears down what exists and deletes the meeting (nothing recorded).
        let setup = (|| -> Result<()> {
            let mut kinds: Vec<_> = s.plans.keys().copied().collect();
            kinds.sort_by_key(|k| k.as_str());
            // Subscribers, in order: one writer per track, then the monitor.
            let mut bus_index = HashMap::new();
            for (i, kind) in kinds.iter().enumerate() {
                let p = &s.plans[kind];
                let rx = bus.subscribe_track(writer_queue_capacity(p.sample_rate), *kind);
                bus_index.insert(*kind, i);
                let w = TrackWriter::start(&dir.join(p.file_name), p.sample_rate, p.channels, rx)?;
                s.writers.push((*kind, w));
            }
            let max_rate = s.plans.values().map(|p| p.sample_rate).max().unwrap_or(48_000);
            let mon_rx = bus.subscribe(writer_queue_capacity(max_rate));
            s.video = sources.video.map(|v| Arc::new(Mutex::new(v)));
            // Captured right before the sources start (writers, the slow part, are ready).
            let start_host_ns = host_time_now_ns();
            let clock = SessionClock::new(start_host_ns);
            s.clock = Some(clock);
            s.media_clock = MediaClock::new(start_host_ns);
            s.started = Instant::now();
            let mut failed = Vec::new();
            for mut src in sources.audio {
                match src.start(bus.clone()) {
                    Ok(()) => s.sources.push(src),
                    Err(e) => {
                        let _ = src.stop(); // release anything a partial start acquired
                        eprintln!("tmee: the {} source failed to start: {e}", src.kind().as_str());
                        failed.push((src.kind(), e));
                    }
                }
            }
            if s.sources.is_empty() {
                return Err(failed.into_iter().next().map(|(_, e)| Error::from(e)).unwrap_or_else(|| Error::Invalid("no audio source".into())));
            }
            for (kind, e) in failed {
                s.drop_track(kind);
                let _ = s.events_tx.send(SessionEvent::SourceFailed(kind, e.to_string()));
            }
            // Started after the sources so it only expects the tracks that run; frames published
            // meanwhile wait in its queue.
            let ctx = MonitorCtx {
                clock,
                lib: s.lib.clone(),
                id: s.id.clone(),
                rx: mon_rx,
                bus: bus.clone(),
                writers: s
                    .writers
                    .iter()
                    .map(|(k, w)| WriterProbe { kind: *k, failed: w.failed_flag(), dropped_mismatch: w.dropped_mismatch(), bus_index: bus_index[k] })
                    .collect(),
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
            Ok(())
        })();
        if let Err(e) = setup {
            s.abort_start();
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

    /// The session's media clock (session time with paused time cut out); clones share state.
    pub fn media_clock(&self) -> MediaClock {
        self.inner().media_clock.clone()
    }

    pub fn bus(&self) -> FrameBus {
        self.bus.clone()
    }

    pub fn events(&self) -> Receiver<SessionEvent> {
        self.events_rx.clone()
    }

    /// Stops sources, closes the track files and marks the meeting finished.
    /// A failed track writer does not fail the stop (see the writer failure rule); a store error
    /// still finishes everything else, then marks the meeting `Failed` and returns the error (the
    /// files written so far stay on disk).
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
            let now = host_time_now_ns();
            self.media_clock.pause_at(now);
            for (_, w) in &self.writers {
                w.pause_at(now);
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
            let now = host_time_now_ns();
            self.media_clock.resume_at(now);
            for (_, w) in &self.writers {
                w.resume_at(now);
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
        let (writer_errs, store_errs) = self.teardown();
        for (kind, e) in &writer_errs {
            eprintln!("tmee: meeting {}: the {} track stopped saving: {e}; keeping its file as is", self.id, kind.as_str());
        }
        let failed_tracks: Vec<TrackKind> = writer_errs.iter().map(|(k, _)| *k).collect();
        // Keep going after a failure so the meeting is always finished; report the first error.
        let mut errs: Vec<Error> = store_errs.into_iter().map(Error::from).collect();
        if let Err(e) = self.lib.finish_meeting(&self.id, now_ms(), duration.as_millis() as u64) {
            errs.push(e.into());
        }
        if errs.is_empty() {
            let r = self
                .lib
                .set_status(&self.id, MeetingStatus::Finalizing)
                .map_err(Error::from)
                .and_then(|_| after_stop(&self.lib, &self.id, self.encoder.clone(), failed_tracks, self.events_tx.clone()));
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

    /// Removes a track whose source failed to start: its writer, its empty file and its plan.
    fn drop_track(&mut self, kind: TrackKind) {
        if let Some(i) = self.writers.iter().position(|(k, _)| *k == kind) {
            let (_, w) = self.writers.remove(i);
            let _ = w.stop();
        }
        if let Some(p) = self.plans.remove(&kind) {
            let _ = std::fs::remove_file(self.lib.meeting_dir(&self.id).join(p.file_name));
        }
    }

    /// Undoes a failed `start`: nothing was recorded, so the meeting row and directory go too.
    fn abort_start(&mut self) {
        self.done = true;
        for src in &mut self.sources {
            let _ = src.stop();
        }
        self.sources.clear();
        self.monitor_stop.store(true, Ordering::Release);
        if let Some(h) = self.monitor.take() {
            let _ = h.join();
        }
        for (_, w) in self.writers.drain(..) {
            let _ = w.stop();
        }
        if let Err(e) = self.lib.delete_meeting(&self.id) {
            eprintln!("tmee: cannot delete the meeting {} of a failed start: {e}", self.id);
            let _ = self.lib.set_status(&self.id, MeetingStatus::Failed);
        }
    }

    /// Stops everything, registers tracks that never got a frame and keeps or drops the video.
    /// Returns the tracks whose writer failed (with the error) and the store errors. Idempotent.
    fn teardown(&mut self) -> (Vec<(TrackKind, std::io::Error)>, Vec<tmee_store::Error>) {
        for src in &mut self.sources {
            let _ = src.stop();
        }
        self.sources.clear();
        let dir = self.lib.meeting_dir(&self.id);
        // Stopped video: what to do with its file, decided before the monitor (which may register
        // the screen track) is joined, applied after.
        let video = self.video.take().map(|v| {
            let mut g = v.lock().unwrap_or_else(|p| p.into_inner());
            let _ = g.stop();
            let out = dir.join(SCREEN_FILE);
            let duration = g.recorded_duration_ms(&out);
            let size = std::fs::metadata(&out).map(|m| m.len()).ok();
            if duration.is_some_and(|d| d > 0) && size.is_some() {
                let first = g.first_frame_host_ns().zip(self.clock).map(|(ns, c)| c.offset_ms(ns));
                VideoOutcome::Keep(first.unwrap_or(self.video_offset_ms))
            } else if size.is_some_and(|n| n > 0) {
                VideoOutcome::Partial(duration)
            } else {
                VideoOutcome::Empty
            }
        });
        self.monitor_stop.store(true, Ordering::Release);
        let mut res = match self.monitor.take().map(|h| h.join()) {
            Some(Ok(r)) => r,
            Some(Err(_)) => {
                eprintln!("tmee: session monitor thread panicked");
                MonitorResult { registered: vec![], pending: vec![] }
            }
            None => MonitorResult { registered: vec![], pending: vec![] },
        };
        let mut errors = Vec::new();
        // The store is the source of truth for what is registered (the monitor may have died midway).
        match self.lib.tracks(&self.id) {
            Ok(t) => res.registered.extend(t.into_iter().map(|t| t.kind)),
            Err(e) => errors.push(e),
        }
        let mut writer_errs = Vec::new();
        for (kind, w) in self.writers.drain(..) {
            if let Err(e) = w.stop() {
                writer_errs.push((kind, e));
            }
        }
        for (kind, p) in &self.plans {
            if !res.registered.contains(kind) {
                // A first-frame registration that failed keeps its offset; a silent track gets 0.
                let rec = res.pending.iter().find(|r| r.kind == *kind).cloned().unwrap_or(TrackRecord {
                    kind: *kind,
                    file_name: p.file_name.into(),
                    start_offset_ms: 0,
                    sample_rate: p.sample_rate,
                    channels: p.channels,
                });
                match self.lib.add_track(&self.id, rec) {
                    Ok(()) => res.registered.push(*kind),
                    Err(e) => errors.push(e),
                }
            }
        }
        let screen_registered = res.registered.contains(&TrackKind::Screen);
        match video {
            Some(VideoOutcome::Keep(start_offset_ms)) if !screen_registered => {
                let rec = TrackRecord { kind: TrackKind::Screen, file_name: SCREEN_FILE.into(), start_offset_ms, sample_rate: 0, channels: 0 };
                if let Err(e) = self.lib.add_track(&self.id, rec) {
                    errors.push(e);
                }
            }
            Some(VideoOutcome::Keep(_)) | None => {}
            Some(unplayable) => {
                match unplayable {
                    VideoOutcome::Partial(duration) => {
                        let partial = dir.join(PARTIAL_SCREEN_FILE);
                        match std::fs::rename(dir.join(SCREEN_FILE), &partial) {
                            Ok(()) => eprintln!(
                                "tmee: meeting {}: screen video unreadable (duration {duration:?}); kept as {PARTIAL_SCREEN_FILE}",
                                self.id
                            ),
                            Err(e) => eprintln!("tmee: meeting {}: cannot rename the unreadable screen video: {e}; left as is", self.id),
                        }
                    }
                    _ => {
                        let _ = std::fs::remove_file(dir.join(SCREEN_FILE)); // empty: nothing to keep
                    }
                }
                if screen_registered && let Err(e) = self.lib.remove_track(&self.id, TrackKind::Screen) {
                    errors.push(e);
                }
                if let Err(e) = self.lib.clear_video(&self.id) {
                    errors.push(e);
                }
            }
        }
        (writer_errs, errors)
    }
}

/// What happens to the screen recording at stop.
enum VideoOutcome {
    /// Playable: registered at this offset (unless already registered at its first frame).
    Keep(i64),
    /// Has content but no playable duration (probe failed or timed out): renamed, not deleted.
    Partial(Option<u64>),
    /// No file or an empty one.
    Empty,
}

/// Hands the stopped meeting (status `Finalizing`) to the finalizer on a background thread, or
/// marks it `Ready` right away when there is no encoder. Emits `Finalized` when done.
/// Tracks in `skip` (failed writers) keep their CAF.
fn after_stop(lib: &Library, id: &MeetingId, encoder: Option<Arc<dyn Encoder>>, skip: Vec<TrackKind>, events: Sender<SessionEvent>) -> Result<()> {
    let Some(enc) = encoder else {
        lib.set_status(id, MeetingStatus::Ready)?;
        let _ = events.send(SessionEvent::Finalized { ok: true });
        return Ok(());
    };
    let finalizer = Finalizer::new(lib.clone(), enc);
    let thread_id = id.clone();
    let thread_events = events.clone();
    let spawned = std::thread::Builder::new().name("tmee-finalizer".into()).spawn(move || {
        let r = finalizer.finalize_skipping(&thread_id, &skip);
        if let Err(e) = &r {
            eprintln!("tmee: finalizing meeting {thread_id} failed: {e}");
        }
        let _ = thread_events.send(SessionEvent::Finalized { ok: r.is_ok() });
    });
    if let Err(e) = spawned {
        // The CAFs are playable: ready without encoding.
        eprintln!("tmee: cannot start the finalizer thread: {e}; keeping the CAFs");
        lib.set_status(id, MeetingStatus::Ready)?;
        let _ = events.send(SessionEvent::Finalized { ok: true });
    }
    Ok(())
}

struct MonitorCtx {
    clock: SessionClock,
    lib: Library,
    id: MeetingId,
    rx: Receiver<tmee_model::AudioFrame>,
    bus: FrameBus,
    writers: Vec<WriterProbe>,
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

/// RMS of the block for the health rules: exactly 0.0 only when every sample is exactly 0.0
/// (digital silence), otherwise at least `f32::MIN_POSITIVE` (tiny values can underflow to 0).
fn level(samples: &[f32]) -> f32 {
    if samples.iter().all(|&s| s == 0.0) {
        return 0.0;
    }
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
    rms.max(f32::MIN_POSITIVE)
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
    let mut out = MonitorResult { registered: vec![], pending: vec![] };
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
    // `Some(registered)` once the screen track's first-frame registration was attempted.
    let mut screen_done = ctx.video.is_none();

    let on_frame = |f: tmee_model::AudioFrame, out: &mut MonitorResult, health: &mut HealthMonitor| {
        let frames = (f.samples.len() / f.channels.max(1) as usize) as u64;
        health.observe(f.track, level(&f.samples), frames, origin.elapsed());
        if out.registered.contains(&f.track) || out.pending.iter().any(|r| r.kind == f.track) {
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
        let registered = ctx.lib.add_track(&ctx.id, rec.clone());
        if let Err(e) = &registered {
            eprintln!("tmee: cannot register the {} track at its first frame: {e}; retrying at stop", f.track.as_str());
            out.pending.push(rec);
        } else {
            out.registered.push(f.track);
        }
        let _ = ctx.events.send(SessionEvent::TrackStarted(f.track));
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
        let bus_dropped = ctx.bus.dropped();
        for w in &ctx.writers {
            let lost = bus_dropped.get(w.bus_index).copied().unwrap_or(0) + w.dropped_mismatch.load(Ordering::Relaxed);
            health.observe_writer(w.kind, w.failed.load(Ordering::Acquire), lost);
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

        if (!video_reported || !screen_done)
            && let Some(v) = &ctx.video
            // try_lock: never wait on a video source stuck in start/stop.
            && let Ok(g) = v.try_lock()
        {
            if !video_reported && let Some(reason) = g.failed() {
                video_reported = true;
                let _ = ctx.events.send(SessionEvent::VideoFailed(reason));
            }
            if !screen_done && let Some(ns) = g.first_frame_host_ns() {
                drop(g);
                screen_done = true;
                let rec = TrackRecord {
                    kind: TrackKind::Screen,
                    file_name: SCREEN_FILE.into(),
                    start_offset_ms: ctx.clock.offset_ms(ns),
                    sample_rate: 0,
                    channels: 0,
                };
                match ctx.lib.add_track(&ctx.id, rec) {
                    Ok(()) => out.registered.push(TrackKind::Screen),
                    // Registered at stop instead.
                    Err(e) => eprintln!("tmee: cannot register the screen track at its first frame: {e}; registering it at stop"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    #[test]
    fn free_space_is_what_macos_or_the_file_system_has_whichever_is_more() {
        // Purgeable space counts: the system frees it when a recording needs it.
        assert_eq!(free_space(Some(120 * GB), Some(80 * GB)), 120 * GB);
        // macOS could not tell. That is no full disk.
        assert_eq!(free_space(Some(0), Some(80 * GB)), 80 * GB);
        // A full disk is full by both.
        assert_eq!(free_space(Some(GB / 4), Some(GB / 5)), GB / 4);
        assert_eq!(free_space(Some(0), Some(0)), 0);
        // One of them is better than none, and none is never an alarm.
        assert_eq!((free_space(Some(3 * GB), None), free_space(None, Some(2 * GB)), free_space(Some(0), None)), (3 * GB, 2 * GB, 0));
        assert_eq!(free_space(None, None), u64::MAX);
    }

    #[test]
    fn the_file_system_says_what_is_free_where_there_is_one() {
        let dir = tempfile::tempdir().unwrap();
        let free = statvfs_free(dir.path()).expect("readable");
        assert!(free > 0, "{free}");
        assert_eq!(statvfs_free(&dir.path().join("missing/nowhere")), None);
        // A missing folder has no volume to ask: nothing is known, and nothing is stopped for it.
        assert_eq!(disk_free(&dir.path().join("missing/nowhere")), u64::MAX);
    }
}
