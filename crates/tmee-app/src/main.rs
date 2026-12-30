//! Tmee menu bar app: status item, menu, global hotkey, notifications, the permissions window and
//! the live UI (main window and captions panel) around a UI-agnostic `AppState`.

// `trf!` and `t!` in every module.
#[macro_use]
extern crate tmee_l10n;

#[cfg(target_os = "macos")]
mod hotkey;
#[cfg(target_os = "macos")]
mod menu;
#[cfg(target_os = "macos")]
mod permissions;
#[cfg(target_os = "macos")]
mod status_item;

fn main() {
    // `Tmee mcp [...]`: the read-only MCP server on stdio, without any UI.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("mcp") {
        std::process::exit(tmee_mcp::cli(&args[1..]));
    }
    // `Tmee recognize ...`: what is said in a recording, for the app itself.
    #[cfg(target_os = "macos")]
    if args.first().map(String::as_str) == Some("recognize") {
        std::process::exit(tmee_app::recognize::cli(&args[1..]));
    }
    // `Tmee voiceprints ...`: what the speakers of a recording sound like, for the app itself.
    #[cfg(target_os = "macos")]
    if args.first().map(String::as_str) == Some("voiceprints") {
        std::process::exit(tmee_app::voiceprints::cli(&args[1..]));
    }
    run_app();
}

