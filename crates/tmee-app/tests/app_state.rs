//! AppState with fake sources: settings drive what is recorded and where.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tmee_ai::cli::{AgentModel, AgentStatus, CliConfig, SignIn};
use tmee_ai::fake::FakeModel;
use tmee_ai::{AiError, ApiKey, ProviderConfig, TextModel};
use tmee_app::ai::{Ai, AiBackend};
use tmee_app::app_state::{AppDeps, AppEvent, AppState, LiveFactory, MicDevice, RecorderStatus, SourceFactory};
use tmee_app::keychain::MemoryKeys;
use tmee_app::settings::{AiSettings, CaptureTargetRef, Settings, StartView};
use tmee_capture::caf::read_caf_info;
use tmee_capture::source::{AudioSource, CaptureError, FakeAudioSource, VideoSource};
use tmee_core::finalize::Encoder;
use tmee_core::health::HealthWarning;
use tmee_core::live::LiveEvent;
use tmee_core::session::SessionDeps;
use tmee_model::fake::{FakeStt, FakeTranslator};
use tmee_model::live::{SttEngine, SttUpdate, Translator};
use tmee_model::{AudioPreset, TrackKind};
use tmee_store::{FolderContext, Library};

/// Every provider is this one model.
struct OneModel(Arc<FakeModel>);

impl AiBackend for OneModel {
    fn agent_status(&self, _: &CliConfig) -> AgentStatus {
        AgentStatus { program: None, sign_in: SignIn::Unknown }
    }
    fn agent_models(&self, _: &CliConfig) -> Vec<AgentModel> {
        Vec::new()
    }
    fn list_models(&self, _: &ProviderConfig, _: Option<&ApiKey>) -> Result<Vec<String>, AiError> {
        Ok(Vec::new())
    }
    fn build(&self, _: &ProviderConfig, _: Option<ApiKey>) -> Result<Arc<dyn TextModel>, AiError> {
        Ok(self.0.clone())
    }
}

fn one_model(model: &Arc<FakeModel>) -> Ai {
    Ai { backend: Arc::new(OneModel(model.clone())), keys: Arc::new(MemoryKeys::default()) }
}

#[derive(Debug, Clone, PartialEq)]
enum Made {
    System,
    Mic { uid: Option<String>, voice_processing: bool },
}

#[derive(Clone, Default)]
struct FakeFactory {
    made: Arc<Mutex<Vec<Made>>>,
    /// The mic fails to start, like a denied permission.
    fail_mic: bool,
    /// What `input_devices` lists (empty: listing failed).
    devices: Vec<MicDevice>,
    /// The bundle IDs of the processes that record from a microphone.
    using_mic: Vec<String>,
}

/// An audio source whose `start` fails.
struct FailingSource;

impl AudioSource for FailingSource {
    fn kind(&self) -> TrackKind {
        TrackKind::Mic
    }
    fn format(&self) -> (u32, u16) {
        (48_000, 1)
    }
    fn start(&mut self, _bus: tmee_model::FrameBus) -> Result<(), CaptureError> {
        Err(CaptureError::PermissionDenied("mic".into()))
    }
    fn stop(&mut self) -> Result<(), CaptureError> {
        Ok(())
    }
}

impl SourceFactory for FakeFactory {
    fn system_audio(&self) -> Box<dyn AudioSource> {
        self.made.lock().unwrap().push(Made::System);
        Box::new(FakeAudioSource::new(TrackKind::System, 48_000, 2, 480, Duration::from_millis(10)))
    }
    fn mic(&self, device_uid: Option<&str>, voice_processing: bool) -> Box<dyn AudioSource> {
        self.made.lock().unwrap().push(Made::Mic { uid: device_uid.map(str::to_owned), voice_processing });
        if self.fail_mic {
            return Box::new(FailingSource);
        }
        Box::new(FakeAudioSource::new(TrackKind::Mic, 48_000, 1, 480, Duration::from_millis(10)))
    }
    fn video(&self, target: &CaptureTargetRef) -> Result<Box<dyn VideoSource>, String> {
        Err(format!("{} is not available", target.title))
    }
    fn input_devices(&self) -> Vec<MicDevice> {
        self.devices.clone()
    }
    fn apps_using_mic(&self) -> Vec<String> {
        self.using_mic.clone()
    }
}

#[derive(Clone)]
struct FakeLive {
    stt: Arc<FakeStt>,
    preferred: String,
    /// `(from, to)` of every translator made.
    translators: Arc<Mutex<Vec<(String, String)>>>,
}

impl Default for FakeLive {
    fn default() -> Self {
        FakeLive { stt: Arc::new(FakeStt::new()), preferred: "zh-Hans".into(), translators: Arc::default() }
    }
}

impl LiveFactory for FakeLive {
    fn stt(&self) -> Arc<dyn SttEngine> {
        self.stt.clone()
    }
    fn translator(&self, from: &str, to: &str) -> Result<Arc<dyn Translator>, String> {
        self.translators.lock().unwrap().push((from.into(), to.into()));
        Ok(Arc::new(FakeTranslator::new()))
    }
    fn preferred_language(&self) -> String {
        self.preferred.clone()
    }
}

