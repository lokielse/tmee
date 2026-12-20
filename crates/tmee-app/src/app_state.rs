//! Recorder state behind the menu bar UI. UI-agnostic: the status item, menu and hotkey call into
//! it, and `poll` turns session events into `AppEvent`s for the UI to show.
//!
//! Choices are applied through setters that write the settings file on every change. A recording
//! uses the settings at the moment it starts; changing them later affects the next recording.
//!
//! Mic rule: a saved microphone that is not connected (e.g. a Bluetooth headset that is off) is
//! replaced by the system default input for this recording, and the user is told; the saved choice
//! stays, so the device is used again once it is back. When the device list cannot be read the
//! saved device is tried as is.
//!
//! Finishing rule: after `stop` (or an auto-stop) the meeting is still being finalized in the
//! background (encoding). `is_finishing` stays true until its `SessionEvent::Finalized` was seen
//! by `poll` (or the session's event channel closed), so the app can wait for it before quitting.

use std::path::PathBuf;
use std::time::Duration;

use crossbeam_channel::{Receiver, TryRecvError};
use tmee_capture::source::{AudioSource, VideoSource};
use tmee_core::health::HealthWarning;
use tmee_core::session::{RecordingSession, SessionConfig, SessionDeps, SessionEvent, Sources};
use tmee_model::{AudioPreset, FolderId, MeetingId, TrackKind};
use tmee_store::Library;

