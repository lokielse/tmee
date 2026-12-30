//! The status item menu. Rebuilt every time it opens (`menuNeedsUpdate:`) from a `MenuModel`
//! snapshot the UI task keeps current. Choosing an item sends its `MenuAction` over a channel; a
//! gpui task applies it to `AppState`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use crossbeam_channel::Sender;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSControlStateValueOff, NSControlStateValueOn, NSEventModifierFlags, NSImage, NSMenu, NSMenuDelegate, NSMenuItem};
use objc2_foundation::NSString;
use tmee_app::app_state::{RecorderStatus, folder_language, folder_name, target_folder};
use tmee_app::l10n::tr;
pub use tmee_app::menu_action::MenuAction;
pub use tmee_app::menu_model::Lists;
use tmee_app::menu_model::{LangItem, folder_language_items, folder_language_note, language_items, translation_items};
use tmee_app::settings::{CaptureTargetRef, Settings, StartView};
use tmee_app::shortcut::{self, Role};
use tmee_app::updates::Version;
use tmee_capture::macos::speech::LanguageOption;
use tmee_capture::macos::{CaptureTarget, InputDevice};
use tmee_model::{AudioPreset, VideoTargetKind};
use tmee_store::Library;

pub const BLUETOOTH_NOTE: &str = t!("Using a Bluetooth headset mic lowers its audio quality");

pub struct MenuModel {
    pub status: RecorderStatus,
    /// Quit was chosen and the last recording is still being finalized.
    pub quitting: bool,
    pub warnings: Vec<String>,
    pub settings: Settings,
    /// `AppState::user_language`: the saved one, else the OS's.
    pub user_language: String,
    pub captions_open: bool,
    /// The global shortcuts that could not be registered, by role.
    pub shortcuts_unavailable: [bool; 2],
    pub screen_granted: bool,
    /// A newer Tmee than this one.
    pub update: Option<Version>,
    pub lib: Library,
    pub lists: Arc<Mutex<Lists>>,
}

pub struct TargetIvars {
    model: Rc<RefCell<MenuModel>>,
    tx: Sender<MenuAction>,
    /// Action of each item, indexed by the item's tag; replaced on every rebuild.
    actions: RefCell<Vec<MenuAction>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TmeeMenuTarget"]
    #[ivars = TargetIvars]
    pub struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(menuAction:))]
        fn menu_action(&self, sender: &NSMenuItem) {
            let action = usize::try_from(sender.tag()).ok().and_then(|i| self.ivars().actions.borrow().get(i).cloned());
            if let Some(a) = action {
                let _ = self.ivars().tx.send(a);
            }
        }
    }

    unsafe impl NSObjectProtocol for MenuTarget {}

    unsafe impl NSMenuDelegate for MenuTarget {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            let _ = self.ivars().tx.send(MenuAction::Opened);
            self.rebuild(menu);
        }
    }
);

