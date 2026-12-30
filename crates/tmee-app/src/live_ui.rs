//! Keeps the live UI (captions panel, main window, transcript model) in step with the recorder.
//!
//! `sync` compares the meeting being recorded with the one shown, so every way a recording starts
//! or ends (menu, hotkey, a window's button, reminder, auto-stop, failed stop) updates the UI
//! alike. `apply` feeds the pipeline's events to the transcript; those arriving after the stop
//! (last sentences, translations) still reach it, until the next recording starts a new one.

use crossbeam_channel::Sender;
use gpui_kit::{App, AppContext as _, Entity};
use tmee_capture::macos::translate::TRANSLATION_SETTINGS_URL;
use tmee_core::live::LiveEvent;
use tmee_model::MeetingId;

use crate::app_state::{AppEvent, AppState};
use crate::captions::{self, Ended};
use crate::l10n::tr_text;
use crate::library_window::{self, LiveHandle, Route};
use crate::menu_action::MenuAction;
use crate::settings::StartView;
use crate::transcript::TranscriptModel;

/// Why there is no transcript when the setting is off ("Live captions unavailable: ...").
const LIVE_OFF: &str = t!("Live Transcript is turned off in the Tmee menu");

/// Something about the live transcript to notify the user of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub id: &'static str,
    pub body: String,
    /// Opened on click.
    pub url: Option<&'static str>,
}

pub struct LiveUi {
    state: Entity<AppState>,
    /// Buttons inside windows send actions: GPUI cannot update a window that is dispatching.
    actions: Sender<MenuAction>,
    /// Of the current recording, or the last one; each recording gets its own.
    transcript: Entity<TranscriptModel>,
    /// The recording the UI shows as running.
    meeting: Option<MeetingId>,
    /// Told once per recording.
    stt_failure_told: bool,
    translation_told: bool,
    /// A provider translates the recording instead of macOS.
    translated_by_provider: bool,
}

impl LiveUi {
    pub fn new(state: Entity<AppState>, actions: Sender<MenuAction>, cx: &mut App) -> Self {
        let preset = state.read(cx).settings().preset;
        LiveUi {
            state,
            actions,
            transcript: cx.new(|_| TranscriptModel::new(preset)),
            meeting: None,
            stt_failure_told: false,
            translation_told: false,
            translated_by_provider: false,
        }
    }

    pub fn transcript(&self) -> &Entity<TranscriptModel> {
        &self.transcript
    }

    /// Brings the windows in line with the recorder. Call it after everything that may start or
    /// stop a recording, and after each `AppState::poll`; cheap when nothing changed.
    pub fn sync(&mut self, cx: &mut App) {
        let s = self.state.read(cx);
        let (current, mut finishing, lib) = (s.current_meeting(), s.finishing_meetings(), s.library().clone());
        // A self-stop can finish both encoders and transcription in one poll. Expose
        // the transition for one tick so the review and summary jobs run exactly once.
        if let Some(ended) = &self.meeting
            && current.as_ref() != Some(ended)
            && !s.stop_failed(ended)
            && !finishing.contains(ended)
        {
            finishing.push(ended.clone());
        }
        // Before the reloads below, which must know what is still being written.
        library_window::set_finishing(finishing, &lib, cx);
        if current == self.meeting {
            return;
        }
        if let Some(ended) = self.meeting.take() {
            library_window::set_live(None, cx);
            let ok = !self.state.read(cx).stop_failed(&ended);
            captions::set_ended(Some(Ended { meeting: ended, ok }), cx);
        }
        if let Some(meeting) = current {
            self.started(meeting, cx);
        }
    }

