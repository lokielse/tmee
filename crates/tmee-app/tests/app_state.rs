//! AppState with fake sources: settings drive what is recorded and where.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tmee_app::app_state::{AppDeps, AppEvent, AppState, RecorderStatus, SourceFactory};
use tmee_app::settings::{CaptureTargetRef, Settings};
use tmee_capture::source::{AudioSource, FakeAudioSource, VideoSource};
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
}

impl SourceFactory for FakeFactory {
    fn system_audio(&self) -> Box<dyn AudioSource> {
        self.made.lock().unwrap().push(Made::System);
        Box::new(FakeAudioSource::new(TrackKind::System, 48_000, 2, 480, Duration::from_millis(10)))
    }
    fn mic(&self, device_uid: Option<&str>, voice_processing: bool) -> Box<dyn AudioSource> {
        self.made.lock().unwrap().push(Made::Mic { uid: device_uid.map(str::to_owned), voice_processing });
        Box::new(FakeAudioSource::new(TrackKind::Mic, 48_000, 1, 480, Duration::from_millis(10)))
    }
    fn video(&self, target: &CaptureTargetRef) -> Result<Box<dyn VideoSource>, String> {
        Err(format!("{} is not available", target.title))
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
    AppState::new(AppDeps {
        library: e.lib.clone(),
        settings_path: e.settings_path.clone(),
        sources: Box::new(e.factory.clone()),
        session_deps: Box::new(quiet_deps),
    })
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
    assert!(still - at_pause < Duration::from_millis(20), "elapsed must not grow while paused: {at_pause:?} -> {still:?}");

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
    std::fs::write(&e.settings_path, br#"{"preset":"MicOnly","future_key":1}"#).unwrap();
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
