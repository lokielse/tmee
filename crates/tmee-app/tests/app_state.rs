//! AppState with fake sources: settings drive what is recorded and where.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tmee_app::app_state::{AppDeps, AppEvent, AppState, MicDevice, RecorderStatus, SourceFactory};
use tmee_app::settings::{CaptureTargetRef, Settings};
use tmee_capture::caf::read_caf_info;
use tmee_capture::source::{AudioSource, CaptureError, FakeAudioSource, VideoSource};
use tmee_core::finalize::Encoder;
use tmee_core::health::HealthWarning;
use tmee_core::session::SessionDeps;
use tmee_model::{AudioPreset, TrackKind};
use tmee_store::Library;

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
}

struct Env {
    _dir: tempfile::TempDir,
    lib: Library,
    settings_path: PathBuf,
    factory: FakeFactory,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::open(&dir.path().join("tmee.sqlite"), &dir.path().join("media")).unwrap();
    let settings_path = dir.path().join("settings.json");
    Env { _dir: dir, lib, settings_path, factory: FakeFactory::default() }
}

fn quiet_deps() -> SessionDeps {
    SessionDeps { encoder: None, disk_free: Box::new(|_: &Path| u64::MAX), ..SessionDeps::default() }
}

fn app(e: &Env) -> AppState {
    app_with(e, Box::new(quiet_deps))
}

fn app_with(e: &Env, session_deps: Box<dyn Fn() -> SessionDeps>) -> AppState {
    AppState::new(AppDeps { library: e.lib.clone(), settings_path: e.settings_path.clone(), sources: Box::new(e.factory.clone()), session_deps })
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
    }
    // Written on every change: a fresh load sees every choice.
    let loaded = Settings::load(&e.settings_path);
    assert_eq!(loaded.preset, AudioPreset::MicOnly);
    assert_eq!(loaded.mic_device_uid.as_deref(), Some("bt-headset"));
    assert_eq!(loaded.video, Some(target));
    assert_eq!(loaded.folder, Some(folder));
    assert!(!loaded.reminder_enabled);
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