    fn started(&mut self, meeting: MeetingId, cx: &mut App) {
        let settings = self.state.read(cx).settings().clone();
        // As `AppState` chose when the recording started.
        let by_provider = settings.ai.translation_provider().is_some();
        self.translated_by_provider = by_provider;
        self.transcript = cx.new(|_| {
            let mut m = TranscriptModel::new(settings.preset).translated_by_provider(by_provider);
            if !settings.live_transcript {
                m.apply(&LiveEvent::SttFailed { track: None, reason: LIVE_OFF.into() });
            }
            m
        });
        (self.stt_failure_told, self.translation_told) = (false, false);
        self.meeting = Some(meeting.clone());
        let live = LiveHandle { meeting, model: self.transcript.clone(), actions: self.actions.clone() };
        library_window::set_live(Some(live), cx);
        // Without a live transcript there is nothing to caption; "Show Captions" then says why. A
        // panel left open from the last recording goes on with this one either way.
        if (settings.start_view == StartView::Captions && settings.live_transcript) || captions::is_open(cx) {
            self.open_captions(cx);
        }
        if settings.start_view == StartView::MainWindow {
            self.open_main(Some(Route::Live), cx);
        }
    }

    /// Feeds the live events to the transcript, redrawing once, and returns what to notify the
    /// user of.
    pub fn apply(&mut self, events: &[AppEvent], cx: &mut App) -> Vec<Notice> {
        let live: Vec<_> = events.iter().filter_map(|ev| if let AppEvent::Live(l) = ev { Some(l) } else { None }).collect();
        if live.is_empty() {
            return Vec::new();
        }
        self.transcript.update(cx, |m, cx| {
            let mut changed = false;
            for ev in &live {
                changed |= m.apply(ev);
            }
            if changed {
                cx.notify();
            }
        });
        let mut notices = Vec::new();
        for ev in live {
            match ev {
                LiveEvent::SttFailed { reason, .. } if !std::mem::replace(&mut self.stt_failure_told, true) => {
                    let reason = reason.trim_end_matches('.');
                    let body = trf!("The live transcript has a problem; the recording isn't affected. {reason}.", reason = tr_text(reason));
                    notices.push(Notice { id: "live-failed", body, url: None });
                }
                LiveEvent::TranslationUnavailable(hint) if !std::mem::replace(&mut self.translation_told, true) => {
                    let body = trf!("Live translation isn't available, so captions show the original only. {hint}", hint = tr_text(hint));
                    // A click opens where a language is downloaded; a provider is fixed in Tmee.
                    let url = (!self.translated_by_provider).then_some(TRANSLATION_SETTINGS_URL);
                    notices.push(Notice { id: "translation-unavailable", body, url });
                }
                _ => {}
            }
        }
        notices
    }

    /// Shows or hides the captions panel; there is nothing to show without a recording.
    pub fn toggle_captions(&self, cx: &mut App) {
        if captions::is_open(cx) {
            captions::close(cx);
        } else if self.meeting.is_some() {
            self.open_captions(cx);
        }
    }

    fn open_captions(&self, cx: &mut App) {
        let bounds = self.state.read(cx).settings().captions_bounds;
        let state = self.state.clone();
        let (open_meeting, show_main) = (self.actions.clone(), self.actions.clone());
        captions::open(
            self.transcript.clone(),
            bounds,
            move |b, cx| {
                if let Err(e) = state.update(cx, |s, _| s.set_captions_bounds(Some(b))) {
                    eprintln!("tmee: {e}");
                }
            },
            move |id, _| {
                let _ = open_meeting.send(MenuAction::OpenMeeting(id));
            },
            move |_| {
                let _ = show_main.send(MenuAction::ShowMainWindow);
            },
            cx,
        );
        captions::set_ended(None, cx);
    }

    /// Opens the main window, or brings it to the front; `None`: on its last route.
    pub fn open_main(&self, route: Option<Route>, cx: &mut App) {
        let lib = self.state.read(cx).library().clone();
        // It stays closed while the recordings move; the settings say how far that is.
        if !library_window::open_route(lib, route, None, cx) {
            crate::settings_window::open(crate::settings_window::Tab::General, cx);
        }
    }