impl MenuTarget {
    pub fn new(mtm: MainThreadMarker, model: Rc<RefCell<MenuModel>>, tx: Sender<MenuAction>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TargetIvars { model, tx, actions: RefCell::new(Vec::new()) });
        // SAFETY: plain NSObject initializer.
        unsafe { msg_send![super(this), init] }
    }

    /// The status item's root menu, rebuilt by this target whenever it opens.
    pub fn root_menu(&self, mtm: MainThreadMarker) -> Retained<NSMenu> {
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        menu.setDelegate(Some(ProtocolObject::from_ref(self)));
        self.rebuild(&menu);
        menu
    }

    fn mtm(&self) -> MainThreadMarker {
        MainThreadMarker::from(self)
    }

    /// An item that sends `action` when chosen.
    fn item(&self, title: &str, action: MenuAction, enabled: bool, checked: bool) -> Retained<NSMenuItem> {
        let mut actions = self.ivars().actions.borrow_mut();
        let tag = actions.len();
        actions.push(action);
        // SAFETY: `menuAction:` is implemented by this target, which outlives the menu.
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(self.mtm()), &NSString::from_str(title), Some(sel!(menuAction:)), &NSString::new())
        };
        // SAFETY: the target is retained by the app for its whole life.
        unsafe { item.setTarget(Some(self)) };
        item.setTag(tag as isize);
        item.setEnabled(enabled);
        item.setState(if checked { NSControlStateValueOn } else { NSControlStateValueOff });
        item
    }

    /// A disabled informational line.
    fn note(&self, title: &str, symbol: Option<&str>) -> Retained<NSMenuItem> {
        // SAFETY: no action.
        let item =
            unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(self.mtm()), &NSString::from_str(title), None, &NSString::new()) };
        item.setEnabled(false);
        if let Some(name) = symbol {
            let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None);
            if let Some(img) = &img {
                img.setTemplate(true);
            }
            item.setImage(img.as_deref());
        }
        item
    }

    fn header(&self, title: &str) -> Retained<NSMenuItem> {
        NSMenuItem::sectionHeaderWithTitle(&NSString::from_str(title), self.mtm())
    }

    fn submenu(&self, title: &str, enabled: bool, items: Vec<Retained<NSMenuItem>>) -> Retained<NSMenuItem> {
        let mtm = self.mtm();
        let sub = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
        sub.setAutoenablesItems(false);
        for i in &items {
            sub.addItem(i);
        }
        let item = self.note(title, None);
        item.setEnabled(enabled);
        item.setSubmenu(Some(&sub));
        item
    }

    fn rebuild(&self, menu: &NSMenu) {
        menu.removeAllItems();
        self.ivars().actions.borrow_mut().clear();
        let model = self.ivars().model.clone();
        let m = model.borrow();
        let sep = || NSMenuItem::separatorItem(self.mtm());
        let idle = m.status == RecorderStatus::Idle;

        if m.quitting {
            menu.addItem(&self.note(tr("Finishing recording…"), Some("hourglass")));
            menu.addItem(&sep());
            menu.addItem(&self.item(tr("Quit Now"), MenuAction::QuitNow, true, false));
            return;
        }
        if !idle {
            for w in &m.warnings {
                menu.addItem(&self.note(w, Some("exclamationmark.triangle")));
            }
            if !m.warnings.is_empty() {
                menu.addItem(&sep());
            }
        }
        if !idle {
            menu.addItem(&self.item(tr("Show Captions"), MenuAction::ToggleCaptions, true, m.captions_open));
            menu.addItem(&self.item(tr("Show Main Window"), MenuAction::ShowMainWindow, true, false));
            menu.addItem(&sep());
        }
        match m.status {
            RecorderStatus::Idle => menu.addItem(&self.item(tr("Start recording"), MenuAction::Start, true, false)),
            RecorderStatus::Recording { .. } => menu.addItem(&self.item(tr("Pause"), MenuAction::Pause, true, false)),
            RecorderStatus::Paused { .. } => menu.addItem(&self.item(tr("Resume"), MenuAction::Resume, true, false)),
        }
        menu.addItem(&self.item(tr("Stop"), MenuAction::Stop, !idle, false));
        for role in Role::ALL.into_iter().filter(|role| m.shortcuts_unavailable[*role as usize]) {
            menu.addItem(&self.note(&trf!("Shortcut {shortcut} unavailable", shortcut = shortcut::symbols(role.saved(&m.settings))), None));
        }
        menu.addItem(&sep());

        // Choices apply to the next recording, so they are locked while one runs.
        let (audio, video, meeting_language, translate_to) = {
            let lists = m.lists.lock().unwrap_or_else(|p| p.into_inner());
            // A folder with its own language decides what the recording is in.
            let of_folder = folder_language(&m.lib, m.settings.folder.as_ref());
            (
                self.audio_items(&m, &lists.devices),
                self.video_items(&m, &lists.targets),
                self.meeting_language_items(&m, lists.speech.as_deref(), of_folder.as_ref()),
                self.translate_to_items(&m, &lists, of_folder.as_ref().map_or(m.settings.meeting_language.as_str(), |(_, language)| language)),
            )
        };
        menu.addItem(&self.submenu(tr("Audio"), idle, audio));
        menu.addItem(&self.submenu(tr("Video"), idle, video));
        menu.addItem(&self.submenu(tr("Save to"), idle, self.folder_items(&m)));
        menu.addItem(&sep());

        let live = m.settings.live_transcript;
        menu.addItem(&self.submenu(tr("Meeting Language"), idle, meeting_language));
        menu.addItem(&self.submenu(tr("Translate To"), idle, translate_to));
        menu.addItem(&self.item(tr("Live Transcript"), MenuAction::SetLiveTranscript(!live), idle, live));
        menu.addItem(&self.submenu(tr("When Recording Starts"), true, self.start_view_items(&m)));
        menu.addItem(&sep());

        menu.addItem(&self.item(tr("Open Tmee Window"), MenuAction::OpenLibrary, true, false));
        let identify = m.settings.identify_speakers;
        menu.addItem(&self.item(tr("Identify speakers after recording (64 MB on first use)"), MenuAction::SetIdentifySpeakers(!identify), true, identify));
        menu.addItem(&self.item(tr("Remind me to record"), MenuAction::SetReminder(!m.settings.reminder_enabled), true, m.settings.reminder_enabled));
        menu.addItem(&self.item(tr("Settings…"), MenuAction::ShowSettings, true, false));
        menu.addItem(&self.item(tr("Permissions…"), MenuAction::ShowPermissions, true, false));
        menu.addItem(&sep());
        if let Some(new) = m.update {
            menu.addItem(&self.item(&trf!("Tmee {new} is available…", new = new), MenuAction::ShowUpdate, true, false));
        }
        let quit = self.item(tr("Quit Tmee"), MenuAction::Quit, true, false);
        quit.setKeyEquivalent(&NSString::from_str("q"));
        quit.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
        menu.addItem(&quit);
    }

    fn audio_items(&self, m: &MenuModel, devices: &[InputDevice]) -> Vec<Retained<NSMenuItem>> {
        let s = &m.settings;
        let mut v = vec![
            self.item(tr("System + mic"), MenuAction::SetPreset(AudioPreset::SystemAndMic), true, s.preset == AudioPreset::SystemAndMic),
            self.item(tr("Mic only"), MenuAction::SetPreset(AudioPreset::MicOnly), true, s.preset == AudioPreset::MicOnly),
            NSMenuItem::separatorItem(self.mtm()),
            self.header(tr("Microphone")),
            self.item(tr("System default"), MenuAction::SetMic(None), true, s.mic_device_uid.is_none()),
        ];
        for d in devices {
            let title = if d.is_bluetooth { trf!("{name} (Bluetooth)", name = d.name) } else { d.name.clone() };
            v.push(self.item(&title, MenuAction::SetMic(Some(d.uid.clone())), true, s.mic_device_uid.as_deref() == Some(d.uid.as_str())));
        }
        if let Some(uid) = &s.mic_device_uid
            && !devices.iter().any(|d| &d.uid == uid)
        {
            let missing = self.item(tr("Chosen microphone (not connected)"), MenuAction::SetMic(Some(uid.clone())), false, true);
            v.push(missing);
        }
        if devices.iter().any(|d| d.is_bluetooth) {
            v.push(self.note(tr(BLUETOOTH_NOTE), None));
        }
        v
    }

    fn video_items(&self, m: &MenuModel, targets: &[CaptureTarget]) -> Vec<Retained<NSMenuItem>> {
        let chosen = m.settings.video.as_ref();
        let is_chosen = |t: &CaptureTarget| {
            chosen.is_some_and(|c| c.kind == t.kind && (c.id == t.id || (t.kind == VideoTargetKind::Window && c.app == t.app && c.title == t.title)))
        };
        let to_ref = |t: &CaptureTarget| CaptureTargetRef { kind: t.kind, id: t.id, title: t.title.clone(), app: t.app.clone() };
        let mut v = vec![self.item(tr("Off"), MenuAction::SetVideo(None), true, chosen.is_none()), NSMenuItem::separatorItem(self.mtm())];
        v.push(self.header(tr("Displays")));
        for t in targets.iter().filter(|t| t.kind == VideoTargetKind::Display) {
            v.push(self.item(&t.title, MenuAction::SetVideo(Some(to_ref(t))), true, is_chosen(t)));
        }
        v.push(self.header(tr("Windows")));
        let windows: Vec<_> = targets.iter().filter(|t| t.kind == VideoTargetKind::Window).collect();
        for t in &windows {
            v.push(self.item(&window_label(&t.app, &t.title), MenuAction::SetVideo(Some(to_ref(t))), true, is_chosen(t)));
        }
        // A remembered target that is not listed right now stays visible and checked.
        if let Some(c) = chosen
            && !targets.iter().any(is_chosen)
        {
            let label = match c.kind {
                VideoTargetKind::Display => trf!("{name} (not connected)", name = c.title),
                VideoTargetKind::Window => trf!("{name} (not open)", name = window_label(&c.app, &c.title)),
            };
            v.push(self.item(&label, MenuAction::SetVideo(Some(c.clone())), false, true));
        }
        if windows.is_empty() {
            let hint = if m.screen_granted { tr("No windows to record") } else { tr("Allow Screen Recording to choose a window") };
            v.push(self.note(hint, None));
        }
        v
    }

    /// `of_folder`: the folder the recording goes to and its language, when it has its own.
    fn meeting_language_items(&self, m: &MenuModel, speech: Option<&[LanguageOption]>, of_folder: Option<&(String, String)>) -> Vec<Retained<NSMenuItem>> {
        if let Some((folder, language)) = of_folder {
            let items = folder_language_items(language);
            let mut v: Vec<_> = items.into_iter().map(|i| self.item(&i.title, MenuAction::SetMeetingLanguage(i.id), i.enabled, i.checked)).collect();
            v.push(self.note(&folder_language_note(folder), None));
            return v;
        }
        let items = language_items(speech.unwrap_or_default(), &m.settings.meeting_language);
        self.language_menu(items, speech, MenuAction::SetMeetingLanguage)
    }

    /// `meeting_language`: what the next recording is in.
    fn translate_to_items(&self, m: &MenuModel, lists: &Lists, meeting_language: &str) -> Vec<Retained<NSMenuItem>> {
        let on = m.settings.translation_enabled;
        let mut v = vec![self.item(tr("Off"), MenuAction::SetTranslation(false), true, !on), NSMenuItem::separatorItem(self.mtm())];
        // Which languages are available depends on the meeting language.
        let languages = lists.translation.as_ref().filter(|(from, _)| from == meeting_language).map(|(_, l)| l.as_slice());
        let by_provider = m.settings.ai.translation_provider().is_some();
        let items = translation_items(languages.unwrap_or_default(), if on { &m.user_language } else { "" }, by_provider);
        v.extend(self.language_menu(items, languages, |id| MenuAction::SetUserLanguage(Some(id))));
        v
    }

    /// `items`, and a note when `loaded` has no languages (yet).
    fn language_menu(&self, items: Vec<LangItem>, loaded: Option<&[LanguageOption]>, action: impl Fn(String) -> MenuAction) -> Vec<Retained<NSMenuItem>> {
        let mut v: Vec<_> = items.into_iter().map(|i| self.item(&i.title, action(i.id), i.enabled, i.checked)).collect();
        match loaded {
            None => v.push(self.note(tr("Loading…"), None)),
            Some([]) => v.push(self.note(tr("Languages couldn't be loaded"), None)),
            Some(_) => {}
        }
        v
    }

    fn start_view_items(&self, m: &MenuModel) -> Vec<Retained<NSMenuItem>> {
        [(StartView::MenuBarOnly, tr("Menu bar only")), (StartView::MainWindow, tr("Open main window")), (StartView::Captions, tr("Show captions"))]
            .into_iter()
            .map(|(view, title)| self.item(title, MenuAction::SetStartView(view), true, m.settings.start_view == view))
            .collect()
    }

    fn folder_items(&self, m: &MenuModel) -> Vec<Retained<NSMenuItem>> {
        let inbox = m.lib.inbox();
        let folders = m.lib.list_folders().unwrap_or_default();
        let target = target_folder(&m.lib, m.settings.folder.as_ref());
        folders
            .into_iter()
            .map(|f| {
                let action = MenuAction::SetFolder((f.id != inbox).then(|| f.id.clone()));
                self.item(&folder_name(&m.lib, &f), action, true, f.id == target)
            })
            .collect()
    }
}

fn window_label(app: &str, title: &str) -> String {
    const MAX: usize = 60;
    let full = if app.is_empty() { title.to_owned() } else { format!("{app} — {title}") };
    if full.chars().count() > MAX { format!("{}…", full.chars().take(MAX - 1).collect::<String>()) } else { full }
}