use crate::settings::{CaptureTargetRef, Settings};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("a recording is already running")]
    AlreadyRecording,
    #[error("no recording is running")]
    NotRecording,
    #[error(transparent)]
    Session(#[from] tmee_core::Error),
    #[error("store: {0}")]
    Store(#[from] tmee_store::Error),
    #[error("cannot save settings: {0}")]
    Settings(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Creates capture sources for a recording. Production uses TmeeKit; tests inject fakes.
pub trait SourceFactory {
    fn system_audio(&self) -> Box<dyn AudioSource>;
    /// `device_uid`: `None` = system default input.
    fn mic(&self, device_uid: Option<&str>, voice_processing: bool) -> Box<dyn AudioSource>;
    /// `Err(reason)` when the target cannot be recorded now (e.g. the window is gone).
    fn video(&self, target: &CaptureTargetRef) -> std::result::Result<Box<dyn VideoSource>, String>;
    /// Connected input devices; empty when they cannot be listed.
    fn input_devices(&self) -> Vec<MicDevice>;
}

/// A connected input device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicDevice {
    pub uid: String,
    pub name: String,
    /// The current system default input.
    pub is_default: bool,
}

pub struct AppDeps {
    pub library: Library,
    pub settings_path: PathBuf,
    pub sources: Box<dyn SourceFactory>,
    /// Environment for each new session (`SessionDeps::default` in production).
    pub session_deps: Box<dyn Fn() -> SessionDeps>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecorderStatus {
    Idle,
    Recording { elapsed: Duration },
    Paused { elapsed: Duration },
}

/// Something the UI should tell the user about.
#[derive(Debug, Clone, PartialEq)]
pub enum AppEvent {
    Health(HealthWarning),
    /// Video could not start or died; audio keeps recording.
    VideoFailed(String),
    /// The saved microphone is not connected; this recording uses the default input (`using`: its name).
    MicFallback { using: String },
    /// This audio source could not start; the recording goes on with the other one.
    SourceFailed(TrackKind, String),
    /// The session stopped itself (disk almost full); the meeting is saved.
    AutoStopped(MeetingId),
    /// Background finalization of a stopped meeting is done.
    Finalized { meeting: MeetingId, ok: bool },
    /// Stopping (after the session stopped itself) failed; files written so far stay on disk.
    StopFailed(String),
}

struct Active {
    session: RecordingSession,
    events: Receiver<SessionEvent>,
}

struct Finishing {
    meeting: MeetingId,
    events: Receiver<SessionEvent>,
}

pub struct AppState {
    lib: Library,
    settings_path: PathBuf,
    settings: Settings,
    sources: Box<dyn SourceFactory>,
    session_deps: Box<dyn Fn() -> SessionDeps>,
    active: Option<Active>,
    finishing: Vec<Finishing>,
    warnings: Vec<HealthWarning>,
    pending: Vec<AppEvent>,
}

impl AppState {
    pub fn new(deps: AppDeps) -> AppState {
        let settings = Settings::load(&deps.settings_path);
        AppState {
            lib: deps.library,
            settings_path: deps.settings_path,
            settings,
            sources: deps.sources,
            session_deps: deps.session_deps,
            active: None,
            finishing: Vec::new(),
            warnings: Vec::new(),
            pending: Vec::new(),
        }
    }

    pub fn library(&self) -> &Library {
        &self.lib
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    fn update(&mut self, f: impl FnOnce(&mut Settings)) -> Result<()> {
        f(&mut self.settings);
        self.settings.save(&self.settings_path)?;
        Ok(())
    }

    pub fn set_preset(&mut self, preset: AudioPreset) -> Result<()> {
        self.update(|s| s.preset = preset)
    }

    pub fn set_mic_device(&mut self, uid: Option<String>) -> Result<()> {
        self.update(|s| s.mic_device_uid = uid)
    }

    pub fn set_video(&mut self, target: Option<CaptureTargetRef>) -> Result<()> {
        self.update(|s| s.video = target)
    }

    pub fn set_folder(&mut self, folder: Option<FolderId>) -> Result<()> {
        self.update(|s| s.folder = folder)
    }

    pub fn set_reminder_enabled(&mut self, on: bool) -> Result<()> {
        self.update(|s| s.reminder_enabled = on)
    }

    pub fn mark_permissions_explained(&mut self) -> Result<()> {
        self.update(|s| s.permissions_explained = true)
    }

    /// The folder the next recording goes to: the saved one if it still exists, else the Inbox.
    pub fn target_folder(&self) -> FolderId {
        match &self.settings.folder {
            Some(f) if self.lib.list_folders().map(|all| all.iter().any(|x| x.id == *f)).unwrap_or(false) => f.clone(),
            _ => self.lib.inbox(),
        }
    }

    /// Starts recording with the current settings.
    pub fn start_recording(&mut self) -> Result<()> {
        if self.active.is_some() {
            return Err(Error::AlreadyRecording);
        }
        let s = &self.settings;
        let mut uid = s.mic_device_uid.as_deref();
        let mut mic_fallback = None;
        if let Some(saved) = uid {
            let devices = self.sources.input_devices();
            if !devices.is_empty() && !devices.iter().any(|d| d.uid == saved) {
                let name = devices.iter().find(|d| d.is_default).map(|d| d.name.clone());
                eprintln!("tmee: microphone {saved} is not connected; using the default input");
                mic_fallback = Some(name.unwrap_or_else(|| "the default microphone".to_owned()));
                uid = None;
            }
        }
        let audio = match s.preset {
            AudioPreset::SystemAndMic => vec![self.sources.system_audio(), self.sources.mic(uid, true)],
            AudioPreset::MicOnly => vec![self.sources.mic(uid, false)],
        };
        let mut video_failed = None;
        let (video, video_kind) = match &s.video {
            Some(t) => match self.sources.video(t) {
                Ok(v) => (Some(v), Some(t.kind)),
                Err(reason) => {
                    video_failed = Some(reason);
                    (None, None)
                }
            },
            None => (None, None),
        };
        let cfg = SessionConfig { folder: self.target_folder(), title: meeting_title(), preset: s.preset, video: video_kind };
        let session = RecordingSession::start_with_deps(&self.lib, cfg, Sources { audio, video }, (self.session_deps)())?;
        let events = session.events();
        // Reported only once the recording really runs.
        if let Some(using) = mic_fallback {
            self.pending.push(AppEvent::MicFallback { using });
        }
        if let Some(reason) = video_failed {
            self.pending.push(AppEvent::VideoFailed(reason));
        }
        self.warnings.clear();
        self.active = Some(Active { session, events });
        Ok(())
    }

    pub fn pause(&mut self) {
        if let Some(a) = &mut self.active {
            a.session.pause();
        }
    }

    pub fn resume(&mut self) {
        if let Some(a) = &mut self.active {
            a.session.resume();
        }
    }

    /// Stops the recording. Finalization continues in the background (see `is_finishing`).
    pub fn stop(&mut self) -> Result<MeetingId> {
        let a = self.active.take().ok_or(Error::NotRecording)?;
        let id = a.session.stop()?;
        self.finishing.push(Finishing { meeting: id.clone(), events: a.events });
        Ok(id)
    }

    pub fn status(&self) -> RecorderStatus {
        match &self.active {
            None => RecorderStatus::Idle,
            Some(a) if a.session.is_paused() => RecorderStatus::Paused { elapsed: a.session.elapsed() },
            Some(a) => RecorderStatus::Recording { elapsed: a.session.elapsed() },
        }
    }

    /// Health warnings of the current (or last) recording, oldest first, each once.
    pub fn warnings(&self) -> &[HealthWarning] {
        &self.warnings
    }

    /// A stopped meeting is still being finalized.
    pub fn is_finishing(&self) -> bool {
        !self.finishing.is_empty()
    }

    /// Drains session events. Call it regularly (the UI does a few times per second).
    pub fn poll(&mut self) -> Vec<AppEvent> {
        let mut out = std::mem::take(&mut self.pending);
        let mut ended = None;
        if let Some(a) = &self.active {
            loop {
                match a.events.try_recv() {
                    Ok(SessionEvent::Health(w)) => {
                        if !self.warnings.contains(&w) {
                            self.warnings.push(w.clone());
                        }
                        out.push(AppEvent::Health(w));
                    }
                    Ok(SessionEvent::VideoFailed(r)) => out.push(AppEvent::VideoFailed(r)),
                    Ok(SessionEvent::TrackStarted(_)) => {}
                    Ok(SessionEvent::SourceFailed(k, r)) => out.push(AppEvent::SourceFailed(k, r)),
                    // The session stopped itself; `Finalized` may come before `Stopped`.
                    Ok(SessionEvent::Stopped) => {
                        ended = Some(None);
                        break;
                    }
                    Ok(SessionEvent::Finalized { ok }) => {
                        ended = Some(Some(ok));
                        break;
                    }
                    Err(_) => break,
                }
            }
        }
        if let Some(finalized) = ended
            && let Some(a) = self.active.take()
        {
            match a.session.stop() {
                Ok(id) => {
                    out.push(AppEvent::AutoStopped(id.clone()));
                    match finalized {
                        Some(ok) => out.push(AppEvent::Finalized { meeting: id, ok }),
                        None => self.finishing.push(Finishing { meeting: id, events: a.events }),
                    }
                }
                Err(e) => {
                    eprintln!("tmee: recording stopped itself with an error: {e}");
                    out.push(AppEvent::StopFailed(e.to_string()));
                }
            }
        }
        self.finishing.retain(|f| loop {
            match f.events.try_recv() {
                Ok(SessionEvent::Finalized { ok }) => {
                    out.push(AppEvent::Finalized { meeting: f.meeting.clone(), ok });
                    break false;
                }
                Ok(_) => continue,
                Err(TryRecvError::Empty) => break true,
                // No `Finalized` will come (stop failed or the session is gone).
                Err(TryRecvError::Disconnected) => break false,
            }
        });
        out
    }
}

/// "Meeting 2026-12-20 14:03" in local time.
fn meeting_title() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as libc::time_t).unwrap_or(0);
    // SAFETY: `tm` is a plain C struct, fully written by `localtime_r` on success.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call.
    if unsafe { libc::localtime_r(&now, &mut tm) }.is_null() {
        return "Meeting".to_owned();
    }
    format!("Meeting {:04}-{:02}-{:02} {:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min)
}

/// Production sources: TmeeKit system audio tap, microphone and ScreenCaptureKit.
#[cfg(target_os = "macos")]
pub struct MacSourceFactory;

#[cfg(target_os = "macos")]
impl SourceFactory for MacSourceFactory {
    fn system_audio(&self) -> Box<dyn AudioSource> {
        Box::new(tmee_capture::macos::SystemAudioCapture::new())
    }

    fn mic(&self, device_uid: Option<&str>, voice_processing: bool) -> Box<dyn AudioSource> {
        Box::new(tmee_capture::macos::MicCapture::new(device_uid.map(str::to_owned), voice_processing))
    }

    fn video(&self, t: &CaptureTargetRef) -> std::result::Result<Box<dyn VideoSource>, String> {
        use tmee_capture::macos::{CaptureTarget, ScreenRecorder, list_capture_targets};
        use tmee_model::VideoTargetKind;
        let target = match t.kind {
            // Display ids are stable; a missing display fails at start and is reported by the session.
            VideoTargetKind::Display => CaptureTarget { kind: t.kind, id: t.id, title: t.title.clone(), app: t.app.clone() },
            // Window ids change between launches: match by id, then by app and title.
            VideoTargetKind::Window => {
                let windows: Vec<_> = list_capture_targets().into_iter().filter(|c| c.kind == VideoTargetKind::Window).collect();
                windows
                    .iter()
                    .find(|c| c.id == t.id && c.app == t.app)
                    .or_else(|| windows.iter().find(|c| c.app == t.app && c.title == t.title))
                    .cloned()
                    .ok_or_else(|| format!("The window \"{}\" ({}) is no longer open", t.title, t.app))?
            }
        };
        Ok(Box::new(ScreenRecorder::new(target)))
    }

    fn input_devices(&self) -> Vec<MicDevice> {
        tmee_capture::macos::list_input_devices()
            .into_iter()
            .map(|d| MicDevice { uid: d.uid, name: d.name, is_default: d.is_default })
            .collect()
    }
}

/// How long "Quit Tmee" waits for the last recording to be finalized before quitting anyway. The
/// meeting then stays `Finalizing` and launch recovery finishes it.
pub const QUIT_DEADLINE: Duration = Duration::from_secs(45);

/// A requested quit may proceed: nothing is recording or finishing, or it waited `QUIT_DEADLINE`.
pub fn quit_ready(status: RecorderStatus, finishing: bool, waited: Duration) -> bool {
    (status == RecorderStatus::Idle && !finishing) || waited >= QUIT_DEADLINE
}

/// Status item time: `mm:ss`, or `h:mm:ss` from one hour on.
pub fn format_elapsed(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{:02}:{:02}", s / 60, s % 60) }
}