    /// The main window, on the live view while recording.
    pub fn show_main(&self, cx: &mut App) {
        self.open_main(self.meeting.is_some().then_some(Route::Live), cx);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use crossbeam_channel::{Receiver, unbounded};
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use tmee_capture::source::{AudioSource, FakeAudioSource, VideoSource};
    use tmee_core::live::LiveEvent;
    use tmee_core::session::SessionDeps;
    use tmee_model::fake::{FakeStt, FakeTranslator};
    use tmee_model::live::{Segment, SegmentId, SttEngine, Translator};
    use tmee_model::{AudioPreset, MeetingId, TrackKind};
    use tmee_store::Library;

    use super::{LiveUi, TRANSLATION_SETTINGS_URL};
    use crate::app_state::{AppDeps, AppEvent, AppState, LiveFactory, MicDevice, SourceFactory};
    use crate::captions::{self, Ended};
    use crate::library_window::{self, Route, shown_route};
    use crate::menu_action::MenuAction;
    use crate::settings::{AiSettings, CaptureTargetRef, StartView};
    use crate::transcript::{LiveStatus, TranslationHint};

    struct Fakes;

    impl SourceFactory for Fakes {
        fn system_audio(&self) -> Box<dyn AudioSource> {
            Box::new(FakeAudioSource::new(TrackKind::System, 48_000, 2, 480, Duration::from_millis(10)))
        }
        fn mic(&self, _: Option<&str>, _: bool) -> Box<dyn AudioSource> {
            Box::new(FakeAudioSource::new(TrackKind::Mic, 48_000, 1, 480, Duration::from_millis(10)))
        }
        fn video(&self, _: &CaptureTargetRef) -> Result<Box<dyn VideoSource>, String> {
            Err("no video".into())
        }
        fn input_devices(&self) -> Vec<MicDevice> {
            Vec::new()
        }
        fn apps_using_mic(&self) -> Vec<String> {
            Vec::new()
        }
    }

    impl LiveFactory for Fakes {
        fn stt(&self) -> Arc<dyn SttEngine> {
            Arc::new(FakeStt::new())
        }
        fn translator(&self, _: &str, _: &str) -> Result<Arc<dyn Translator>, String> {
            Ok(Arc::new(FakeTranslator::new()))
        }
        fn preferred_language(&self) -> String {
            "zh-Hans".into()
        }
    }

    struct Env {
        _dir: tempfile::TempDir,
        state: Entity<AppState>,
        ui: LiveUi,
        _actions: Receiver<MenuAction>,
    }

    fn env(view: StartView, cx: &mut TestAppContext) -> Env {
        env_with_disk(view, Arc::new(AtomicU64::new(u64::MAX)), cx)
    }

    /// `free`: what the recorder sees as free disk space.
    fn env_with_disk(view: StartView, free: Arc<AtomicU64>, cx: &mut TestAppContext) -> Env {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open(&dir.path().join("tmee.sqlite"), &dir.path().join("media")).unwrap();
        let deps = AppDeps {
            library: lib,
            settings_path: dir.path().join("settings.json"),
            sources: Box::new(Fakes),
            session_deps: Box::new(move || {
                let free = free.clone();
                SessionDeps { encoder: None, disk_free: Box::new(move |_: &Path| free.load(Ordering::Relaxed)), ..SessionDeps::default() }
            }),
            live: Arc::new(Fakes),
            ai: crate::ai::test_support::ai(&Arc::default()),
        };
        cx.update(|cx| {
            gpui_kit::init(cx);
            library_window::install(cx);
            let state = cx.new(|_| AppState::new(deps));
            state.update(cx, |s, _| s.set_start_view(view)).unwrap();
            let (tx, actions) = unbounded();
            let ui = LiveUi::new(state.clone(), tx, cx);
            Env { _dir: dir, state, ui, _actions: actions }
        })
    }

    impl Env {
        fn start(&mut self, cx: &mut TestAppContext) -> MeetingId {
            cx.update(|cx| {
                self.state.update(cx, |s, _| s.start_recording()).unwrap();
                self.ui.sync(cx);
            });
            cx.run_until_parked();
            cx.update(|cx| self.state.read(cx).current_meeting().unwrap())
        }
        fn stop(&mut self, cx: &mut TestAppContext) {
            cx.update(|cx| {
                self.state.update(cx, |s, _| s.stop()).unwrap();
                self.ui.sync(cx);
            });
            cx.run_until_parked();
        }
        fn texts(&self, cx: &mut TestAppContext) -> Vec<(String, String)> {
            cx.update(|cx| self.ui.transcript().read(cx).lines().iter().map(|l| (l.speaker.clone(), l.text.clone())).collect())
        }
    }

    fn fin(meeting: &MeetingId, text: &str) -> AppEvent {
        AppEvent::Live(LiveEvent::Final(Segment {
            speaker: None,
            id: SegmentId::new(),
            meeting: meeting.clone(),
            track: TrackKind::Mic,
            start_ms: 0,
            end_ms: 500,
            text: text.into(),
            translation: None,
        }))
    }

    #[gpui_kit::test]
    fn a_recording_opens_the_captions_and_the_next_one_starts_afresh(cx: &mut TestAppContext) {
        let mut e = env(StartView::Captions, cx);
        let first = e.start(cx);
        cx.update(|cx| {
            assert!(captions::is_open(cx));
            assert_eq!(cx.windows().len(), 1, "only the panel");
            e.ui.apply(&[fin(&first, "one")], cx);
        });
        e.stop(cx);
        // The last sentence arrives after the stop.
        cx.update(|cx| {
            assert_eq!(captions::ended(cx).map(|e| e.meeting), Some(first.clone()));
            e.ui.apply(&[fin(&first, "two")], cx);
        });
        assert_eq!(e.texts(cx), vec![("Me".to_owned(), "one".to_owned()), ("Me".to_owned(), "two".to_owned())]);

        cx.update(|cx| e.state.update(cx, |s, _| s.set_preset(AudioPreset::MicOnly)).unwrap());
        let second = e.start(cx);
        cx.update(|cx| {
            assert_eq!((captions::ended(cx), cx.windows().len()), (None, 1));
            e.ui.apply(&[fin(&second, "three")], cx);
        });
        assert_eq!(e.texts(cx), vec![("Room".to_owned(), "three".to_owned())]);
        e.stop(cx);
    }

    #[gpui_kit::test]
    fn closed_captions_stay_closed_until_asked_for(cx: &mut TestAppContext) {
        let mut e = env(StartView::Captions, cx);
        e.start(cx);
        cx.update(captions::close);
        cx.run_until_parked();
        cx.update(|cx| {
            e.ui.sync(cx);
            assert!(!captions::is_open(cx) && cx.windows().is_empty());
            e.ui.toggle_captions(cx);
        });
        cx.run_until_parked();
        cx.update(|cx| assert!(captions::is_open(cx)));
        cx.update(|cx| e.ui.toggle_captions(cx));
        cx.run_until_parked();
        cx.update(|cx| assert!(!captions::is_open(cx)));
        e.stop(cx);
        // Nothing to caption.
        cx.update(|cx| {
            e.ui.toggle_captions(cx);
            assert!(!captions::is_open(cx));
        });
    }

    #[gpui_kit::test]
    fn the_main_window_goes_from_live_to_the_meeting(cx: &mut TestAppContext) {
        let mut e = env(StartView::MainWindow, cx);
        let id = e.start(cx);
        cx.update(|cx| {
            assert!(!captions::is_open(cx));
            assert_eq!(shown_route(cx), Some(Route::Live));
        });
        e.stop(cx);
        cx.update(|cx| assert_eq!(shown_route(cx), Some(Route::Meeting(id))));
    }

    /// What it shows can rename, delete and rewrite meetings, and the copy must be of what is
    /// there.
    #[gpui_kit::test]
    fn the_main_window_is_closed_and_stays_closed_while_the_recordings_move(cx: &mut TestAppContext) {
        use crate::settings_window::{self, Deps};

        let e = env(StartView::MainWindow, cx);
        let (tx, asked) = unbounded();
        cx.update(|cx| {
            let mover = cx.new(|_| crate::library_location::Mover::new(e.state.clone(), e._dir.path().join("media")));
            settings_window::install(Deps { state: e.state.clone(), ai: crate::ai::test_support::ai(&Arc::default()), lists: Arc::default(), actions: tx, mover }, cx);
            e.ui.open_main(None, cx);
        });
        cx.run_until_parked();
        cx.update(|cx| assert!(shown_route(cx).is_some() && cx.windows().len() == 1));
        assert_eq!(asked.try_iter().count(), 0);

        cx.update(|cx| library_window::set_moving(true, cx));
        cx.run_until_parked();
        cx.update(|cx| assert!(shown_route(cx).is_none() && cx.windows().is_empty(), "closed"));
        // Asked for: the settings come in its place, where the move is told about.
        for open in [&|ui: &LiveUi, cx: &mut gpui_kit::App| ui.show_main(cx), &|ui: &LiveUi, cx: &mut gpui_kit::App| ui.open_main(Some(Route::Live), cx)] as [&dyn Fn(&LiveUi, &mut gpui_kit::App); 2] {
            cx.update(|cx| open(&e.ui, cx));
            cx.run_until_parked();
            cx.update(|cx| assert!(shown_route(cx).is_none() && cx.windows().len() == 1, "the settings only"));
            assert_eq!(asked.try_iter().collect::<Vec<_>>(), [MenuAction::Opened]);
        }
        // One that was opening when the move began does not stay either.
        cx.update(|cx| {
            cx.windows()[0].update(cx, |_, window, _| window.remove_window()).unwrap();
            library_window::set_moving(false, cx);
            e.ui.open_main(None, cx);
            library_window::set_moving(true, cx);
        });
        cx.run_until_parked();
        cx.update(|cx| assert!(shown_route(cx).is_none() && cx.windows().is_empty()));

        cx.update(|cx| {
            library_window::set_moving(false, cx);
            e.ui.open_main(None, cx);
        });
        cx.run_until_parked();
        cx.update(|cx| assert!(shown_route(cx).is_some() && cx.windows().len() == 1, "over: it opens again"));
    }

    #[gpui_kit::test]
    fn the_captions_say_whether_the_recording_was_saved(cx: &mut TestAppContext) {
        let mut e = env(StartView::Captions, cx);
        let ended = |meeting: &MeetingId, ok: bool| Some(Ended { meeting: meeting.clone(), ok });
        let good = e.start(cx);
        e.stop(cx);
        cx.update(|cx| assert_eq!(captions::ended(cx), ended(&good, true)));

        // Stopping fails: the meeting is gone from the library.
        let bad = e.start(cx);
        cx.update(|cx| {
            e.state.read(cx).library().delete_meeting(&bad).unwrap();
            assert!(e.state.update(cx, |s, _| s.stop()).is_err());
            e.ui.sync(cx);
        });
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(captions::ended(cx), ended(&bad, false)));

        let next = e.start(cx);
        e.stop(cx);
        cx.update(|cx| assert_eq!(captions::ended(cx), ended(&next, true)));
    }

