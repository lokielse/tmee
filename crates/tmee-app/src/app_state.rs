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
//! background (encoding) and its live transcript is being finished (last finals, translations,
//! `transcript.json`) on a `tmee-live-finish` thread. `is_finishing` stays true until both its
//! `SessionEvent::Finalized` (or the session's event channel closed) and the transcript's
//! `LiveEvent::Saved` were seen by `poll`, so the app can wait for them before quitting.
//!
//! Live transcript: each recording stores its languages (the meeting language, and the user
//! language as `translate_to` when translation is on and the primary subtags differ) and, when
//! the live transcript is on, runs a `LiveTranscript` over the session's bus. Its events reach the
//! UI as `AppEvent::Live`; those of a stopped meeting still finishing are forwarded only until a
//! newer recording starts (they carry no meeting id), `TranscriptSaved` always.
//!
//! Main thread: every `AppState` method may run on the UI's main thread, so none of them calls
//! into the Translation framework (which answers through the main queue and would hang there).
//! Nor do they read the Keychain for the key of a provider that translates. The translator is
//! created lazily by the pipeline's translation thread on its first sentence (`LazyTranslator`);
//! when that fails, the translator is unavailable for the whole recording and the pipeline reports
//! it as `TranslationUnavailable`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crossbeam_channel::{Receiver, TryRecvError};
use tmee_capture::source::{AudioSource, VideoSource};
use tmee_core::health::HealthWarning;
use tmee_core::live::{LiveConfig, LiveEvent, LiveTranscript};
use tmee_core::reminder::meeting_app;
use tmee_core::session::{RecordingSession, SessionConfig, SessionDeps, SessionEvent, Sources};
use tmee_model::live::{SttEngine, Translator, needs_translation};
use tmee_model::{AudioPreset, FolderId, MeetingId, TrackKind};
use tmee_store::{Folder, Library, relocate};

use crate::ai::Ai;
use crate::l10n::tr;
use crate::settings::{AiSettings, CaptureTargetRef, Settings, StartView, Whisper};
use crate::shortcut::Role;
use crate::translation;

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
    #[error("{}", tr("Tmee is moving the recordings to another folder. Start the recording when that is done."))]
    Moving,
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
    /// Bundle IDs of the other processes that record from a microphone now; empty when that
    /// cannot be told.
    fn apps_using_mic(&self) -> Vec<String>;
}

/// A connected input device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicDevice {
    pub uid: String,
    pub name: String,
    /// The current system default input.
    pub is_default: bool,
}

/// Speech and translation engines for the live transcript. Production uses Apple's on-device
/// frameworks; tests inject fakes.
pub trait LiveFactory: Send + Sync {
    fn stt(&self) -> Arc<dyn SttEngine>;
    /// May block for seconds; `AppState` calls it only from a pipeline thread.
    fn translator(&self, from: &str, to: &str) -> std::result::Result<Arc<dyn Translator>, String>;
    /// The OS's first preferred language as language[-script] (e.g. `zh-Hans`). Called on the
    /// main thread: must be quick.
    fn preferred_language(&self) -> String;
}

/// The folder a recording goes to when `saved` is the chosen one: that folder if it still exists,
/// else the Inbox.
pub fn target_folder(lib: &Library, saved: Option<&FolderId>) -> FolderId {
    match saved {
        Some(f) if lib.list_folders().map(|all| all.iter().any(|x| x.id == *f)).unwrap_or(false) => f.clone(),
        _ => lib.inbox(),
    }
}

/// The name of the folder a recording goes to and the language of its meetings, when that folder
/// has its own: it is the language of the recording then, whatever is chosen for the others.
pub fn folder_language(lib: &Library, saved: Option<&FolderId>) -> Option<(String, String)> {
    let folder = target_folder(lib, saved);
    let language = lib.folder_language(&folder).unwrap_or_else(|e| {
        eprintln!("tmee: cannot read the language of folder {folder}: {e}");
        None
    })?;
    let name = folder_name(lib, &lib.list_folders().ok()?.into_iter().find(|f| f.id == folder)?);
    Some((name, language))
}