struct Env {
    _dir: tempfile::TempDir,
    lib: Library,
    settings_path: PathBuf,
    factory: FakeFactory,
    live: FakeLive,
    ai: Ai,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::open(&dir.path().join("tmee.sqlite"), &dir.path().join("media")).unwrap();
    let settings_path = dir.path().join("settings.json");
    let ai = one_model(&Arc::new(FakeModel::answering(&["OK"])));
    Env { _dir: dir, lib, settings_path, factory: FakeFactory::default(), live: FakeLive::default(), ai }
}

fn spoken(text: &str, start_s: f64) -> SttUpdate {
    SttUpdate { is_final: true, text: text.into(), start_s, end_s: start_s + 0.5 }
}

fn quiet_deps() -> SessionDeps {
    SessionDeps { encoder: None, disk_free: Box::new(|_: &Path| u64::MAX), ..SessionDeps::default() }
}

fn app(e: &Env) -> AppState {
    app_with(e, Box::new(quiet_deps))
}

fn app_with(e: &Env, session_deps: Box<dyn Fn() -> SessionDeps>) -> AppState {
    AppState::new(AppDeps {
        library: e.lib.clone(),
        settings_path: e.settings_path.clone(),
        sources: Box::new(e.factory.clone()),
        session_deps,
        live: Arc::new(e.live.clone()),
        ai: e.ai.clone(),
    })
}

/// Copies the CAF after a delay, so `Finalized` comes well after `Stopped`.
struct SlowCopyEncoder;

impl Encoder for SlowCopyEncoder {
    fn encode(&self, src: &Path, dst: &Path, _channels: u16) -> tmee_core::Result<()> {
        std::thread::sleep(Duration::from_millis(300));
        std::fs::copy(src, dst)?;
        Ok(())
    }
    fn duration_ms(&self, path: &Path) -> Option<u64> {
        read_caf_info(path).ok().map(|i| i.duration_ms())
    }
}