    /// A stop nobody asked for updates the UI like any other.
    #[gpui_kit::test]
    fn an_auto_stop_ends_the_live_view_and_the_captions(cx: &mut TestAppContext) {
        let free = Arc::new(AtomicU64::new(u64::MAX));
        let mut e = env_with_disk(StartView::MainWindow, free.clone(), cx);
        let id = e.start(cx);
        cx.update(|cx| e.ui.toggle_captions(cx));
        cx.run_until_parked();
        free.store(0, Ordering::Relaxed);
        for _ in 0..750 {
            cx.update(|cx| {
                e.state.update(cx, |s, _| s.poll());
                e.ui.sync(cx);
            });
            if cx.update(|cx| e.state.read(cx).current_meeting()).is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(shown_route(cx), Some(Route::Meeting(id.clone())));
            assert_eq!(captions::ended(cx), Some(Ended { meeting: id, ok: true }));
        });
    }

    #[gpui_kit::test]
    fn instant_stop_still_has_a_finishing_transition(cx: &mut TestAppContext) {
        let mut e = env(StartView::MenuBarOnly, cx);
        let id = e.start(cx);
        cx.update(|cx| e.state.update(cx, |s, _| s.stop())).unwrap();
        for _ in 0..500 {
            if cx.update(|cx| e.state.update(cx, |s, _| {
                s.poll();
                s.finishing_meetings().is_empty()
            })) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        cx.update(|cx| {
            assert!(e.state.read(cx).finishing_meetings().is_empty());
            e.ui.sync(cx);
            assert!(library_window::is_finishing(&id, cx));
            e.ui.sync(cx);
            assert!(!library_window::is_finishing(&id, cx));
        });
    }

    #[gpui_kit::test]
    fn menu_bar_only_opens_nothing(cx: &mut TestAppContext) {
        let mut e = env(StartView::MenuBarOnly, cx);
        e.start(cx);
        cx.update(|cx| assert!(!captions::is_open(cx) && cx.windows().is_empty()));
        e.stop(cx);
    }

    /// A language to download is fixed in the settings of macOS; a provider in Tmee's.
    #[gpui_kit::test]
    fn a_translation_problem_points_to_where_it_is_fixed(cx: &mut TestAppContext) {
        let mut e = env(StartView::MenuBarOnly, cx);
        let problem = |text: &str| AppEvent::Live(LiveEvent::TranslationUnavailable(text.into()));
        e.start(cx);
        cx.update(|cx| {
            let notices = e.ui.apply(&[problem("Download German")], cx);
            assert_eq!(notices[0].url, Some(TRANSLATION_SETTINGS_URL));
            let hint = e.ui.transcript().read(cx).translation_hint();
            assert_eq!(hint, Some(TranslationHint { text: "Download German".into(), by_provider: false }));
        });
        e.stop(cx);

        let provider = tmee_ai::presets().into_iter().find(|p| p.id == "ollama").unwrap();
        let ai = AiSettings { translation_provider: Some(provider.id.clone()), providers: vec![provider], ..AiSettings::default() };
        cx.update(|cx| e.state.update(cx, |s, _| s.set_ai(ai)).unwrap());
        e.start(cx);
        cx.update(|cx| {
            let notices = e.ui.apply(&[problem("Ollama can't be reached.")], cx);
            assert_eq!((notices[0].id, notices[0].url), ("translation-unavailable", None));
            assert!(notices[0].body.ends_with("Ollama can't be reached."), "{}", notices[0].body);
            let hint = e.ui.transcript().read(cx).translation_hint();
            assert_eq!(hint, Some(TranslationHint { text: "Ollama can't be reached.".into(), by_provider: true }));
        });
        e.stop(cx);
    }

    #[gpui_kit::test]
    fn failures_are_told_once_per_recording(cx: &mut TestAppContext) {
        let mut e = env(StartView::MenuBarOnly, cx);
        let failed = || AppEvent::Live(LiveEvent::SttFailed { track: Some(TrackKind::Mic), reason: "it broke".into() });
        let hint = || AppEvent::Live(LiveEvent::TranslationUnavailable("Download German".into()));
        for _ in 0..2 {
            e.start(cx);
            cx.update(|cx| {
                let ids: Vec<_> = e.ui.apply(&[failed(), hint(), failed()], cx).iter().map(|n| n.id).collect();
                assert_eq!(ids, ["live-failed", "translation-unavailable"]);
                assert!(e.ui.apply(&[failed(), hint()], cx).is_empty());
            });
            e.stop(cx);
        }
    }

    #[gpui_kit::test]
    fn live_transcript_off_is_explained_without_a_notification(cx: &mut TestAppContext) {
        let mut e = env(StartView::Captions, cx);
        cx.update(|cx| e.state.update(cx, |s, _| s.set_live_transcript(false)).unwrap());
        e.start(cx);
        cx.update(|cx| {
            let events = e.state.update(cx, |s, _| s.poll());
            assert!(e.ui.apply(&events, cx).is_empty());
            assert!(matches!(e.ui.transcript().read(cx).status(), LiveStatus::Failed(r) if r.contains("turned off")));
            assert!(!captions::is_open(cx), "nothing to caption");
            // Asked for, they say why.
            e.ui.toggle_captions(cx);
            assert!(captions::is_open(cx));
        });
        cx.run_until_parked();
        e.stop(cx);
    }
}