/// What a folder is called: the user named it, but the Inbox has the app's name for it.
pub fn folder_name(lib: &Library, folder: &Folder) -> String {
    if folder.id == lib.inbox() { tr("Inbox").to_owned() } else { folder.name.clone() }
}

/// The language a transcript in `meeting_language` is translated to: `target` if given, else the
/// user's language (the saved one, else the OS's). `None` when translation is off or both
/// languages are the same.
pub fn translation_target(s: &Settings, target: Option<&str>, live: &dyn LiveFactory, meeting_language: &str) -> Option<String> {
    let to = target.map_or_else(|| user_language(s, live), str::to_owned);
    (s.translation_enabled && needs_translation(meeting_language, &to)).then_some(to)
}

fn user_language(s: &Settings, live: &dyn LiveFactory) -> String {
    s.user_language.clone().unwrap_or_else(|| live.preferred_language())
}

pub struct AppDeps {
    pub library: Library,
    pub settings_path: PathBuf,
    pub sources: Box<dyn SourceFactory>,
    /// Environment for each new session (`SessionDeps::default` in production).
    pub session_deps: Box<dyn Fn() -> SessionDeps>,
    pub live: Arc<dyn LiveFactory>,
    /// For a provider that translates instead of macOS.
    pub ai: Ai,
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
    /// From the live transcript of the current recording (or of the stopped one still finishing).
    Live(LiveEvent),
    /// The live transcript of this stopped meeting is completely stored.
    TranscriptSaved(MeetingId),
}

struct Live {
    pipeline: LiveTranscript,
    events: Receiver<LiveEvent>,
}

struct Active {
    session: RecordingSession,
    events: Receiver<SessionEvent>,
    live: Option<Live>,
}

/// A stopped meeting until it is finalized and its transcript saved.
struct Finishing {
    meeting: MeetingId,
    /// `None` once `Finalized` was seen (or no session events are left).
    events: Option<Receiver<SessionEvent>>,
    /// `None` once `Saved` was seen (or there was no live transcript).
    live: Option<Receiver<LiveEvent>>,
}

type Made = std::result::Result<Arc<dyn Translator>, String>;

/// A translator created on its first use, on the calling (pipeline) thread; the result, or the
/// error, is kept for the rest of the recording.
struct LazyTranslator {
    make: Box<dyn Fn() -> Made + Send + Sync>,
    made: OnceLock<Made>,
}

impl Translator for LazyTranslator {
    /// Not once `translate` found that it cannot be made, or the one made is gone.
    fn is_unavailable(&self) -> bool {
        self.made.get().is_some_and(|m| m.as_ref().map_or(true, |t| t.is_unavailable()))
    }

    fn translate(&self, text: &str) -> std::result::Result<String, String> {
        match self.made.get_or_init(|| (self.make)()) {
            Ok(t) => t.translate(text),
            Err(e) => Err(e.clone()),
        }
    }
}

/// Finishes the pipeline on its own thread; returns its events until `Saved`.
fn finish_live(meeting: &MeetingId, live: Option<Live>) -> Option<Receiver<LiveEvent>> {
    let Live { pipeline, events } = live?;
    match std::thread::Builder::new().name("tmee-live-finish".into()).spawn(move || pipeline.finish()) {
        Ok(_) => Some(events),
        Err(e) => {
            eprintln!("tmee: live transcript {meeting}: cannot start the finish thread, its last sentences are lost: {e}");
            None
        }
    }
}