/// Polls until idle and not finishing (or 5 s), collecting the events.
fn poll_until_settled(app: &mut AppState) -> Vec<AppEvent> {
    let mut events = Vec::new();
    for _ in 0..250 {
        events.extend(app.poll());
        if app.status() == RecorderStatus::Idle && !app.is_finishing() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    events
}

fn assert_auto_stopped(e: &Env, app: &mut AppState) {
    let events = poll_until_settled(app);
    assert_eq!(app.status(), RecorderStatus::Idle, "events: {events:?}");
    assert!(!app.is_finishing());
    assert!(app.warnings().iter().any(|w| matches!(w, HealthWarning::DiskCritical { .. })));
    let critical = events.iter().position(|ev| matches!(ev, AppEvent::Health(HealthWarning::DiskCritical { .. })));
    let stopped = events.iter().position(|ev| matches!(ev, AppEvent::AutoStopped(_)));
    let finalized = events.iter().position(|ev| matches!(ev, AppEvent::Finalized { ok: true, .. }));
    assert!(critical.is_some() && stopped.is_some() && finalized.is_some(), "events: {events:?}");
    assert!(critical < stopped && stopped < finalized, "events: {events:?}");
    let Some(AppEvent::AutoStopped(id)) = stopped.map(|i| events[i].clone()) else { unreachable!() };
    assert_eq!(e.lib.meeting(&id).unwrap().status, tmee_model::MeetingStatus::Ready);
    assert!(app.stop().is_err(), "nothing left to stop");
}

#[test]
fn start_uses_saved_preset_and_folder() {
    let e = env();
    let folder = e.lib.create_folder("Standups").unwrap();
    let saved = Settings { preset: AudioPreset::MicOnly, folder: Some(folder.clone()), mic_device_uid: Some("usb-mic".into()), ..Settings::default() };
    saved.save(&e.settings_path).unwrap();

    let mut app = app(&e);
    app.start_recording().unwrap();
    std::thread::sleep(Duration::from_millis(150));
    let id = app.stop().unwrap();

    let m = e.lib.meeting(&id).unwrap();
    assert_eq!(m.audio_preset, AudioPreset::MicOnly);
    assert_eq!(m.folder, folder);
    assert_eq!(*e.factory.made.lock().unwrap(), vec![Made::Mic { uid: Some("usb-mic".into()), voice_processing: false }]);
}

/// The title a recording that starts now gets, when `using_mic` record from a microphone.
fn title_with(using_mic: &[&str]) -> String {
    let mut e = env();
    e.factory.using_mic = using_mic.iter().map(|id| id.to_string()).collect();
    let mut app = app(&e);
    app.start_recording().unwrap();
    let id = app.stop().unwrap();
    e.lib.meeting(&id).unwrap().title
}

/// Whether `text` is a local date and time like "2026-12-20 14:03".
fn is_date_and_time(text: &str) -> bool {
    let shape: String = text.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
    shape == "0000-00-00 00:00"
}

#[test]
fn a_recording_is_named_after_the_meeting_app_that_uses_the_microphone() {
    let title = title_with(&["com.apple.VoiceMemos", "us.zoom.xos"]);
    let when = title.strip_prefix("Zoom meeting ").unwrap_or_else(|| panic!("{title}"));
    assert!(is_date_and_time(when), "{title}");
}

#[test]
fn a_recording_without_a_meeting_app_is_a_meeting() {
    for using_mic in [&[][..], &["com.google.Chrome.helper"], &["com.apple.VoiceMemos"]] {
        let title = title_with(using_mic);
        let when = title.strip_prefix("Meeting ").unwrap_or_else(|| panic!("{title}"));
        assert!(is_date_and_time(when), "{title}");
    }
}

#[test]
fn pause_resume_status_transitions() {
    let e = env();
    let mut app = app(&e);
    assert_eq!(app.status(), RecorderStatus::Idle);

    app.start_recording().unwrap();
    assert!(matches!(app.status(), RecorderStatus::Recording { .. }));
    assert!(app.start_recording().is_err(), "a second start while recording must fail");

    std::thread::sleep(Duration::from_millis(100));
    app.pause();
    let RecorderStatus::Paused { elapsed: at_pause } = app.status() else { panic!("expected Paused, got {:?}", app.status()) };
    assert!(at_pause >= Duration::from_millis(80), "elapsed {at_pause:?}");
    std::thread::sleep(Duration::from_millis(150));
    let RecorderStatus::Paused { elapsed: still } = app.status() else { panic!("expected Paused") };
    assert!(still.abs_diff(at_pause) < Duration::from_millis(20), "elapsed must not change while paused: {at_pause:?} -> {still:?}");

    app.resume();
    assert!(matches!(app.status(), RecorderStatus::Recording { .. }));

    app.stop().unwrap();
    assert_eq!(app.status(), RecorderStatus::Idle);
    assert!(app.stop().is_err(), "stop while idle must fail");
}

#[test]
fn stop_returns_meeting_in_selected_folder() {
    let e = env();
    let folder = e.lib.create_folder("Clients").unwrap();
    let mut app = app(&e);
    app.set_folder(Some(folder.clone())).unwrap();

    app.start_recording().unwrap();
    std::thread::sleep(Duration::from_millis(150));
    let id = app.stop().unwrap();

    let m = e.lib.meeting(&id).unwrap();
    assert_eq!(m.folder, folder);
    assert_eq!(m.audio_preset, AudioPreset::SystemAndMic);
    let made = e.factory.made.lock().unwrap().clone();
    assert_eq!(made, vec![Made::System, Made::Mic { uid: None, voice_processing: true }]);
    let kinds: Vec<_> = e.lib.tracks(&id).unwrap().into_iter().map(|t| t.kind).collect();
    assert!(kinds.contains(&TrackKind::System) && kinds.contains(&TrackKind::Mic), "tracks: {kinds:?}");
}

#[test]
fn deleted_folder_falls_back_to_inbox() {
    let e = env();
    let folder = e.lib.create_folder("Gone").unwrap();
    let mut app = app(&e);
    app.set_folder(Some(folder.clone())).unwrap();
    e.lib.delete_folder(&folder).unwrap();

    app.start_recording().unwrap();
    let id = app.stop().unwrap();
    assert_eq!(e.lib.meeting(&id).unwrap().folder, e.lib.inbox());
}

#[test]
fn mic_only_preset_starts_single_mic_source_without_voice_processing() {
    let e = env();
    let mut app = app(&e);
    app.set_preset(AudioPreset::MicOnly).unwrap();
    app.start_recording().unwrap();
    std::thread::sleep(Duration::from_millis(150));
    let id = app.stop().unwrap();

    assert_eq!(*e.factory.made.lock().unwrap(), vec![Made::Mic { uid: None, voice_processing: false }]);
    let kinds: Vec<_> = e.lib.tracks(&id).unwrap().into_iter().map(|t| t.kind).collect();
    assert_eq!(kinds, vec![TrackKind::Mic]);
}

#[test]
fn settings_persist_last_choices() {
    let e = env();
    let folder = e.lib.create_folder("1:1s").unwrap();
    let target = CaptureTargetRef { kind: tmee_model::VideoTargetKind::Display, id: 1, title: "Display 1".into(), app: String::new() };
    {
        let mut app = app(&e);
        app.set_preset(AudioPreset::MicOnly).unwrap();
        app.set_mic_device(Some("bt-headset".into())).unwrap();
        app.set_video(Some(target.clone())).unwrap();
        app.set_folder(Some(folder.clone())).unwrap();
        app.set_reminder_enabled(false).unwrap();
        app.set_identify_speakers(true).unwrap();
    }
    // Written on every change: a fresh load sees every choice.
    let loaded = Settings::load(&e.settings_path);
    assert_eq!(loaded.preset, AudioPreset::MicOnly);
    assert_eq!(loaded.mic_device_uid.as_deref(), Some("bt-headset"));
    assert_eq!(loaded.video, Some(target));
    assert_eq!(loaded.folder, Some(folder));
    assert!(!loaded.reminder_enabled);
    assert!(loaded.identify_speakers);
    assert_eq!(loaded.hotkey, "Ctrl+Alt+Cmd+R");
    assert_eq!(app(&e).settings(), &loaded);
}

#[test]
fn settings_defaults_and_corrupt_file() {
    let e = env();
    let d = Settings::load(&e.settings_path);
    assert_eq!(d, Settings::default());
    assert_eq!(d.preset, AudioPreset::SystemAndMic);
    assert_eq!(d.video, None);
    assert_eq!(d.folder, None);
    assert_eq!(d.hotkey, "Ctrl+Alt+Cmd+R");
    assert!(d.reminder_enabled);

    std::fs::write(&e.settings_path, b"{not json").unwrap();
    assert_eq!(Settings::load(&e.settings_path), Settings::default());
    // Unknown and missing keys are tolerated.
    std::fs::write(&e.settings_path, br#"{"preset":"mic_only","future_key":1}"#).unwrap();
    let s = Settings::load(&e.settings_path);
    assert_eq!(s.preset, AudioPreset::MicOnly);
    assert_eq!(s.hotkey, "Ctrl+Alt+Cmd+R");
}

#[test]
fn unavailable_video_target_records_audio_and_reports_it() {
    let e = env();
    let mut app = app(&e);
    let target = CaptureTargetRef { kind: tmee_model::VideoTargetKind::Window, id: 42, title: "Closed window".into(), app: "Teams".into() };
    app.set_video(Some(target)).unwrap();
    app.start_recording().unwrap();
    let events = app.poll();
    assert!(events.iter().any(|ev| matches!(ev, AppEvent::VideoFailed(r) if r.contains("Closed window"))), "events: {events:?}");
    std::thread::sleep(Duration::from_millis(150));
    let id = app.stop().unwrap();
    assert!(!e.lib.meeting(&id).unwrap().has_video);
}

#[test]
fn stop_waits_for_finalized_before_finishing_clears() {
    let e = env();
    let mut app = app(&e);
    app.start_recording().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let id = app.stop().unwrap();
    // Without an encoder `Finalized` is sent right away; it is only observed through `poll`.
    let mut finalized = None;
    for _ in 0..50 {
        for ev in app.poll() {
            if let AppEvent::Finalized { meeting, ok } = ev {
                finalized = Some((meeting, ok));
            }
        }
        if !app.is_finishing() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!app.is_finishing());
    assert_eq!(finalized, Some((id, true)));
}

#[test]
fn elapsed_format_switches_to_hours() {
    use tmee_app::app_state::format_elapsed;
    assert_eq!(format_elapsed(Duration::from_secs(0)), "00:00");
    assert_eq!(format_elapsed(Duration::from_millis(83_900)), "01:23");
    assert_eq!(format_elapsed(Duration::from_secs(3599)), "59:59");
    assert_eq!(format_elapsed(Duration::from_secs(3600)), "1:00:00");
    assert_eq!(format_elapsed(Duration::from_secs(4 * 3600 + 5 * 60 + 6)), "4:05:06");
}

#[test]
fn disk_critical_auto_stop_goes_idle_finalized_before_stopped() {
    // Without an encoder the session sends `Finalized` before `Stopped`.
    let e = env();
    let mut app = app_with(&e, Box::new(|| SessionDeps { encoder: None, disk_free: Box::new(|_: &Path| 100_000_000), ..SessionDeps::default() }));
    app.start_recording().unwrap();
    assert_auto_stopped(&e, &mut app);
}

#[test]
fn disk_critical_auto_stop_goes_idle_finalized_after_stopped() {
    let e = env();
    let mut app = app_with(
        &e,
        Box::new(|| SessionDeps { encoder: Some(Arc::new(SlowCopyEncoder)), disk_free: Box::new(|_: &Path| 100_000_000), ..SessionDeps::default() }),
    );
    app.start_recording().unwrap();
    assert_auto_stopped(&e, &mut app);
}

#[test]
fn start_failure_leaves_status_idle() {
    let mut e = env();
    e.factory.fail_mic = true;
    let mut app = app(&e);
    app.set_preset(AudioPreset::MicOnly).unwrap(); // the only source fails
    let target = CaptureTargetRef { kind: tmee_model::VideoTargetKind::Window, id: 7, title: "Gone".into(), app: "Teams".into() };
    app.set_video(Some(target)).unwrap();
    assert!(app.start_recording().is_err());
    assert_eq!(app.status(), RecorderStatus::Idle);
    assert!(!app.is_finishing());
    assert_eq!(app.poll(), vec![], "no video failure reported for a recording that never started");
    assert!(app.stop().is_err());
    assert!(e.lib.list_meetings(None).unwrap().is_empty(), "a failed start leaves no meeting");
}

#[test]
fn no_recording_starts_while_the_recordings_move() {
    let e = env();
    let mut app = app(&e);
    assert!(!app.is_moving());
    app.set_moving(true);
    let refused = app.start_recording().unwrap_err();
    assert!(matches!(refused, tmee_app::app_state::Error::Moving), "{refused}");
    assert!(refused.to_string().contains("moving the recordings"), "{refused}");
    assert_eq!(app.status(), RecorderStatus::Idle);
    assert!(e.factory.made.lock().unwrap().is_empty(), "no source was even made");
    assert!(e.lib.list_meetings(None).unwrap().is_empty(), "and no meeting");

    app.set_moving(false);
    app.start_recording().unwrap();
    app.stop().unwrap();
    poll_until_settled(&mut app);
}

#[test]
fn moved_recordings_are_written_to_the_settings_before_the_library_looks_elsewhere() {
    let e = env();
    let dir = e.settings_path.parent().unwrap().to_owned();
    let (old, new) = (dir.join("media"), dir.join("on a disk"));
    let mut app = app(&e);
    app.set_reminder_enabled(false).unwrap();

    app.moved_recordings(&new, Some(new.clone()), Some(old.clone())).unwrap();
    assert_eq!(e.lib.media_root(), new, "every handle of the library follows");
    let saved = Settings::load(&e.settings_path);
    assert_eq!((saved.media_root.as_deref(), saved.media_left_at.as_deref(), saved.media_away_at.as_deref()), (Some(new.as_path()), Some(old.as_path()), None));
    assert!(!saved.reminder_enabled, "the other choices stay");
    assert_eq!(app.settings(), &saved);
    assert!(!new.exists(), "nothing is made by saying where the recordings are");

    // Back to the folder a new user has: the settings name none, and nothing is left behind.
    app.moved_recordings(&old, None, None).unwrap();
    assert_eq!(e.lib.media_root(), old);
    let saved = Settings::load(&e.settings_path);
    assert_eq!((saved.media_root, saved.media_left_at), (None, None));
}

#[test]
fn recordings_that_cannot_be_written_down_as_moved_stay_where_they_were() {
    let e = env();
    let dir = e.settings_path.parent().unwrap().to_owned();
    let (old, new) = (dir.join("media"), dir.join("on a disk"));
    let mut app = app(&e);
    app.set_reminder_enabled(false).unwrap();
    let before = std::fs::read(&e.settings_path).unwrap();

    // The settings cannot be written: a folder is where their temporary file goes.
    std::fs::create_dir(e.settings_path.with_extension("json.tmp")).unwrap();
    let failed = app.moved_recordings(&new, Some(new.clone()), Some(old.clone()));
    assert!(matches!(failed, Err(tmee_app::app_state::Error::Settings(_))), "{failed:?}");
    assert_eq!(e.lib.media_root(), old, "the library is where the next launch will look for it");
    assert_eq!((app.settings().media_root.clone(), app.settings().media_left_at.clone()), (None, None));
    assert_eq!(std::fs::read(&e.settings_path).unwrap(), before);
}

#[test]
fn a_folder_that_was_away_is_no_longer_away_once_the_recordings_are_in_it() {
    let e = env();
    let dir = e.settings_path.parent().unwrap().to_owned();
    let (default, away, third) = (dir.join("media"), dir.join("disk/Tmee"), dir.join("third"));
    Settings { media_away_at: Some(away.clone()), ..Settings::default() }.save(&e.settings_path).unwrap();
    let mut app = app(&e);

    // To some other folder: the earlier recordings are still only where they were.
    app.moved_recordings(&third, Some(third.clone()), Some(default.clone())).unwrap();
    assert_eq!(Settings::load(&e.settings_path).media_away_at.as_deref(), Some(away.as_path()));

    // To that folder, written another way.
    std::fs::create_dir_all(&away).unwrap();
    let written = dir.join("disk/../disk/Tmee");
    app.moved_recordings(&written, Some(written.clone()), Some(third.clone())).unwrap();
    let saved = Settings::load(&e.settings_path);
    assert_eq!((saved.media_away_at, saved.media_left_at.as_deref()), (None, Some(third.as_path())));
}

#[test]
fn failed_mic_keeps_recording_system_audio_and_reports_it() {
    let mut e = env();
    e.factory.fail_mic = true;
    let mut app = app(&e);
    app.start_recording().unwrap();
    assert!(matches!(app.status(), RecorderStatus::Recording { .. }));
    let events = app.poll();
    assert!(events.iter().any(|ev| matches!(ev, AppEvent::SourceFailed(TrackKind::Mic, _))), "events: {events:?}");
    std::thread::sleep(Duration::from_millis(150));
    let id = app.stop().unwrap();
    let kinds: Vec<_> = e.lib.tracks(&id).unwrap().into_iter().map(|t| t.kind).collect();
    assert_eq!(kinds, vec![TrackKind::System]);
}

fn device(uid: &str, name: &str, is_default: bool) -> MicDevice {
    MicDevice { uid: uid.into(), name: name.into(), is_default }
}

#[test]
fn missing_saved_mic_falls_back_to_the_default_input() {
    let mut e = env();
    e.factory.devices = vec![device("builtin", "MacBook Pro Microphone", true), device("usb", "USB Mic", false)];
    let mut app = app(&e);
    app.set_mic_device(Some("bt-headset".into())).unwrap();
    app.start_recording().unwrap();
    let events = app.poll();
    assert!(
        events.contains(&AppEvent::MicFallback { using: "MacBook Pro Microphone".into() }),
        "events: {events:?}"
    );
    app.stop().unwrap();
    let made = e.factory.made.lock().unwrap().clone();
    assert_eq!(made, vec![Made::System, Made::Mic { uid: None, voice_processing: true }]);
    assert_eq!(app.settings().mic_device_uid.as_deref(), Some("bt-headset"), "the choice is kept for when the headset is back");
}

#[test]
fn available_saved_mic_is_used() {
    let mut e = env();
    e.factory.devices = vec![device("builtin", "MacBook Pro Microphone", true), device("usb", "USB Mic", false)];
    let mut app = app(&e);
    app.set_mic_device(Some("usb".into())).unwrap();
    app.start_recording().unwrap();
    assert!(!app.poll().iter().any(|ev| matches!(ev, AppEvent::MicFallback { .. })));
    app.stop().unwrap();
    assert_eq!(e.factory.made.lock().unwrap()[1], Made::Mic { uid: Some("usb".into()), voice_processing: true });
}

#[test]
fn quit_waits_for_finishing_but_not_past_the_deadline() {
    use tmee_app::app_state::{QUIT_DEADLINE, quit_ready};
    let rec = RecorderStatus::Recording { elapsed: Duration::from_secs(3) };
    assert!(quit_ready(RecorderStatus::Idle, false, Duration::ZERO));
    assert!(!quit_ready(RecorderStatus::Idle, true, Duration::from_secs(1)));
    assert!(!quit_ready(rec, false, Duration::from_secs(1)));
    assert!(!quit_ready(RecorderStatus::Idle, true, QUIT_DEADLINE - Duration::from_millis(1)));
    assert!(quit_ready(RecorderStatus::Idle, true, QUIT_DEADLINE));
    assert!(quit_ready(rec, true, QUIT_DEADLINE + Duration::from_secs(1)));
}

/// Polls until `done` holds for the collected events (or 5 s).
fn poll_until(app: &mut AppState, done: impl Fn(&[AppEvent]) -> bool) -> Vec<AppEvent> {
    let mut events = Vec::new();
    for _ in 0..250 {
        events.extend(app.poll());
        if done(&events) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    events
}

fn live_events(events: &[AppEvent]) -> Vec<&LiveEvent> {
    events.iter().filter_map(|ev| if let AppEvent::Live(l) = ev { Some(l) } else { None }).collect()
}

#[test]
fn recording_starts_live_pipeline_with_languages() {
    let mut e = env();
    // The system track has two channels, the microphone one.
    e.live.stt = Arc::new(FakeStt::new().script(vec![spoken("Hello everyone.", 0.0)]).script_for(1, vec![spoken("Good morning.", 0.0)]));
    let mut app = app(&e);
    assert_eq!(app.user_language(), "zh-Hans", "follows the OS when not set");
    assert_eq!(app.current_meeting(), None);
    app.start_recording().unwrap();
    let id = app.current_meeting().expect("recording");

    let m = e.lib.meeting(&id).unwrap();
    assert_eq!(m.language.as_deref(), Some("en-US"));
    assert_eq!(m.translate_to.as_deref(), Some("zh-Hans"));

    let events = poll_until(&mut app, |evs| live_events(evs).iter().any(|l| matches!(l, LiveEvent::Translated { text, .. } if text == "[zh] Hello everyone.")));
    let live = live_events(&events);
    assert!(live.contains(&&LiveEvent::Listening), "events: {events:?}");
    let Some(LiveEvent::Final(seg)) = live.iter().find(|l| matches!(l, LiveEvent::Final(s) if s.track == TrackKind::System)) else { panic!("no final: {events:?}") };
    assert_eq!(seg.meeting, id);
    assert_eq!(seg.text, "Hello everyone.");
    assert!(live.contains(&&LiveEvent::Translated { id: seg.id.clone(), text: "[zh] Hello everyone.".into() }), "events: {events:?}");
    assert_eq!(*e.live.translators.lock().unwrap(), vec![("en-US".to_owned(), "zh-Hans".to_owned())]);

    assert_eq!(app.stop().unwrap(), id);
    assert_eq!(app.current_meeting(), None);
    let events = poll_until_settled(&mut app);
    assert!(events.contains(&AppEvent::TranscriptSaved(id.clone())), "events: {events:?}");
    // Both tracks' streams run their script.
    let tracks: Vec<_> = e.lib.segments(&id).unwrap().into_iter().map(|s| s.track).collect();
    assert!(tracks.len() == 2 && tracks.contains(&TrackKind::Mic) && tracks.contains(&TrackKind::System), "tracks: {tracks:?}");
}

/// The provider chosen for translation gets every sentence, with what the folder says.
#[test]
fn a_chosen_provider_translates_the_recording() {
    let mut e = env();
    e.live.stt = Arc::new(FakeStt::new().script(vec![spoken("Hello everyone.", 0.0)]));
    let model = Arc::new(FakeModel::answering(&["大家好。"]));
    e.ai = one_model(&model);
    let folder = e.lib.create_folder("Atlas").unwrap();
    e.lib.set_folder_context(&folder, &FolderContext { brief: String::new(), glossary: "Priya: data lead".into(), template: None }).unwrap();
    let mut app = app(&e);
    app.set_folder(Some(folder)).unwrap();
    let provider = tmee_ai::presets().into_iter().find(|p| p.id == "ollama").unwrap();
    app.set_ai(AiSettings { translation_provider: Some(provider.id.clone()), providers: vec![provider], ..AiSettings::default() }).unwrap();
    app.start_recording().unwrap();

    let events = poll_until(&mut app, |evs| live_events(evs).iter().any(|l| matches!(l, LiveEvent::Translated { .. })));
    assert!(live_events(&events).iter().any(|l| matches!(l, LiveEvent::Translated { text, .. } if text == "大家好。")), "events: {events:?}");
    assert!(e.live.translators.lock().unwrap().is_empty(), "macOS does not translate as well");
    let sent = model.requests.lock().unwrap()[0].clone();
    assert!(sent.system.contains("from en-US to zh-Hans"), "{}", sent.system);
    assert!(sent.user.contains("<glossary>\nPriya: data lead\n</glossary>") && sent.user.contains("Hello everyone."), "{}", sent.user);

    app.stop().unwrap();
    poll_until_settled(&mut app);
}

#[test]
fn same_language_disables_translation() {
    let mut e = env();
    e.live.stt = Arc::new(FakeStt::new().script(vec![spoken("Hello.", 0.0)]));
    let mut app = app(&e);
    app.set_user_language(Some("en-GB".into())).unwrap();
    assert_eq!(app.user_language(), "en-GB");
    app.start_recording().unwrap();
    let id = app.current_meeting().unwrap();
    let m = e.lib.meeting(&id).unwrap();
    assert_eq!(m.language.as_deref(), Some("en-US"));
    assert_eq!(m.translate_to, None);
    poll_until(&mut app, |evs| live_events(evs).iter().any(|l| matches!(l, LiveEvent::Final(_))));
    app.stop().unwrap();
    let events = poll_until_settled(&mut app);
    assert!(!live_events(&events).iter().any(|l| matches!(l, LiveEvent::Translated { .. } | LiveEvent::TranslationUnavailable(_))));
    assert!(e.live.translators.lock().unwrap().is_empty());

    // Translation switched off: a different language still is not translated.
    app.set_user_language(None).unwrap();
    app.set_translation_enabled(false).unwrap();
    app.start_recording().unwrap();
    let id = app.current_meeting().unwrap();
    assert_eq!(e.lib.meeting(&id).unwrap().translate_to, None);
    app.stop().unwrap();
    poll_until_settled(&mut app);
    assert!(e.live.translators.lock().unwrap().is_empty());
}

#[test]
fn a_recording_is_in_the_language_of_its_folder() {
    let mut e = env();
    e.live.stt = Arc::new(FakeStt::new().script(vec![spoken("Guten Morgen.", 0.0)]));
    let folder = e.lib.create_folder("Kunden").unwrap();
    e.lib.set_folder_language(&folder, Some("de-DE")).unwrap();
    let mut app = app(&e);
    assert_eq!((app.folder_language(), app.meeting_language().as_str()), (None, "en-US"));

    app.set_folder(Some(folder.clone())).unwrap();
    assert_eq!(app.folder_language(), Some(("Kunden".to_owned(), "de-DE".to_owned())));
    assert_eq!(app.meeting_language(), "de-DE");
    assert_eq!(app.settings().meeting_language, "en-US", "what the other recordings are in stays");

    app.start_recording().unwrap();
    let id = app.current_meeting().unwrap();
    let m = e.lib.meeting(&id).unwrap();
    assert_eq!((m.language.as_deref(), m.translate_to.as_deref()), (Some("de-DE"), Some("zh-Hans")));
    poll_until(&mut app, |evs| live_events(evs).iter().any(|l| matches!(l, LiveEvent::Translated { .. })));
    assert_eq!(*e.live.translators.lock().unwrap(), vec![("de-DE".to_owned(), "zh-Hans".to_owned())]);
    app.stop().unwrap();
    poll_until_settled(&mut app);

    // A folder in the user's own language: nothing to translate.
    e.lib.set_folder_language(&folder, Some("zh-Hans")).unwrap();
    app.start_recording().unwrap();
    let id = app.current_meeting().unwrap();
    let m = e.lib.meeting(&id).unwrap();
    assert_eq!((m.language.as_deref(), m.translate_to.as_deref()), (Some("zh-Hans"), None));
    app.stop().unwrap();
    poll_until_settled(&mut app);

    // The other folders' recordings are in the language chosen for recordings.
    app.set_folder(None).unwrap();
    assert_eq!((app.folder_language(), app.meeting_language().as_str()), (None, "en-US"));
    app.start_recording().unwrap();
    let id = app.current_meeting().unwrap();
    assert_eq!(e.lib.meeting(&id).unwrap().language.as_deref(), Some("en-US"));
    app.stop().unwrap();
    poll_until_settled(&mut app);
}

#[test]
fn a_folder_that_is_gone_leaves_its_language_to_the_inbox() {
    let e = env();
    let folder = e.lib.create_folder("Kunden").unwrap();
    e.lib.set_folder_language(&folder, Some("de-DE")).unwrap();
    let mut app = app(&e);
    app.set_folder(Some(folder.clone())).unwrap();
    e.lib.delete_folder(&folder).unwrap();
    assert_eq!((app.folder_language(), app.meeting_language().as_str()), (None, "en-US"));

    e.lib.set_folder_language(&e.lib.inbox(), Some("fr-FR")).unwrap();
    assert_eq!(app.folder_language(), Some(("Inbox".to_owned(), "fr-FR".to_owned())));
    assert_eq!(app.meeting_language(), "fr-FR");
}

#[test]
fn live_off_starts_no_pipeline() {
    let e = env();
    let mut app = app(&e);
    app.set_live_transcript(false).unwrap();
    app.start_recording().unwrap();
    std::thread::sleep(Duration::from_millis(150));
    let id = app.stop().unwrap();
    let events = poll_until_settled(&mut app);
    assert!(live_events(&events).is_empty(), "events: {events:?}");
    assert!(!events.contains(&AppEvent::TranscriptSaved(id.clone())));
    assert_eq!(e.live.stt.pushed_frames(), 0);
    assert_eq!(e.lib.meeting(&id).unwrap().language.as_deref(), Some("en-US"), "languages are stored anyway");
}

#[test]
fn finishing_waits_for_transcript() {
    let mut e = env();
    e.live.stt = Arc::new(FakeStt::new().slow_finish(Duration::from_millis(300)));
    let mut app = app(&e);
    app.start_recording().unwrap();
    poll_until(&mut app, |evs| live_events(evs).contains(&&LiveEvent::Listening));
    assert!(app.finishing_meetings().is_empty());
    let id = app.stop().unwrap();
    assert_eq!(app.finishing_meetings(), std::slice::from_ref(&id));

    let mut finalized = false;
    let mut saved = false;
    for _ in 0..250 {
        for ev in app.poll() {
            match ev {
                AppEvent::Finalized { .. } => finalized = true,
                AppEvent::TranscriptSaved(m) => {
                    assert_eq!(m, id);
                    saved = true;
                }
                _ => {}
            }
        }
        if saved {
            break;
        }
        assert!(app.is_finishing(), "finishing until the transcript is saved (finalized: {finalized})");
        assert_eq!(app.finishing_meetings(), std::slice::from_ref(&id));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(finalized && saved);
    assert!(!app.is_finishing());
    assert!(app.finishing_meetings().is_empty());
}

/// Without a meeting id in `AppEvent::Live`, an older meeting's events would end up in the newest
/// recording's transcript.
#[test]
fn only_the_newest_recordings_live_events_are_forwarded() {
    let mut e = env();
    e.live.stt = Arc::new(FakeStt::new().slow_finish(Duration::from_millis(300)));
    let mut app = app(&e);
    let mut record = || {
        app.start_recording().unwrap();
        poll_until(&mut app, |evs| live_events(evs).contains(&&LiveEvent::Listening));
        app.stop().unwrap()
    };
    let (first, second) = (record(), record());
    let events = poll_until_settled(&mut app);
    for id in [first, second] {
        assert!(events.contains(&AppEvent::TranscriptSaved(id)), "events: {events:?}");
    }
    assert_eq!(live_events(&events).iter().filter(|l| ***l == LiveEvent::Saved).count(), 1, "events: {events:?}");
}

#[test]
fn old_settings_file_loads_with_new_defaults() {
    let e = env();
    std::fs::write(
        &e.settings_path,
        br#"{"preset":"mic_only","mic_device_uid":null,"video":null,"folder":null,"hotkey":"Ctrl+Alt+Cmd+R","reminder_enabled":false,"permissions_explained":true}"#,
    )
    .unwrap();
    let s = Settings::load(&e.settings_path);
    assert_eq!(s.preset, AudioPreset::MicOnly);
    assert!(!s.reminder_enabled && s.permissions_explained);
    assert!(!s.identify_speakers);
    assert_eq!(s.meeting_language, "en-US");
    assert_eq!(s.user_language, None);
    assert!(s.translation_enabled && s.live_transcript);
    assert_eq!(s.start_view, StartView::Captions);
    assert_eq!(s.captions_bounds, None);

    let mut app = app(&e);
    app.set_meeting_language("de-DE".into()).unwrap();
    app.set_start_view(StartView::MenuBarOnly).unwrap();
    app.set_captions_bounds(Some([10.0, 20.0, 600.0, 120.0])).unwrap();
    let json = std::fs::read_to_string(&e.settings_path).unwrap();
    assert!(json.contains(r#""start_view": "menu_bar_only""#), "{json}");
    let loaded = Settings::load(&e.settings_path);
    assert_eq!(loaded.meeting_language, "de-DE");
    assert_eq!(loaded.captions_bounds, Some([10.0, 20.0, 600.0, 120.0]));
    assert_eq!(&loaded, app.settings());
}

#[test]
fn settings_without_ai_load_with_defaults() {
    let s: Settings = serde_json::from_str(r#"{"hotkey":"Cmd+R"}"#).unwrap();
    assert_eq!(s.ai, tmee_app::settings::AiSettings::default());
    assert!(!s.ai.auto_summarize, "nothing is sent before the user asks for it");
    // Fields that later versions add are left out by this one.
    let s: Settings = serde_json::from_str(r#"{"ai":{"user_name":"Alex","later":1}}"#).unwrap();
    assert_eq!(s.ai.user_name.as_deref(), Some("Alex"));
}

#[test]
fn settings_json_never_contains_a_key() {
    use tmee_app::keychain::{KeyStore, MemoryKeys};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let mut s = Settings::default();
    s.ai.providers = tmee_ai::presets();
    s.ai.summary_provider = Some("anthropic".into());
    let keys = MemoryKeys::default();
    keys.set("anthropic", &tmee_ai::ApiKey::new("sk-secret")).unwrap();
    s.save(&path).unwrap();
    assert!(!std::fs::read_to_string(&path).unwrap().contains("sk-secret"));
    assert_eq!(Settings::load(&path), s);
    assert_eq!(keys.get("anthropic").unwrap().unwrap().expose(), "sk-secret");
    keys.delete("anthropic").unwrap();
    assert_eq!(keys.get("anthropic"), Ok(None));
}

/// Writes to the login keychain of whoever runs it, under a random name, and removes it again.
#[cfg(target_os = "macos")]
#[test]
#[ignore]
fn keychain_round_trip() {
    use tmee_app::keychain::{KeyStore, Keychain};
    let id = format!("test-{}", tmee_model::MeetingId::new().0);
    assert_eq!(Keychain.get(&id), Ok(None));
    Keychain.set(&id, &tmee_ai::ApiKey::new("one")).unwrap();
    Keychain.set(&id, &tmee_ai::ApiKey::new("two")).unwrap();
    let read = Keychain.get(&id);
    Keychain.delete(&id).unwrap();
    assert_eq!(read.unwrap().unwrap().expose(), "two");
    assert_eq!(Keychain.get(&id), Ok(None));
    Keychain.delete(&id).unwrap();
}