#[cfg(not(target_os = "macos"))]
fn run_app() {
    eprintln!("Tmee currently runs on macOS only");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn run_app() {
    app::run();
}

#[cfg(target_os = "macos")]
mod app {
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime};

    use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded, unbounded};
    use gpui_kit::*;
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::NSMenu;
    use objc2_foundation::NSLocale;
    use tmee_app::app_state::{AppDeps, AppEvent, AppState, MacLiveFactory, MacSourceFactory, RecorderStatus, quit_ready};
    use tmee_app::captions;
    use tmee_app::ai::{Ai, SystemAi};
    use tmee_app::keychain::Keychain;
    use tmee_app::l10n::{Language, tr};
    use tmee_app::library_location::{self, Located, Mover};
    use tmee_app::library_missing;
    use tmee_app::library_window::{self, Route, Services};
    use tmee_app::live_ui::LiveUi;
    use tmee_app::menu_model::language_label;
    use tmee_app::settings::{Settings, default_settings_path};
    use tmee_app::settings_unreadable;
    use tmee_app::settings_window;
    use tmee_app::shortcut::{self, Role};
    use tmee_app::updates::{self, Checker};
    use tmee_capture::macos::notify::{self, NotifyAction, notify};
    use tmee_capture::macos::speech::{AppleSpeech, LangStatus, LanguageOption, speech_locales};
    use tmee_capture::macos::translate::translation_languages;
    use tmee_capture::macos::{list_capture_targets, list_input_devices, processes_using_mic};
    use tmee_core::finalize::{Finalizer, default_encoder, scan_interrupted_except};
    use tmee_core::health::{HealthConfig, HealthWarning};
    use tmee_core::reminder::{ReminderPolicy, app_name};
    use tmee_core::session::SessionDeps;
    use tmee_model::{MeetingId, TrackKind};
    use tmee_model::live::SttEngine;
    use tmee_store::Library;

    use crate::hotkey::Hotkey;
    use crate::menu::{Lists, MenuAction, MenuModel, MenuTarget};
    use crate::permissions::{self, AUDIO_CAPTURE_URL, MICROPHONE_URL, SCREEN_CAPTURE_URL};
    use crate::status_item::{Look, StatusItem};

    const TICK: Duration = Duration::from_millis(100);
    const REMINDER_POLL: Duration = Duration::from_secs(2);
    const REMINDER_ID: &str = "meeting-reminder";
    /// Followed by the meeting id.
    const SUMMARY_ID: &str = "summary-";
    const REMINDER_ACTION: &str = "start-recording";

    actions!(tmee, [
        /// Tmee → Quit Tmee (Cmd-Q): the same finalize-waiting quit as the status item's Quit.
        QuitTmee,
        /// Tmee → Settings… (Cmd-,).
        ShowSettings,
        /// Tmee → Check for Updates…
        CheckForUpdates
    ]);

    /// Where Tmee keeps what it knows.
    struct Places {
        db: PathBuf,
        /// The folder for the recordings that a new user has.
        default_root: PathBuf,
        settings_path: PathBuf,
    }

    pub fn run() {
        let (Some(settings_path), Ok(db), Ok(default_root)) = (default_settings_path(), tmee_store::default_db_path(), tmee_store::default_media_root()) else {
            eprintln!("tmee: HOME is not set");
            std::process::exit(1);
        };
        let read = Settings::read(&settings_path);
        // Before anything is said: the language the user chose, else the one for their macOS
        // (for this app, if they chose one for it in System Settings).
        let preferred: Vec<String> = NSLocale::preferredLanguages().iter().map(|l| l.to_string()).collect();
        tmee_app::speak(Language::choose(read.as_ref().unwrap_or_else(|why| &why.rest).app_language.as_deref(), &preferred));

        gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
            gpui_kit::init(cx);
            // No Dock icon while only the status item is shown (also LSUIElement in Info.plist).
            cx.set_activation_policy(ActivationPolicy::Accessory);
            let places = Places { db, default_root, settings_path };
            begin(places, cx);
        });
    }

    /// Reads the settings, finds the recordings and launches. Nothing of Tmee starts while one of
    /// them is in question: the user is asked first.
    fn begin(places: Places, cx: &mut App) {
        let saved = match Settings::read(&places.settings_path) {
            Ok(saved) => saved,
            Err(why) => {
                eprintln!("tmee: cannot read the settings {}: {}", places.settings_path.display(), why.reason);
                let (settings, default) = (places.settings_path.clone(), places.default_root.clone());
                return settings_unreadable::open(settings, default, why, Box::new(move |cx| begin(places, cx)), cx);
            }
        };
        // Before anything is opened: a folder that was chosen for the recordings and is not
        // there is not made again as an empty one.
        match library_location::locate(saved.media_root.as_deref(), &places.default_root) {
            Located::Here(root) => launch(places, root, cx),
            Located::Missing(folder) => {
                let (default, settings) = (places.default_root.clone(), places.settings_path.clone());
                library_missing::open(folder, default, settings, Box::new(move |root, cx| launch(places, root, cx)), cx);
            }
        }
    }

    /// Opens the library with its recordings in `root` and starts everything around it.
    fn launch(places: Places, root: PathBuf, cx: &mut App) {
        let Places { db, default_root, settings_path } = places;
        let lib = match Library::open(&db, &root) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("tmee: cannot open the library: {e}");
                std::process::exit(1);
            }
        };
        library_window::install(cx);
        let mtm = MainThreadMarker::new().expect("gpui runs on the main thread");
        let ai = Ai { backend: Arc::new(SystemAi), keys: Arc::new(Keychain) };
        let state = cx.new(|_| {
            AppState::new(AppDeps {
                library: lib.clone(),
                settings_path,
                sources: Box::new(MacSourceFactory),
                session_deps: Box::new(SessionDeps::default),
                live: Arc::new(MacLiveFactory),
                ai: ai.clone(),
            })
        });
        // Settings were lost, but no recording is anywhere else.
        if state.read(cx).settings().media_unknown
            && !library_location::any_elsewhere(&lib)
            && let Err(e) = state.update(cx, |s, _| s.recordings_found())
        {
            eprintln!("tmee: {e}");
        }
        let settings = state.read(cx).settings().clone();
        library_window::set_services(Services { live: state.read(cx).live_factory(), settings: settings.clone(), ai: ai.clone() }, cx);
        let lists = Arc::new(Mutex::new(Lists::default()));
        let model = Rc::new(RefCell::new(MenuModel {
            status: RecorderStatus::Idle,
            quitting: false,
            warnings: Vec::new(),
            settings: settings.clone(),
            user_language: state.read(cx).user_language(),
            captions_open: false,
            shortcuts_unavailable: [false; 2],
            screen_granted: permissions::screen_capture_granted(),
            update: None,
            lib: lib.clone(),
            lists: lists.clone(),
        }));
        let (tx, actions) = unbounded();
        // The reminder's "Start recording" button takes the same path as the menu item.
        let notify_tx = tx.clone();
        notify::init(move |id, action| {
            if id == REMINDER_ID && action == REMINDER_ACTION {
                let _ = notify_tx.send(MenuAction::Start);
            } else if let Some(meeting) = id.strip_prefix(SUMMARY_ID)
                && action == notify::CLICK
            {
                let _ = notify_tx.send(MenuAction::OpenMeeting(MeetingId(meeting.into())));
            } else {
                eprintln!("tmee: notification {id}: action {action}");
            }
        });
        // The app menu shows while a window is open (activation policy Regular).
        let quit_tx = tx.clone();
        cx.on_action(move |_: &QuitTmee, _| {
            let _ = quit_tx.send(MenuAction::Quit);
        });
        let mover = cx.new(|_| Mover::new(state.clone(), default_root));
        settings_window::install(settings_window::Deps { state: state.clone(), ai: ai.clone(), lists: lists.clone(), actions: tx.clone(), mover }, cx);
        library_window::set_speech(library_window::Speech { lists: lists.clone(), actions: tx.clone() }, cx);
        cx.on_action(|_: &ShowSettings, cx| cx.defer(|cx| settings_window::open(settings_window::Tab::General, cx)));
        // The answer shows in the settings.
        let check_tx = tx.clone();
        cx.on_action(move |_: &CheckForUpdates, cx| {
            let _ = check_tx.send(MenuAction::CheckForUpdates);
            cx.defer(|cx| settings_window::open(settings_window::Tab::General, cx));
        });
        cx.bind_keys([KeyBinding::new("cmd-q", QuitTmee, None), KeyBinding::new("cmd-,", ShowSettings, None)]);
        cx.set_menus([
            Menu { name: "Tmee".into(), items: vec![
                    MenuItem::action(tr("Settings…"), ShowSettings),
                    MenuItem::action(tr("Check for Updates…"), CheckForUpdates),
                    MenuItem::separator(),
                    MenuItem::action(tr("Quit Tmee"), QuitTmee),
                ], disabled: false },
            Menu { name: tr("File").into(), items: vec![MenuItem::action(tr("Close Window"), library_window::CloseWindow)], disabled: false },
        ]);
        let live = LiveUi::new(state.clone(), tx.clone(), cx);
        let target = MenuTarget::new(mtm, model.clone(), tx);
        let menu = target.root_menu(mtm);
        let status = StatusItem::new(mtm, &menu);
        // Until the recordings that were interrupted are put right, they are not moved.
        let (recovery, recovery_over) = start_recovery(lib.clone(), settings.media_away_at.clone(), settings.media_unknown);
        state.update(cx, |s, _| s.set_recovering(true));
        let mut ui = Ui {
            state: state.clone(),
            live,
            languages: Languages::start(lists.clone()),
            status,
            _target: target,
            _menu: menu,
            model,
            actions,
            hotkey: Hotkey::new(),
            hotkey_wanted: [None, None],
            lists,
            refreshing: Arc::new(AtomicBool::new(false)),
            recovery: Some(recovery),
            recovery_over,
            start_after_recovery: false,
            quit_requested: None,
            reminder: Reminder::start(settings.reminder_enabled),
            updates: Checker::github(SystemTime::now()),
        };
        ui.sync_hotkey(cx);
        ui.refresh_lists(cx);

        if !settings.permissions_explained {
            permissions::open(settings.video.is_some(), cx);
            if let Err(e) = state.update(cx, |s, _| s.mark_permissions_explained()) {
                eprintln!("tmee: {e}");
            }
        }

        // Quit from outside the menu (logout, Apple Event): there is no time to wait for
        // finalization, but stopping closes the track files cleanly; launch recovery then
        // finishes the meeting.
        let quit_state = state.clone();
        cx.on_app_quit(move |cx| {
            if quit_state.read(cx).status() != RecorderStatus::Idle
                && let Err(e) = quit_state.update(cx, |s, _| s.stop())
            {
                eprintln!("tmee: stop on quit failed: {e}");
            }
            library_window::stop_summaries(cx);
            library_window::stop_answers(cx);
            library_window::stop_helpers(cx);
            library_window::stop_reviews(cx);
            // CLI agents run on their own when Tmee is gone; this is enough to end them.
            cx.background_executor().timer(Duration::from_millis(100))
        })
        .detach();

        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                cx.update(|cx| ui.tick(cx));
            }
        })
        .detach();
    }

    /// Recovers interrupted meetings off the main thread. Sends how many were recovered as soon as
    /// phase 1 (scan and register, which gates recording) is done, then encodes them (phase 2) on
    /// the same thread without holding up a new recording. The flag says when all of it is over.
    ///
    /// `away`: a folder with earlier recordings that Tmee went on without. A meeting whose files
    /// are there, or may be there, is left for a launch that finds them. `unknown`: the settings
    /// that named the folder were lost.
    fn start_recovery(lib: Library, away: Option<PathBuf>, unknown: bool) -> (Receiver<usize>, Arc<AtomicBool>) {
        /// Says that the thread is over, however it ends.
        struct Over(Arc<AtomicBool>);
        impl Drop for Over {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let (tx, rx) = bounded(1);
        let over = Arc::new(AtomicBool::new(false));
        let ends = Over(over.clone());
        std::thread::Builder::new()
            .name("tmee-recovery".into())
            .spawn(move || {
                let _ends = ends;
                let Some(enc) = default_encoder() else {
                    let _ = tx.send(0);
                    return;
                };
                let f = Finalizer::new(lib.clone(), enc);
                let root = lib.media_root();
                let out_of_reach = |id: &MeetingId| library_location::out_of_reach(&root, away.as_deref(), unknown, &id.0);
                match scan_interrupted_except(&lib, &f, &out_of_reach) {
                    Ok(r) => {
                        let _ = tx.send(r.recovered.len());
                        r.finish(&f);
                    }
                    Err(e) => {
                        eprintln!("tmee: recovery failed: {e}");
                        let _ = tx.send(0);
                    }
                }
            })
            .expect("spawn recovery thread");
        (rx, over)
    }

    struct Ui {
        state: Entity<AppState>,
        live: LiveUi,
        languages: Languages,
        status: StatusItem,
        _target: Retained<MenuTarget>,
        _menu: Retained<NSMenu>,
        model: Rc<RefCell<MenuModel>>,
        actions: Receiver<MenuAction>,
        hotkey: Hotkey,
        /// What `hotkey` was last asked to hold, by role: the saved shortcuts, or none while the
        /// settings window waits for a new one.
        hotkey_wanted: [Option<String>; 2],
        lists: Arc<Mutex<Lists>>,
        refreshing: Arc<AtomicBool>,
        /// `Some` until phase 1 of launch recovery is done; no recording may start before (it would
        /// otherwise pick up the new meeting). Encoding (phase 2) does not block recording.
        recovery: Option<Receiver<usize>>,
        /// Set when all of the launch recovery is over, the encoding too.
        recovery_over: Arc<AtomicBool>,
        start_after_recovery: bool,
        /// When Quit was chosen: quit once nothing is recording or finishing, or at the deadline.
        quit_requested: Option<Instant>,
        reminder: Reminder,
        updates: Checker,
    }

    /// A finished speech model download: the locale, and why it failed.
    type Download = (String, Result<(), String>);

    /// Loads the language lists and downloads speech models on its own threads. These calls can
    /// block for long, and Apple Translation hangs when used on the main thread. Each list has its
    /// thread, so neither delays the other or the device and window lists.
    struct Languages {
        lists: Arc<Mutex<Lists>>,
        speech: Sender<()>,
        /// The meeting language to translate from.
        translation: Sender<String>,
        downloading: HashSet<String>,
        done_tx: Sender<Download>,
        done: Receiver<Download>,
    }

    /// Keeps the last good list when a query failed (it returns an empty list then).
    fn usable(new: &[LanguageOption], old: Option<&Vec<LanguageOption>>) -> bool {
        !new.is_empty() || old.is_none_or(|o| o.is_empty())
    }

    /// Runs `run` on its own thread with the newest request; older ones that waited are skipped.
    fn on_latest<T: Send + 'static>(name: &str, run: impl Fn(T) + Send + 'static) -> Sender<T> {
        let (tx, rx) = unbounded();
        let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
            while let Ok(first) = rx.recv() {
                run(rx.try_iter().last().unwrap_or(first));
            }
        });
        if let Err(e) = spawned {
            eprintln!("tmee: cannot start {name}: {e}");
        }
        tx
    }

    impl Languages {
        fn start(lists: Arc<Mutex<Lists>>) -> Self {
            let l = lists.clone();
            let speech = on_latest("tmee-speech-list", move |()| {
                let new = speech_locales();
                let mut l = l.lock().unwrap_or_else(|p| p.into_inner());
                if usable(&new, l.speech.as_ref()) {
                    l.speech = Some(new);
                }
            });
            let l = lists.clone();
            let translation = on_latest("tmee-translation-list", move |from: String| {
                let new = translation_languages(&from);
                let mut l = l.lock().unwrap_or_else(|p| p.into_inner());
                if usable(&new, l.translation.as_ref().filter(|(f, _)| *f == from).map(|(_, o)| o)) {
                    l.translation = Some((from, new));
                }
            });
            let (done_tx, done) = unbounded();
            Self { lists, speech, translation, downloading: HashSet::new(), done_tx, done }
        }

        fn refresh(&self, meeting_language: &str) {
            let _ = self.speech.send(());
            self.refresh_translation(meeting_language);
        }

        fn refresh_translation(&self, meeting_language: &str) {
            let _ = self.translation.send(meeting_language.to_owned());
        }

        /// Downloads the locale's speech model if it is known to be missing, telling the user.
        fn download_if_missing(&mut self, locale: &str) {
            let missing = {
                let l = self.lists.lock().unwrap_or_else(|p| p.into_inner());
                l.speech.iter().flatten().any(|o| o.id == locale && o.status == LangStatus::Downloadable)
            };
            if !missing || !self.downloading.insert(locale.to_owned()) {
                return;
            }
            notify_model(locale, &trf!("Downloading {language} speech model…", language = language_label(locale)));
            let (id, tx) = (locale.to_owned(), self.done_tx.clone());
            let spawned = std::thread::Builder::new().name("tmee-speech-model".into()).spawn(move || {
                let r = AppleSpeech.prepare(&id, &mut |_| {});
                let _ = tx.send((id, r));
            });
            if let Err(e) = spawned {
                let _ = self.done_tx.send((locale.to_owned(), Err(e.to_string())));
            }
        }

        /// Reports finished downloads.
        fn tick(&mut self) {
            while let Ok((locale, result)) = self.done.try_recv() {
                self.downloading.remove(&locale);
                let _ = self.speech.send(());
                let name = language_label(&locale);
                match result {
                    Ok(()) => notify_model(&locale, &trf!("{language} is ready", language = name)),
                    Err(e) => {
                        eprintln!("tmee: speech model {locale}: {e}");
                        let body = trf!("Tmee couldn't download the {language} speech model. Check your internet connection, then pick the language again.", language = name);
                        notify_model(&locale, &body);
                    }
                }
            }
        }
    }

    /// A download's notifications replace each other.
    fn notify_model(locale: &str, body: &str) {
        notify(&format!("speech-model.{locale}"), "Tmee", body, None, None);
    }

    /// Polls Core Audio for processes using the microphone every 2 s on its own thread (never the
    /// main thread) while enabled, and turns the results into reminders.
    struct Reminder {
        enabled: Arc<AtomicBool>,
        polls: Receiver<Vec<String>>,
        policy: ReminderPolicy,
        started: Instant,
    }

    impl Reminder {
        fn start(enabled: bool) -> Self {
            let enabled = Arc::new(AtomicBool::new(enabled));
            let (tx, polls) = bounded(4);
            let flag = enabled.clone();
            let spawned = std::thread::Builder::new().name("tmee-mic-usage".into()).spawn(move || {
                loop {
                    std::thread::sleep(REMINDER_POLL);
                    if flag.load(Ordering::Acquire) && tx.send(processes_using_mic()).is_err() {
                        return; // the UI is gone
                    }
                }
            });
            if let Err(e) = spawned {
                eprintln!("tmee: meeting reminder unavailable: {e}");
            }
            Self { enabled, polls, policy: ReminderPolicy::default(), started: Instant::now() }
        }

        /// Applies the setting and posts a reminder if the policy says so.
        fn tick(&mut self, enabled: bool, recording: bool) {
            if self.enabled.swap(enabled, Ordering::AcqRel) != enabled {
                // A toggle starts a fresh session; polls from before it are stale.
                self.policy = ReminderPolicy::default();
            }
            while let Ok(using) = self.polls.try_recv() {
                if !enabled {
                    continue;
                }
                if let Some(id) = self.policy.tick(&using, recording, self.started.elapsed()) {
                    notify(
                        REMINDER_ID,
                        tr("Meeting detected"),
                        &trf!("{app} is using the microphone. Start recording?", app = app_name(&id)),
                        None,
                        Some(NotifyAction { id: REMINDER_ACTION, title: tr("Start recording") }),
                    );
                }
            }
        }
    }

    impl Ui {
        fn tick(&mut self, cx: &mut App) {
            if let Some(rx) = &self.recovery {
                match rx.try_recv() {
                    Ok(n) => {
                        self.recovery = None;
                        if n > 0 {
                            library_window::reload(cx);
                            let recovered = if n == 1 { tr("Recovered 1 interrupted recording").to_owned() } else { trf!("Recovered {n} interrupted recordings", n = n) };
                            notify("recovered", "Tmee", &recovered, None, None);
                        }
                        if std::mem::take(&mut self.start_after_recovery) && self.quit_requested.is_none() {
                            self.start(cx);
                        }
                    }
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => self.recovery = None,
                }
            }

            if self.recovery_over.load(Ordering::Acquire) && self.state.read(cx).is_recovering() {
                self.state.update(cx, |s, _| s.set_recovering(false));
            }

            while let Ok(a) = self.actions.try_recv() {
                self.handle(a, cx);
            }
            self.sync_hotkey(cx);
            for role in self.hotkey.take_pressed() {
                // Each press meets what the one before it left.
                let status = self.state.read(cx).status();
                if let Some(action) = shortcut::pressed(role, status).filter(|_| self.quit_requested.is_none()) {
                    self.handle(action, cx);
                }
            }

            let events = self.state.update(cx, |s, _| s.poll());
            // The recording may have stopped itself. Also before the reload, which must know what is
            // still being written.
            self.live.sync(cx);
            for n in self.live.apply(&events, cx) {
                notify(n.id, "Tmee", &n.body, n.url, None);
            }
            for n in library_window::take_summary_notices(cx) {
                notify(&format!("{SUMMARY_ID}{}", n.meeting.0), n.title, &n.body, None, None);
            }
            if events.iter().any(|ev| matches!(ev, AppEvent::Finalized { .. } | AppEvent::AutoStopped(_) | AppEvent::TranscriptSaved(_))) {
                library_window::reload(cx);
            }
            events.iter().for_each(show_event);
            self.languages.tick();
            library_window::set_recorder_status(self.state.read(cx).status(), cx);

            let s = self.state.read(cx);
            self.reminder.tick(s.settings().reminder_enabled, s.status() != RecorderStatus::Idle);
            self.updates.tick(s.settings().check_for_updates, SystemTime::now());
            let status = s.status();
            let finishing = s.is_finishing();
            // Launch recovery is not waited for: an interrupted recovery runs again next launch.
            if let Some(at) = self.quit_requested
                && quit_ready(status, finishing, at.elapsed())
            {
                if finishing {
                    eprintln!("tmee: quitting before finalization finished; recovery completes it next launch");
                }
                cx.quit();
                return;
            }
            let quitting = self.quit_requested.is_some();
            self.status.show(match status {
                _ if quitting => Look::Finishing,
                RecorderStatus::Idle => Look::Idle,
                RecorderStatus::Recording { elapsed } => Look::Recording(elapsed),
                RecorderStatus::Paused { elapsed } => Look::Paused(elapsed),
            });
            let mut m = self.model.borrow_mut();
            m.status = status;
            m.quitting = quitting;
            m.captions_open = captions::is_open(cx);
            m.warnings = s.warnings().iter().map(warning_line).collect();
            m.update = self.updates.state().available;
            let now = settings_window::Now { recording: status != RecorderStatus::Idle, shortcuts_unavailable: m.shortcuts_unavailable };
            if m.settings != *s.settings() {
                m.settings = s.settings().clone();
                m.user_language = s.user_language();
                let services = Services { settings: s.settings().clone(), ..cx.global::<Services>().clone() };
                drop(m);
                library_window::set_services(services, cx);
            } else {
                drop(m);
            }
            settings_window::set_now(now, cx);
            settings_window::set_updates(self.updates.state(), cx);
            self.announce_update(status != RecorderStatus::Idle, cx);
        }

        /// Tells about a newer version with a notification that opens its page.
        fn announce_update(&mut self, recording: bool, cx: &mut App) {
            let told = self.state.read(cx).settings().update_notified.clone();
            let Some(new) = updates::news(self.updates.state(), told.as_deref(), recording) else { return };
            notify("update", &trf!("Tmee {new} is available", new = new), tr("Click to see what is new and to download it."), Some(&new.page()), None);
            // Remembered also when it cannot be saved, so it is told once in any case.
            if let Err(e) = self.state.update(cx, |s, _| s.mark_update_notified(new.to_string())) {
                eprintln!("tmee: {e}");
            }
        }

        /// Registers the saved shortcuts when one changed. There are none while the settings
        /// window waits for a new one: pressing an old one must reach the window.
        fn sync_hotkey(&mut self, cx: &App) {
            let wanted = shortcut::wanted(self.state.read(cx).settings(), settings_window::capturing_shortcut(cx));
            if wanted == self.hotkey_wanted {
                return;
            }
            let set = self.hotkey.set([wanted[0].as_deref(), wanted[1].as_deref()]);
            for role in Role::ALL {
                let (wanted, set) = (&wanted[role as usize], &set[role as usize]);
                if let Err(e) = set {
                    eprintln!("tmee: global shortcut unavailable: {e}");
                }
                // Without one on purpose, the last answer stands.
                if wanted.is_some() {
                    self.model.borrow_mut().shortcuts_unavailable[role as usize] = set.is_err();
                }
            }
            self.hotkey_wanted = wanted;
        }

        fn handle(&mut self, action: MenuAction, cx: &mut App) {
            let r = match action {
                MenuAction::Start => {
                    self.start(cx);
                    Ok(())
                }
                MenuAction::Pause => {
                    self.state.update(cx, |s, _| s.pause());
                    Ok(())
                }
                MenuAction::Resume => {
                    self.state.update(cx, |s, _| s.resume());
                    Ok(())
                }
                MenuAction::Stop => {
                    let r = self.stop(cx);
                    if let Err(e) = &r {
                        notify_stop_failed(&e.to_string());
                    }
                    r
                }
                MenuAction::ToggleCaptions => {
                    self.live.toggle_captions(cx);
                    Ok(())
                }
                MenuAction::ShowMainWindow => {
                    self.live.show_main(cx);
                    Ok(())
                }
                MenuAction::OpenMeeting(id) => {
                    self.live.open_main(Some(Route::Meeting(id)), cx);
                    Ok(())
                }
                MenuAction::SetMeetingLanguage(id) => {
                    self.languages.download_if_missing(&id);
                    let r = self.state.update(cx, |s, _| s.set_meeting_language(id));
                    // A folder with its own language still decides what is translated from.
                    self.languages.refresh_translation(&self.state.read(cx).meeting_language());
                    r
                }
                MenuAction::SetUserLanguage(id) => self.state.update(cx, |s, _| {
                    s.set_user_language(id)?;
                    s.set_translation_enabled(true)
                }),
                MenuAction::SetTranslation(on) => self.state.update(cx, |s, _| s.set_translation_enabled(on)),
                MenuAction::SetLiveTranscript(on) => self.state.update(cx, |s, _| s.set_live_transcript(on)),
                MenuAction::SetStartView(v) => self.state.update(cx, |s, _| s.set_start_view(v)),
                MenuAction::SetPreset(p) => self.state.update(cx, |s, _| s.set_preset(p)),
                MenuAction::SetMic(uid) => self.state.update(cx, |s, _| s.set_mic_device(uid)),
                MenuAction::SetVideo(t) => {
                    if t.is_some() && !permissions::screen_capture_granted() {
                        // Shows the system prompt once; the window explains where to turn it on.
                        permissions::request_screen_capture();
                        permissions::open(true, cx);
                    }
                    self.state.update(cx, |s, _| s.set_video(t))
                }
                MenuAction::SetFolder(f) => {
                    let r = self.state.update(cx, |s, _| s.set_folder(f));
                    // The folder may have its own language.
                    let language = self.state.read(cx).meeting_language();
                    self.languages.download_if_missing(&language);
                    self.languages.refresh_translation(&language);
                    r
                }
                MenuAction::FolderLanguageSet(language) => {
                    if let Some(language) = &language {
                        self.languages.download_if_missing(language);
                    }
                    self.languages.refresh_translation(&self.state.read(cx).meeting_language());
                    Ok(())
                }
                MenuAction::OpenLibrary => {
                    self.live.open_main(None, cx);
                    Ok(())
                }
                MenuAction::CheckForUpdates => {
                    self.updates.check();
                    Ok(())
                }
                MenuAction::ShowUpdate => {
                    if let Some(new) = self.updates.state().available {
                        cx.open_url(&new.page());
                    }
                    Ok(())
                }
                MenuAction::SetIdentifySpeakers(on) => self.state.update(cx, |s, _| s.set_identify_speakers(on)),
                MenuAction::SetReminder(on) => self.state.update(cx, |s, _| s.set_reminder_enabled(on)),
                MenuAction::ShowSettings => {
                    settings_window::open(settings_window::Tab::General, cx);
                    Ok(())
                }
                MenuAction::ShowPermissions => {
                    let video = self.state.read(cx).settings().video.is_some();
                    permissions::open(video, cx);
                    Ok(())
                }
                MenuAction::Quit => {
                    // Stop and wait (bounded) for finalization so the meeting does not come back as Recovered.
                    self.quit_requested.get_or_insert_with(Instant::now);
                    self.start_after_recovery = false;
                    library_window::stop_summaries(cx);
                    library_window::stop_answers(cx);
                    library_window::stop_helpers(cx);
                    library_window::stop_reviews(cx);
                    match self.stop(cx) {
                        Err(tmee_app::app_state::Error::NotRecording) => Ok(()),
                        Err(e) => {
                            notify_stop_failed(&e.to_string());
                            Err(e)
                        }
                        Ok(()) => Ok(()),
                    }
                }
                MenuAction::QuitNow => {
                    // `on_app_quit` stops a recording that is still running.
                    cx.quit();
                    Ok(())
                }
                MenuAction::Opened => {
                    self.refresh_lists(cx);
                    self.model.borrow_mut().screen_granted = permissions::screen_capture_granted();
                    Ok(())
                }
            };
            if let Err(e) = r {
                eprintln!("tmee: {e}");
            }
        }

        fn start(&mut self, cx: &mut App) {
            if self.recovery.is_some() {
                self.start_after_recovery = true;
                return;
            }
            if self.state.read(cx).settings().video.is_some() && !permissions::screen_capture_granted() {
                // Audio still records; the session reports the video failure.
                permissions::open(true, cx);
            }
            let started = self.state.update(cx, |s, _| s.start_recording());
            // The new meeting shows in the library as recording.
            library_window::reload(cx);
            self.live.sync(cx);
            if let Err(e) = started {
                eprintln!("tmee: cannot start recording: {e}");
                notify("start-failed", tr("Tmee couldn't start recording"), &e.to_string(), None, None);
                if matches!(e, tmee_app::app_state::Error::Session(tmee_core::Error::Capture(tmee_capture::source::CaptureError::PermissionDenied(_)))) {
                    permissions::open(false, cx);
                }
            }
        }

        fn stop(&mut self, cx: &mut App) -> tmee_app::app_state::Result<()> {
            let r = self.state.update(cx, |s, _| s.stop()).map(|_| ());
            self.live.sync(cx);
            library_window::reload(cx);
            r
        }

        /// Refreshes the language, device and capture-target lists on background threads (listing
        /// windows waits on ScreenCaptureKit). The menu shows the new lists the next time it opens.
        fn refresh_lists(&self, cx: &App) {
            self.languages.refresh(&self.state.read(cx).meeting_language());
            if self.refreshing.swap(true, Ordering::AcqRel) {
                return;
            }
            let (lists, refreshing) = (self.lists.clone(), self.refreshing.clone());
            let spawned = std::thread::Builder::new().name("tmee-lists".into()).spawn(move || {
                let (devices, targets) = (list_input_devices(), list_capture_targets());
                {
                    let mut l = lists.lock().unwrap_or_else(|p| p.into_inner());
                    (l.devices, l.targets) = (devices, targets);
                }
                refreshing.store(false, Ordering::Release);
            });
            if spawned.is_err() {
                self.refreshing.store(false, Ordering::Release);
            }
        }
    }

    fn notify_stop_failed(reason: &str) {
        notify("stop-failed", tr("Tmee couldn't stop the recording cleanly"), &trf!("The audio recorded so far is kept on disk. {reason}", reason = reason), None, None);
    }

    fn track_name(k: TrackKind) -> &'static str {
        match k {
            TrackKind::System => tr("System audio"),
            TrackKind::Mic => tr("Microphone"),
            TrackKind::Screen => tr("Screen"),
        }
    }

    /// A track in the middle of a sentence.
    fn track_in_sentence(k: TrackKind) -> &'static str {
        match k {
            TrackKind::System => tr("system audio"),
            TrackKind::Mic => tr("microphone"),
            TrackKind::Screen => tr("screen"),
        }
    }

    /// One-line warning shown at the top of the menu while recording.
    fn warning_line(w: &HealthWarning) -> String {
        match w {
            HealthWarning::NoFrames(TrackKind::System) => tr("No system audio. Check Screen & System Audio Recording").into(),
            HealthWarning::NoFrames(k) => trf!("No {track} input", track = track_in_sentence(*k)),
            HealthWarning::Silent(TrackKind::System) => tr("System audio has been silent for a while. Check Screen & System Audio Recording").into(),
            HealthWarning::Silent(k) => trf!("{track} has been silent for a while", track = track_name(*k)),
            HealthWarning::SystemAudioBlocked => tr("No system audio. Check Screen & System Audio Recording").into(),
            HealthWarning::TrackWriteFailed(k) => trf!("{track} is no longer being saved", track = track_name(*k)),
            HealthWarning::FramesDropped(k) => trf!("Some {track} audio was lost", track = track_in_sentence(*k)),
            HealthWarning::DiskLow { .. } => tr("Disk space is low").into(),
            HealthWarning::DiskCritical { .. } => tr("Disk is full. Recording stopped").into(),
        }
    }

    fn show_event(ev: &AppEvent) {
        match ev {
            AppEvent::Health(w) => {
                let (id, body, url): (&str, String, Option<&str>) = match w {
                    HealthWarning::NoFrames(TrackKind::System) | HealthWarning::SystemAudioBlocked => (
                        "health.no-system",
                        tr("Tmee isn't receiving system audio. Allow Tmee under Privacy & Security → Screen & System Audio Recording.").into(),
                        Some(AUDIO_CAPTURE_URL),
                    ),
                    HealthWarning::NoFrames(_) => (
                        "health.no-mic",
                        tr("Tmee isn't receiving microphone audio. Check the input device, or allow Tmee under Privacy & Security → Microphone.").into(),
                        Some(MICROPHONE_URL),
                    ),
                    HealthWarning::Silent(k) => {
                        let mins = HealthConfig::default().silence_after.as_secs() / 60;
                        let body = trf!("{track} has been silent for {mins} minutes while the other track is active.", track = track_name(*k), mins = mins);
                        match k {
                            TrackKind::System => (
                                "health.silent",
                                trf!("{silent} If you hear the call, allow Tmee under Privacy & Security → Screen & System Audio Recording.", silent = body),
                                Some(AUDIO_CAPTURE_URL),
                            ),
                            _ => ("health.silent", body, None),
                        }
                    }
                    HealthWarning::TrackWriteFailed(k) => (
                        "health.write-failed",
                        trf!("Tmee stopped saving {track}. Free up disk space or check the disk.", track = track_in_sentence(*k)),
                        None,
                    ),
                    HealthWarning::FramesDropped(k) => (
                        "health.frames-dropped",
                        trf!("Tmee couldn't keep up and lost some {track} audio. The recording goes on.", track = track_in_sentence(*k)),
                        None,
                    ),
                    HealthWarning::DiskLow { .. } => (
                        "health.disk-low",
                        tr("Less than 2 GB of disk space left. Tmee stops the recording at 500 MB to keep the files intact.").into(),
                        None,
                    ),
                    HealthWarning::DiskCritical { .. } => {
                        ("health.disk-critical", tr("Your disk is almost full, so Tmee stopped the recording and saved it.").into(), None)
                    }
                };
                notify(id, "Tmee", &body, url, None);
            }
            AppEvent::VideoFailed(reason) => {
                let url = (!permissions::screen_capture_granted()).then_some(SCREEN_CAPTURE_URL);
                notify("video-failed", "Tmee", &trf!("Screen recording stopped; audio keeps recording. {reason}", reason = reason), url, None);
            }
            AppEvent::MicFallback { using } => {
                notify("mic-fallback", "Tmee", &trf!("Your selected microphone isn't available; using {using}.", using = using), None, None);
            }
            AppEvent::SourceFailed(k, reason) => {
                let (body, url) = match k {
                    TrackKind::System => (tr("Tmee couldn't capture system audio, so only the microphone is being recorded."), AUDIO_CAPTURE_URL),
                    _ => (tr("Tmee couldn't start the microphone, so only system audio is being recorded."), MICROPHONE_URL),
                };
                notify("source-failed", "Tmee", &format!("{body} {reason}"), Some(url), None);
            }
            AppEvent::AutoStopped(_) => {}
            AppEvent::StopFailed(reason) => notify_stop_failed(reason),
            AppEvent::Finalized { ok: false, .. } => {
                notify(
                    "finalize-failed",
                    "Tmee",
                    tr("The recording is saved, but Tmee couldn't finish processing it. It will try again at the next launch."),
                    None,
                    None,
                );
            }
            AppEvent::Finalized { ok: true, .. } => {}
            // `LiveUi` shows these.
            AppEvent::Live(_) | AppEvent::TranscriptSaved(_) => {}
        }
    }
}