pub struct AppState {
    lib: Library,
    settings_path: PathBuf,
    settings: Settings,
    sources: Box<dyn SourceFactory>,
    session_deps: Box<dyn Fn() -> SessionDeps>,
    live: Arc<dyn LiveFactory>,
    ai: Ai,
    active: Option<Active>,
    /// The recording started last, whose live events are forwarded.
    newest: Option<MeetingId>,
    finishing: Vec<Finishing>,
    /// The last recording whose stop failed.
    failed_stop: Option<MeetingId>,
    warnings: Vec<HealthWarning>,
    pending: Vec<AppEvent>,
    /// The recordings are being copied to another folder: none may be added until that is done.
    moving: bool,
    /// Recordings that were interrupted are still being put right since the launch.
    recovering: bool,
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
            live: deps.live,
            ai: deps.ai,
            active: None,
            newest: None,
            finishing: Vec::new(),
            failed_stop: None,
            warnings: Vec::new(),
            pending: Vec::new(),
            moving: false,
            recovering: false,
        }
    }

    /// The recordings are being copied to another folder (`library_location`). Until that is
    /// over no recording starts: it would be written to the folder that is being left.
    pub fn set_moving(&mut self, moving: bool) {
        self.moving = moving;
    }

    pub fn is_moving(&self) -> bool {
        self.moving
    }

    /// Recordings that were interrupted are still being put right since the launch.
    pub fn set_recovering(&mut self, recovering: bool) {
        self.recovering = recovering;
    }

    pub fn is_recovering(&self) -> bool {
        self.recovering
    }

    /// The recordings are in `root` from now on, which the settings write as `saved`; `left` is
    /// where they were and still are. Written to the settings file before anything changes here:
    /// when that fails, the library stays where it is, here and at the next launch.
    pub fn moved_recordings(&mut self, root: &Path, saved: Option<PathBuf>, left: Option<PathBuf>) -> Result<()> {
        // Back in the folder Tmee had gone on without: nothing is away any more.
        let away = self.settings.media_away_at.clone().filter(|away| relocate::real(away) != relocate::real(root));
        let settings = Settings { media_root: saved, media_left_at: left, media_away_at: away, media_unknown: false, ..self.settings.clone() };
        settings.save(&self.settings_path)?;
        self.settings = settings;
        self.lib.set_media_root(root);
        Ok(())
    }

    /// Every recording is where it is looked for after all: nothing more is said about settings
    /// that were lost.
    pub fn recordings_found(&mut self) -> Result<()> {
        self.update(|s| s.media_unknown = false)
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

    pub fn set_identify_speakers(&mut self, on: bool) -> Result<()> {
        self.update(|s| s.identify_speakers = on)
    }

    /// `None`: new recordings keep their live transcript.
    pub fn set_refine_after_recording(&mut self, model: Option<Whisper>) -> Result<()> {
        self.update(|s| s.refine_after_recording = model)
    }

    pub fn set_reminder_enabled(&mut self, on: bool) -> Result<()> {
        self.update(|s| s.reminder_enabled = on)
    }

    /// `None`: the language for the user's macOS. Tmee speaks it from its next launch on.
    pub fn set_app_language(&mut self, language: Option<String>) -> Result<()> {
        self.update(|s| s.app_language = language)
    }

    pub fn set_check_for_updates(&mut self, on: bool) -> Result<()> {
        self.update(|s| s.check_for_updates = on)
    }

    /// A notification told about this version: it is not told again.
    pub fn mark_update_notified(&mut self, version: String) -> Result<()> {
        self.update(|s| s.update_notified = Some(version))
    }

    pub fn mark_permissions_explained(&mut self) -> Result<()> {
        self.update(|s| s.permissions_explained = true)
    }

    pub fn set_meeting_language(&mut self, language: String) -> Result<()> {
        self.update(|s| s.meeting_language = language)
    }

    /// `None`: follow the OS.
    pub fn set_user_language(&mut self, language: Option<String>) -> Result<()> {
        self.update(|s| s.user_language = language)
    }

    pub fn set_translation_enabled(&mut self, on: bool) -> Result<()> {
        self.update(|s| s.translation_enabled = on)
    }

    pub fn set_live_transcript(&mut self, on: bool) -> Result<()> {
        self.update(|s| s.live_transcript = on)
    }

    pub fn set_start_view(&mut self, view: StartView) -> Result<()> {
        self.update(|s| s.start_view = view)
    }

    /// The keys of a global shortcut as `shortcut::from_keystroke` writes them. The app registers
    /// them once it sees the change.
    pub fn set_shortcut(&mut self, role: Role, spec: String) -> Result<()> {
        self.update(|s| role.save(s, spec))
    }

    pub fn set_captions_bounds(&mut self, bounds: Option<[f32; 4]>) -> Result<()> {
        self.update(|s| s.captions_bounds = bounds)
    }

    pub fn set_ai(&mut self, ai: AiSettings) -> Result<()> {
        self.update(|s| s.ai = ai)
    }

    /// The speech and translation engines, for work outside a recording.
    pub fn live_factory(&self) -> Arc<dyn LiveFactory> {
        self.live.clone()
    }

    /// The language translations go to: the saved one, else the OS's preferred language.
    pub fn user_language(&self) -> String {
        user_language(&self.settings, &*self.live)
    }

    /// The meeting being recorded.
    pub fn current_meeting(&self) -> Option<MeetingId> {
        self.active.as_ref().map(|a| a.session.id().clone())
    }

    /// The folder the next recording goes to: the saved one if it still exists, else the Inbox.
    pub fn target_folder(&self) -> FolderId {
        target_folder(&self.lib, self.settings.folder.as_ref())
    }

    /// The name of the folder the next recording goes to and its language, when it has its own.
    pub fn folder_language(&self) -> Option<(String, String)> {
        folder_language(&self.lib, self.settings.folder.as_ref())
    }

    /// The language of the next recording: its folder's, else the one chosen for recordings.
    pub fn meeting_language(&self) -> String {
        self.folder_language().map_or_else(|| self.settings.meeting_language.clone(), |(_, language)| language)
    }

    /// Starts recording with the current settings.
    pub fn start_recording(&mut self) -> Result<()> {
        if self.active.is_some() {
            return Err(Error::AlreadyRecording);
        }
        if self.moving {
            return Err(Error::Moving);
        }
        let s = &self.settings;
        let mut uid = s.mic_device_uid.as_deref();
        let mut mic_fallback = None;
        if let Some(saved) = uid {
            let devices = self.sources.input_devices();
            if !devices.is_empty() && !devices.iter().any(|d| d.uid == saved) {
                let name = devices.iter().find(|d| d.is_default).map(|d| d.name.clone());
                eprintln!("tmee: microphone {saved} is not connected; using the default input");
                mic_fallback = Some(name.unwrap_or_else(|| tr("the default microphone").to_owned()));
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
        let folder = self.target_folder();
        // The call that is on now is most likely what is recorded.
        let title = meeting_title(meeting_app(&self.sources.apps_using_mic()).as_deref());
        let cfg = SessionConfig { folder: folder.clone(), title, preset: s.preset, video: video_kind };
        let (preset, meeting_language, live_on) = (s.preset, self.meeting_language(), s.live_transcript);
        let translate_to = translation_target(s, None, &*self.live, &meeting_language);
        let session = RecordingSession::start_with_deps(&self.lib, cfg, Sources { audio, video }, (self.session_deps)())?;
        let events = session.events();
        let id = session.id().clone();
        if let Err(e) = self.lib.set_meeting_languages(&id, &meeting_language, translate_to.as_deref()) {
            eprintln!("tmee: meeting {id}: cannot store its languages: {e}");
        }
        let live = live_on.then(|| {
            let tracks = match preset {
                AudioPreset::SystemAndMic => vec![TrackKind::System, TrackKind::Mic],
                AudioPreset::MicOnly => vec![TrackKind::Mic],
            };
            let translator = translate_to.map(|to| {
                // What the folder says about the project, for a provider that translates.
                let context = self.lib.folder_context(&folder).unwrap_or_else(|e| {
                    eprintln!("tmee: meeting {id}: cannot read its folder's brief and glossary: {e}");
                    Default::default()
                });
                let (live, ai, settings, from) = (self.live.clone(), self.ai.clone(), s.ai.clone(), meeting_language.clone());
                let make = move || translation::translator(&*live, &ai, &settings, &context, &from, &to);
                Arc::new(LazyTranslator { make: Box::new(make), made: OnceLock::new() }) as Arc<dyn Translator>
            });
            let cfg = LiveConfig { meeting: id.clone(), preset, locale: meeting_language, tracks };
            let pipeline = LiveTranscript::start(self.lib.clone(), &session.bus(), session.media_clock(), cfg, self.live.stt(), Ok(translator));
            Live { events: pipeline.events(), pipeline }
        });
        // Reported only once the recording really runs.
        if let Some(using) = mic_fallback {
            self.pending.push(AppEvent::MicFallback { using });
        }
        if let Some(reason) = video_failed {
            self.pending.push(AppEvent::VideoFailed(reason));
        }
        self.warnings.clear();
        self.newest = Some(id);
        self.active = Some(Active { session, events, live });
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
        let Active { session, events, live } = self.active.take().ok_or(Error::NotRecording)?;
        let meeting = session.id().clone();
        let stopped = session.stop();
        // After the stop: no more frames arrive, and the queued ones are still transcribed.
        let live = finish_live(&meeting, live);
        match stopped {
            Ok(id) => {
                self.push_finishing(id.clone(), Some(events), live);
                Ok(id)
            }
            Err(e) => {
                self.failed_stop = Some(meeting.clone());
                self.push_finishing(meeting, None, live);
                Err(e.into())
            }
        }
    }

    fn push_finishing(&mut self, meeting: MeetingId, events: Option<Receiver<SessionEvent>>, live: Option<Receiver<LiveEvent>>) {
        if events.is_some() || live.is_some() {
            self.finishing.push(Finishing { meeting, events, live });
        }
    }

    /// Stopping this meeting, the last one recorded, ended with an error.
    pub fn stop_failed(&self, meeting: &MeetingId) -> bool {
        self.failed_stop.as_ref() == Some(meeting)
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

    /// A stopped meeting is still being finalized or its transcript saved.
    pub fn is_finishing(&self) -> bool {
        !self.finishing.is_empty()
    }

    /// The stopped meetings whose `Finalized` or `TranscriptSaved` has not been seen yet: their
    /// files or segments may still change.
    pub fn finishing_meetings(&self) -> Vec<MeetingId> {
        self.finishing.iter().map(|f| f.meeting.clone()).collect()
    }

    /// Drains session and live transcript events. Call it regularly (the UI does a few times per
    /// second).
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
            if let Some(live) = &a.live {
                out.extend(live.events.try_iter().map(AppEvent::Live));
            }
        }
        if let Some(finalized) = ended
            && let Some(Active { session, events, live }) = self.active.take()
        {
            let meeting = session.id().clone();
            let stopped = session.stop();
            let live = finish_live(&meeting, live);
            match stopped {
                Ok(id) => {
                    out.push(AppEvent::AutoStopped(id.clone()));
                    let events = match finalized {
                        Some(ok) => {
                            out.push(AppEvent::Finalized { meeting: id.clone(), ok });
                            None
                        }
                        None => Some(events),
                    };
                    self.push_finishing(id, events, live);
                }
                Err(e) => {
                    eprintln!("tmee: recording stopped itself with an error: {e}");
                    out.push(AppEvent::StopFailed(e.to_string()));
                    self.failed_stop = Some(meeting.clone());
                    self.push_finishing(meeting, None, live);
                }
            }
        }
        let newest = self.newest.as_ref();
        self.finishing.retain_mut(|f| {
            if let Some(rx) = &f.events {
                let done = loop {
                    match rx.try_recv() {
                        Ok(SessionEvent::Finalized { ok }) => {
                            out.push(AppEvent::Finalized { meeting: f.meeting.clone(), ok });
                            break true;
                        }
                        Ok(_) => continue,
                        Err(TryRecvError::Empty) => break false,
                        // No `Finalized` will come (stop failed or the session is gone).
                        Err(TryRecvError::Disconnected) => break true,
                    }
                };
                if done {
                    f.events = None;
                }
            }
            if let Some(rx) = &f.live {
                // Without a meeting id, an older transcript's events would mix into the newest one's.
                let forward = newest == Some(&f.meeting);
                let done = loop {
                    match rx.try_recv() {
                        Ok(ev) => {
                            let saved = ev == LiveEvent::Saved;
                            if forward {
                                out.push(AppEvent::Live(ev));
                            }
                            if saved {
                                out.push(AppEvent::TranscriptSaved(f.meeting.clone()));
                                break true;
                            }
                        }
                        Err(TryRecvError::Empty) => break false,
                        // The finish thread died before `Saved`.
                        Err(TryRecvError::Disconnected) => break true,
                    }
                };
                if done {
                    f.live = None;
                }
            }
            f.events.is_some() || f.live.is_some()
        });
        out
    }
}

/// "Meeting 2026-12-20 14:03" in local time, or "Zoom meeting 2026-12-20 14:03" when the call is
/// in the meeting app `app`.
fn meeting_title(app: Option<&str>) -> String {
    let what = app.map_or_else(|| tr("Meeting").to_owned(), |app| trf!("{app} meeting", app = app));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as libc::time_t).unwrap_or(0);
    // SAFETY: `tm` is a plain C struct, fully written by `localtime_r` on success.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call.
    if unsafe { libc::localtime_r(&now, &mut tm) }.is_null() {
        return what;
    }
    format!("{what} {:04}-{:02}-{:02} {:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min)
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
                    .ok_or_else(|| trf!("The window “{title}” ({app}) is no longer open", title = t.title, app = t.app))?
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

    fn apps_using_mic(&self) -> Vec<String> {
        tmee_capture::macos::processes_using_mic()
    }
}

/// Production speech and translation: Apple's on-device frameworks through TmeeKit.
#[cfg(target_os = "macos")]
pub struct MacLiveFactory;

#[cfg(target_os = "macos")]
impl LiveFactory for MacLiveFactory {
    fn stt(&self) -> Arc<dyn SttEngine> {
        Arc::new(tmee_capture::macos::speech::AppleSpeech)
    }

    /// Translation framework: blocks, and hangs on the main thread.
    fn translator(&self, from: &str, to: &str) -> std::result::Result<Arc<dyn Translator>, String> {
        tmee_capture::macos::translate::AppleTranslator::new(from, to).map(|t| Arc::new(t) as Arc<dyn Translator>)
    }

    /// Only Foundation's `Locale.preferredLanguages`, no Translation framework: safe on main.
    fn preferred_language(&self) -> String {
        tmee_capture::macos::translate::preferred_language()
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[derive(Default)]
    struct Mortal {
        dead: AtomicBool,
    }

    impl Translator for Mortal {
        fn translate(&self, text: &str) -> std::result::Result<String, String> {
            if self.is_unavailable() { Err("dead".into()) } else { Ok(text.into()) }
        }
        fn is_unavailable(&self) -> bool {
            self.dead.load(Ordering::SeqCst)
        }
    }

    /// Makes one translator (or fails to), which works until `dead`.
    fn lazy(made: std::result::Result<Arc<Mortal>, String>) -> LazyTranslator {
        LazyTranslator { make: Box::new(move || made.clone().map(|t| t as Arc<dyn Translator>)), made: OnceLock::new() }
    }

    #[test]
    fn a_lazy_translator_that_cannot_be_made_is_unavailable() {
        let t = lazy(Err("Download Chinese".into()));
        assert!(!t.is_unavailable(), "not tried yet");
        assert_eq!(t.translate("hi"), Err("Download Chinese".into()));
        assert!(t.is_unavailable());
    }

    #[test]
    fn a_lazy_translator_is_as_available_as_the_one_it_made() {
        let made = Arc::<Mortal>::default();
        let t = lazy(Ok(made.clone()));
        assert!(t.translate("hi").is_ok() && !t.is_unavailable());
        made.dead.store(true, Ordering::SeqCst);
        assert!(t.translate("hi").is_err() && t.is_unavailable());
    }
}
