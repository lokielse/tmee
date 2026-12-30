//! The main window "Tmee" (gpui-kit). One instance at a time; opening it gives the app a Dock icon
//! (activation policy `Regular`), and closing the last window returns to the menu bar only
//! (`Accessory`).
//!
//! The current recording reaches the window through `set_live` (when a recording starts and
//! stops) and `set_recorder_status` (every tick while recording). Both are remembered while the
//! window is closed, so a window opened later shows the recording too.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, Theme, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use objc2_app_kit::{NSColor, NSColorSpace, NSWorkspace};
use objc2_foundation::{NSArray, NSString, NSURL};
use tmee_model::{FolderId, MeetingId, MeetingStatus};
use tmee_capture::macos::notify::notify;
use tmee_store::Library;

use super::export;
use super::folder_settings::{self, Speech};
use super::live_view::{LiveHandle, LiveView, status_glyph, status_text};
use super::meeting_jobs::{self, Services};
use super::meeting_view::{Back, MeetingView, OpenPlayer, is_narrow, open_player};
use super::transcript_list::on_light;
use super::ask_jobs::{self, Subject};
use super::ask_panel::AskPanel;
use super::cited_text::OpenCited;
use super::summary_jobs;
use super::{FolderSection, LibraryModel, MeetingRow, Route, route_for_row};
use crate::app_state::RecorderStatus;
use crate::captions;
use crate::l10n::tr;
use crate::settings::DEFAULT_HOTKEY;
use crate::shortcut;

actions!(tmee_library, [
    /// Closes the key window (File → Close Window, Cmd-W).
    CloseWindow,
    /// Plays or pauses the shown meeting (Space).
    TogglePlayback
]);

/// Key context of the whole window content. Dialogs are outside it, so Space types in theirs.
const CONTEXT: &str = "TmeeLibrary";

pub(super) const SIDEBAR_WIDTH: Pixels = px(210.0);

enum Slot {
    Closed,
    /// `open_window` was called and has not finished yet; `route` was requested meanwhile.
    Opening { route: Option<Route> },
    Open(AnyWindowHandle, WeakEntity<LibraryView>),
}

/// The current recording, kept while the window is closed.
struct Live {
    handle: Option<LiveHandle>,
    status: RecorderStatus,
}

thread_local! {
    static WINDOW: RefCell<Slot> = const { RefCell::new(Slot::Closed) };
    static LIVE: RefCell<Live> = const { RefCell::new(Live { handle: None, status: RecorderStatus::Idle }) };
    static MOVING: Cell<bool> = const { Cell::new(false) };
}

/// The recordings are being copied to another folder (`library_location`), or that is over. While
/// it goes on the main window is closed and does not open: what it shows can rename, delete and
/// rewrite meetings, and the copy must be of what is there.
pub fn set_moving(moving: bool, cx: &mut App) {
    MOVING.with(|m| m.set(moving));
    let open = WINDOW.with(|w| if let Slot::Open(handle, _) = &*w.borrow() { Some(*handle) } else { None });
    if let Some(handle) = open.filter(|_| moving) {
        // It may be asked for from inside the window's own update.
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        });
    }
}

/// The main window does not open now (`set_moving`).
pub fn is_moving() -> bool {
    MOVING.with(Cell::get)
}

/// A transcript, the speakers or a summary of some meeting is being written: files of meetings
/// may change.
pub fn working(cx: &App) -> bool {
    meeting_jobs::any_running(cx) || super::summary_jobs::any_running(cx)
}

fn open_view() -> Option<Entity<LibraryView>> {
    WINDOW.with(|w| match &*w.borrow() {
        Slot::Open(_, v) => v.upgrade(),
        _ => None,
    })
}

/// Call once at launch: Space plays a meeting page, Cmd-W closes the key window, and closing the last window hides the
/// Dock icon again (the permissions window counts too, the captions panel does not).
pub fn install(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("cmd-w", CloseWindow, None), KeyBinding::new("space", TogglePlayback, Some(CONTEXT))]);
    cx.on_action(|_: &CloseWindow, cx| {
        if let Some(w) = cx.active_window() {
            // The action arrives inside the window's own update, where updating it again fails.
            cx.defer(move |cx| {
                let _ = w.update(cx, |_, window, _| window.remove_window());
            });
        }
    });
    cx.on_window_closed(|cx, id| {
        let opening = WINDOW.with(|w| {
            let mut w = w.borrow_mut();
            if matches!(&*w, Slot::Open(h, _) if h.window_id() == id) {
                *w = Slot::Closed;
            }
            matches!(&*w, Slot::Opening { .. })
        });
        captions::window_closed(id, cx);
        if only_captions(cx) && !opening {
            cx.set_activation_policy(ActivationPolicy::Accessory);
        }
    })
    .detach();
}

/// No window but the captions panel, which needs no Dock icon.
fn only_captions(cx: &App) -> bool {
    cx.windows().into_iter().all(captions::is_panel)
}

/// Opens the main window, or brings the open one to the front, and shows `route` (`None`: the
/// route it shows already; a new window starts on the Inbox). `live` replaces the current
/// recording like `set_live(Some(..))`; `None` keeps what `set_live` gave.
///
/// Says whether it did: there is no main window while the recordings move.
pub fn open_route(lib: Library, route: Option<Route>, live: Option<LiveHandle>, cx: &mut App) -> bool {
    if live.is_some() {
        set_live(live, cx);
    }
    if is_moving() {
        return false;
    }
    cx.set_activation_policy(ActivationPolicy::Regular);
    cx.activate(true);
    // Set the guard before opening, so a second request meanwhile does not open a second window.
    let previous = WINDOW.with(|w| {
        let mut w = w.borrow_mut();
        match &mut *w {
            Slot::Closed => {
                *w = Slot::Opening { route: None };
                None
            }
            Slot::Opening { route: pending } => {
                if route.is_some() {
                    pending.clone_from(&route);
                }
                Some(None)
            }
            Slot::Open(h, v) => Some(Some((*h, v.clone()))),
        }
    });
    match previous {
        Some(Some((handle, view))) => {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            let _ = view.update(cx, |v, cx| {
                v.reload(cx);
                if let Some(r) = route {
                    v.navigate(r, cx);
                }
            });
            return true;
        }
        Some(None) => return true,
        None => {}
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1080.0), px(680.0)), cx))),
        window_min_size: Some(size(px(560.0), px(360.0))),
        titlebar: Some(TitlebarOptions { title: Some("Tmee".into()), ..Default::default() }),
        kind: WindowKind::Normal,
        focus: true,
        ..Default::default()
    };
    let task = gpui_kit::open_window(options, cx, move |window, cx| {
        sync_theme(window, cx);
        let view = cx.new(|cx| LibraryView::new(lib, route, window, cx));
        view.read(cx).focus.clone().focus(window, cx);
        view
    });
    cx.spawn(async move |cx| {
        let (slot, view) = match task.await {
            // The recordings began to move while it opened.
            Ok((handle, _)) if is_moving() => {
                let _ = cx.update(|cx| handle.update(cx, |_, window, _| window.remove_window()));
                (Slot::Closed, None)
            }
            Ok((handle, view)) => (Slot::Open(handle, view.downgrade()), Some(view)),
            Err(e) => {
                notify("library-failed", tr("Tmee couldn't open the library"), &e.to_string(), None, None);
                (Slot::Closed, None)
            }
        };
        let pending = WINDOW.with(|w| match std::mem::replace(&mut *w.borrow_mut(), slot) {
            Slot::Opening { route } => route,
            _ => None,
        });
        cx.update(|cx| match view {
            Some(view) => {
                // The recording may have started, stopped or ticked since the view was built.
                let (handle, status) = LIVE.with(|l| {
                    let l = l.borrow();
                    (l.handle.clone(), l.status)
                });
                view.update(cx, |v, cx| {
                    v.set_live(handle, status, cx);
                    v.set_status(status, cx);
                });
                if let Some(r) = pending {
                    view.update(cx, |v, cx| v.navigate(r, cx));
                }
            }
            None => {
                if only_captions(cx) {
                    cx.set_activation_policy(ActivationPolicy::Accessory);
                }
            }
        });
    })
    .detach();
    true
}

/// Reloads the open main window from the store (no-op when it is closed).
pub fn reload(cx: &mut App) {
    if let Some(v) = open_view() {
        v.update(cx, |v, cx| v.reload(cx));
    }
}

/// The current recording (`None`: nothing is recording). With a recording the sidebar shows a
/// "Recording" row and its meeting row opens the live view; when it ends, a window showing the
/// live view switches to the meeting's page. Call it when a recording starts and when it stops.
pub fn set_live(handle: Option<LiveHandle>, cx: &mut App) {
    let status = LIVE.with(|l| {
        let mut l = l.borrow_mut();
        l.handle.clone_from(&handle);
        if handle.is_none() {
            l.status = RecorderStatus::Idle;
        }
        l.status
    });
    if handle.is_none() {
        // Help with a meeting is for while it is going on.
        super::assist_jobs::forget(cx);
    }
    if let Some(v) = open_view() {
        v.update(cx, |v, cx| v.set_live(handle, status, cx));
    }
}

/// The recorder's state and elapsed time for the live view and the sidebar row; cheap to call on
/// every tick (the window redraws only when the shown seconds or state change).
pub fn set_recorder_status(status: RecorderStatus, cx: &mut App) {
    LIVE.with(|l| l.borrow_mut().status = status);
    if let Some(v) = open_view() {
        v.update(cx, |v, cx| v.set_status(status, cx));
    }
}

/// Redraws the live view's Captions button, whose state is `captions::is_open`. The captions panel
/// calls it whenever it opened or closed, whoever did it (the button, the menu or its own ×).
pub fn captions_changed(cx: &mut App) {
    if let Some(v) = open_view() {
        v.update(cx, |v, cx| {
            if let Some(live) = &v.live {
                live.update(cx, |_, cx| cx.notify());
            }
        });
    }
}

/// Shows a failed change in the banner of the open main window; `Ok` clears it.
pub(super) fn show_error(r: Result<(), String>, cx: &mut App) {
    // It may come from inside the view's own update.
    cx.defer(|cx| {
        if let Some(v) = open_view() {
            v.update(cx, |v, cx| v.report(r, cx));
        }
    });
}

/// What the open main window shows.
#[cfg(test)]
pub(crate) fn shown_route(cx: &App) -> Option<Route> {
    open_view().map(|v| v.read(cx).route.clone())
}

/// The engines and settings meeting pages transcribe and translate with. Call it at launch and
/// whenever the settings change; until then a page cannot transcribe.
pub fn set_services(services: Services, cx: &mut App) {
    cx.set_global(services);
}

/// What the folder settings choose a folder's language from, and where they tell the app about it.
pub fn set_speech(speech: Speech, cx: &mut App) {
    cx.set_global(speech);
}

/// The stopped meetings still being encoded or whose live transcript is still being written
/// (`AppState::finishing_meetings`). Their pages neither transcribe nor translate, and reload when
/// this changes; those that are saved now get what the settings want for a new recording
/// (`meeting_jobs::recorded`). Cheap to call on every tick; call it before `reload` after a stop.
pub fn set_finishing(meetings: Vec<MeetingId>, lib: &Library, cx: &mut App) {
    for id in meeting_jobs::set_finishing(meetings, cx) {
        meeting_jobs::recorded(lib, &id, cx);
    }
}

/// The main window shows this meeting's page.
pub(super) fn is_shown(id: &MeetingId, cx: &App) -> bool {
    open_view().is_some_and(|v| matches!(&v.read(cx).route, Route::Meeting(m) if m == id))
}

/// Warnings are small text here, and the theme's yellow cannot be read on a light window.
fn readable_warnings(cx: &mut App) {
    if !cx.theme().mode.is_dark() {
        Theme::update(cx, |t| t.warning = on_light(t.warning));
    }
}

/// Follows the system light/dark appearance and accent color.
pub fn sync_theme(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
    readable_warnings(cx);
    if let Some(accent) = system_accent() {
        Theme::update(cx, |t| {
            t.primary = accent;
            t.primary_hover = accent.opacity(0.9);
            t.primary_active = accent.opacity(0.8);
            t.button_primary = accent;
            t.button_primary_hover = accent.opacity(0.9);
            t.button_primary_active = accent.opacity(0.8);
            t.primary_foreground = white();
            t.button_primary_foreground = white();
            t.ring = accent;
            t.link = accent;
            t.link_hover = accent.opacity(0.8);
            t.link_active = accent.opacity(0.8);
            t.list_active = accent.alpha(0.18);
            t.list_active_border = accent;
        });
    }
}

fn system_accent() -> Option<Hsla> {
    let c = NSColor::controlAccentColor().colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    Some(Rgba { r: c.redComponent() as f32, g: c.greenComponent() as f32, b: c.blueComponent() as f32, a: 1.0 }.into())
}

/// What a library without recordings says: how to start one, with the shortcut as it is now.
fn empty_copy(cx: &App) -> SharedString {
    let hotkey = cx.try_global::<Services>().map_or(DEFAULT_HOTKEY, |s| s.settings.hotkey.as_str());
    trf!("No recordings yet. Start one from the menu bar or press {shortcut}.", shortcut = shortcut::symbols(hotkey)).into()
}

fn reveal_in_finder(dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(tr("Its folder is missing on disk.").into());
    }
    let url = NSURL::fileURLWithPath(&NSString::from_str(&dir.to_string_lossy()));
    NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
    Ok(())
}

type Submit = Rc<dyn Fn(&mut LibraryView, String, &mut Context<LibraryView>) -> Result<(), String>>;

/// The open "New folder" / "Rename" dialog.
struct NameDialog {
    field: Entity<NameField>,
    submit: Submit,
    _enter: Subscription,
}

/// The dialog's input and the error of the last attempt; its own view so it re-renders when the
/// error changes.
struct NameField {
    input: Entity<InputState>,
    error: Option<SharedString>,
}

impl Render for NameField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let danger = cx.theme().danger;
        v_flex()
            .gap_1p5()
            .child(Input::new(&self.input))
            .when_some(self.error.clone(), |d, e| d.child(div().text_xs().text_color(danger).child(e)))
    }
}

struct SearchDialog {
    library: WeakEntity<LibraryView>,
    input: Entity<InputState>,
    hits: Vec<tmee_store::Hit>,
    message: SharedString,
    pending: Option<Task<()>>,
    _events: Subscription,
}

impl SearchDialog {
    fn open(lib: Library, window: &mut Window, cx: &mut Context<LibraryView>) {
        let library = cx.weak_entity();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Search transcripts and translations")));
        let search = cx.new(|cx: &mut Context<Self>| {
            let events = cx.subscribe_in(&input, window, move |s, input, event, window, cx| match event {
                InputEvent::Change => s.query(lib.clone(), input.read(cx).value().trim().to_owned(), cx),
                InputEvent::PressEnter { .. } => s.choose(0, window, cx),
                _ => {}
            });
            Self {
                library,
                input: input.clone(),
                hits: Vec::new(),
                message: tr("Search across all meetings.").into(),
                pending: None,
                _events: events,
            }
        });
        let first = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            // Enter opens the first hit; without one the search stays.
            dialog.title(tr("Search")).w(px(480.0)).child(search.clone()).on_ok(|_, _, _| false)
        });
    }

    fn query(&mut self, lib: Library, query: String, cx: &mut Context<Self>) {
        // Dropping the previous task cancels its timer or discards its in-flight results.
        self.pending = None;
        self.hits.clear();
        cx.notify();
        if query.is_empty() {
            self.message = tr("Search across all meetings.").into();
            return;
        }
        self.message = tr("Searching…").into();
        self.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
            let result = cx.background_spawn(async move { lib.search(&query) }).await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(hits) => {
                        s.hits = hits;
                        s.message = tr("No matches.").into();
                    }
                    Err(e) => s.message = trf!("Couldn’t search the library: {error}", error = e).into(),
                }
                cx.notify();
            });
        }));
    }

    fn choose(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.hits.get(index) else { return };
        window.close_dialog(cx);
        let _ = self.library.update(cx, |v, cx| v.play_meeting_at(&hit.meeting, hit.start_ms, window, cx));
    }
}

impl Render for SearchDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        let rows = self.hits.iter().enumerate().map(|(i, hit)| {
            v_flex()
                .id(("hit", i))
                .debug_selector(move || format!("hit-{i}"))
                .px_2()
                .py_1p5()
                .rounded_md()
                .hover(|d| d.bg(t.list_hover))
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(hit.title.clone()))
                        .child(div().text_xs().text_color(t.muted_foreground).child(tmee_model::live::timestamp(hit.start_ms))),
                )
                .child(div().truncate().text_color(t.muted_foreground).child(hit.excerpt.clone()))
                .on_click(cx.listener(move |s, _, window, cx| s.choose(i, window, cx)))
        });
        v_flex()
            .gap_2()
            .text_sm()
            .child(Input::new(&self.input).prefix(IconName::Search))
            .when(self.hits.is_empty(), |d| d.child(div().text_color(t.muted_foreground).child(self.message.clone())))
            .when(!self.hits.is_empty(), |d| {
                d.child(div().id("hits").max_h(window.viewport_size().height * 0.42).overflow_y_scrollbar().child(v_flex().children(rows)))
            })
    }
}

pub struct LibraryView {
    lib: Library,
    model: LibraryModel,
    route: Route,
    /// The folder shown in the sidebar as current: the route's folder, the shown meeting's
    /// folder, or the last one shown.
    folder: FolderId,
    /// The current recording.
    live: Option<Entity<LiveView>>,
    /// The page of the route's meeting.
    page: Option<(Entity<MeetingView>, Subscription)>,
    /// Folders are shown with the questions about their meetings beside them.
    asking: bool,
    /// The questions about the route's folder, while `asking`.
    folder_ask: Option<(Entity<AskPanel>, Subscription)>,
    open_player: OpenPlayer,
    window: AnyWindowHandle,
    /// The last change that failed.
    error: Option<SharedString>,
    /// The library could not be read; `model` is the last good snapshot (empty at first).
    load_error: Option<SharedString>,
    focus: FocusHandle,
    dialog: Option<NameDialog>,
    _subs: Vec<Subscription>,
}

impl LibraryView {
    fn new(lib: Library, route: Option<Route>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subs = vec![
            window.observe_window_appearance(sync_theme),
            // The settings changed: the empty library names the shortcut.
            cx.observe_global::<Services>(|_, cx| cx.notify()),
            cx.observe_window_activation(window, |v, window, cx| {
                if window.is_window_active() {
                    sync_theme(window, cx);
                    v.reload(cx);
                }
            }),
            // The focused element went away (e.g. a button): Space must still reach the window.
            cx.on_focus_lost(window, |v, window, cx| {
                if !window.has_active_dialog(cx) {
                    v.focus.clone().focus(window, cx);
                }
            }),
        ];
        let (handle, status) = LIVE.with(|l| {
            let l = l.borrow();
            (l.handle.clone(), l.status)
        });
        let mut v = LibraryView {
            route: Route::Folder(lib.inbox()),
            folder: lib.inbox(),
            live: handle.map(|h| cx.new(|cx| LiveView::new(h, status, lib.clone(), cx))),
            page: None,
            asking: false,
            folder_ask: None,
            open_player: open_player(),
            window: window.window_handle(),
            lib,
            model: LibraryModel::default(),
            error: None,
            load_error: None,
            focus: cx.focus_handle(),
            dialog: None,
            _subs: subs,
        };
        v.reload(cx);
        if let Some(r) = route {
            v.navigate(r, cx);
        }
        v
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.reload_after(None, cx);
    }

    /// Reloads; `ended`: the meeting whose recording just ended (see `LibraryModel::settle`).
    fn reload_after(&mut self, ended: Option<&MeetingId>, cx: &mut Context<Self>) {
        match LibraryModel::load(&self.lib) {
            Ok(m) => {
                self.model = m;
                self.load_error = None;
            }
            Err(e) => self.load_error = Some(trf!("Couldn't read the library: {error}", error = e).into()),
        }
        self.settle_route(ended);
        self.sync_page(true, cx);
        cx.notify();
    }

    /// Falls back to a route that still exists (`LibraryModel::settle`); `ended`: the meeting whose
    /// recording just ended.
    fn settle_route(&mut self, ended: Option<&MeetingId>) {
        (self.route, self.folder) = self.model.settle(self.route.clone(), &self.folder, &self.lib.inbox(), self.live.is_some(), ended);
    }

    fn navigate(&mut self, route: Route, cx: &mut Context<Self>) {
        self.route = route;
        self.settle_route(None);
        self.sync_page(false, cx);
        cx.notify();
    }

    /// Opens the page of the route's meeting and closes any other one, which stops its playback;
    /// `reload`: a page that stays is read again.
    fn sync_page(&mut self, reload: bool, cx: &mut Context<Self>) {
        self.sync_folder_ask(reload, cx);
        let wanted = match &self.route {
            Route::Meeting(id) => Some(id.clone()),
            _ => None,
        };
        if let Some((page, _)) = self.page.take_if(|(p, _)| Some(p.read(cx).id()) != wanted.as_ref()) {
            page.update(cx, |p, _| p.stop());
        }
        let Some(id) = wanted else { return };
        let folder: SharedString = self.section().map_or_else(|| tr("Back").into(), |s| s.folder.name.clone().into());
        match &self.page {
            Some((page, _)) if reload => page.update(cx, |p, cx| p.reload(folder, cx)),
            Some(_) => {}
            None => {
                let (lib, open, window) = (self.lib.clone(), self.open_player.clone(), self.window);
                let page = cx.new(|cx| MeetingView::new(id, lib, folder, open, window, cx));
                let back = cx.subscribe(&page, |v, _, _: &Back, cx| v.navigate(Route::Folder(v.folder.clone()), cx));
                self.page = Some((page, back));
            }
        }
    }

    /// Keeps the questions about the route's folder while they are shown, and lets go of those
    /// about any other; `reload`: questions that stay are read again.
    fn sync_folder_ask(&mut self, reload: bool, cx: &mut Context<Self>) {
        let wanted = match &self.route {
            Route::Folder(id) if self.asking => Some(id.clone()),
            _ => None,
        };
        let about = wanted.clone().map(Subject::Folder);
        self.folder_ask.take_if(|(p, _)| Some(p.read(cx).about()) != about.as_ref());
        let (Some(folder), Some(about)) = (wanted, about) else { return };
        let has_transcript = self.lib.transcribed_meetings(&folder).is_ok_and(|m| !m.is_empty());
        match &self.folder_ask {
            Some((panel, _)) if reload => panel.update(cx, |p, cx| p.refresh(has_transcript, false, cx)),
            Some(_) => {}
            None => {
                let lib = self.lib.clone();
                let panel = cx.new(|cx| {
                    let mut panel = AskPanel::new(about, lib, cx);
                    panel.refresh(has_transcript, false, cx);
                    panel
                });
                let cited = cx.subscribe(&panel, |v, _, ev: &OpenCited, cx| v.open_cited(ev.meeting.clone(), ev.start_ms, cx));
                self.folder_ask = Some((panel, cited));
            }
        }
    }

    /// Shows or hides the questions about the folders' meetings.
    fn toggle_asking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.asking = !self.asking;
        self.sync_folder_ask(false, cx);
        if let Some((panel, _)) = &self.folder_ask {
            panel.update(cx, |p, cx| p.focus_question(window, cx));
        }
        cx.notify();
    }

    /// An answer about a folder cites a sentence of one of its meetings.
    fn open_cited(&mut self, meeting: MeetingId, start_ms: i64, cx: &mut Context<Self>) {
        let (this, window) = (cx.weak_entity(), self.window);
        // The event comes from inside the window's own update.
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| this.update(cx, |v, cx| v.play_meeting_at(&meeting, start_ms, window, cx)));
        });
    }

    /// Opens the meeting's page and plays from `start_ms`; the current recording is shown live
    /// instead, and a meeting that is gone leaves the folder shown.
    fn play_meeting_at(&mut self, meeting: &MeetingId, start_ms: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.live_meeting(cx).as_ref() == Some(meeting) {
            self.navigate(Route::Live, cx);
            return;
        }
        self.navigate(Route::Meeting(meeting.clone()), cx);
        if let Some((page, _)) = self.page.as_ref().filter(|(p, _)| p.read(cx).id() == meeting) {
            page.update(cx, |p, cx| p.play_at(start_ms, window, cx));
        }
    }

    fn live_meeting(&self, cx: &App) -> Option<MeetingId> {
        self.live.as_ref().map(|v| v.read(cx).handle().meeting.clone())
    }

    fn set_live(&mut self, handle: Option<LiveHandle>, status: RecorderStatus, cx: &mut Context<Self>) {
        let current = self.live_meeting(cx);
        let mut ended = None;
        match handle {
            Some(h) if current.as_ref() == Some(&h.meeting) => {
                if let Some(v) = &self.live {
                    v.update(cx, |v, cx| v.set_handle(h, cx));
                }
            }
            Some(h) => self.live = Some(cx.new(|cx| LiveView::new(h, status, self.lib.clone(), cx))),
            None => {
                self.live = None;
                // Showing the live view: go on to what was recorded.
                ended = current;
            }
        }
        self.reload_after(ended.as_ref(), cx);
    }

    fn set_status(&mut self, status: RecorderStatus, cx: &mut Context<Self>) {
        let Some(v) = &self.live else { return };
        if v.update(cx, |v, cx| v.set_status(status, cx)) {
            // The sidebar row shows the time too.
            cx.notify();
        }
    }

    /// Reloads after a library change; returns the change's error as user-facing text.
    fn changed(&mut self, problem: &'static str, r: tmee_store::Result<()>, cx: &mut Context<Self>) -> Result<(), String> {
        self.reload(cx);
        r.map_err(|e| trf!("{problem}: {error}", problem = tr(problem), error = e))
    }

    /// Shows the outcome of a change in the window's banner.
    fn report(&mut self, r: Result<(), String>, cx: &mut Context<Self>) {
        self.error = r.err().map(Into::into);
        cx.notify();
    }

    fn section(&self) -> Option<&FolderSection> {
        self.model.sections().iter().find(|s| s.folder.id == self.folder)
    }

    fn select(&mut self, id: FolderId, cx: &mut Context<Self>) {
        self.navigate(Route::Folder(id), cx);
    }

    // ---- dialogs ----

    fn open_name_dialog(&mut self, title: &'static str, ok: &'static str, initial: String, submit: Submit, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial));
        let enter = cx.subscribe_in(&input, window, |v, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                v.submit_name(window, cx);
            }
        });
        let field = cx.new(|_| NameField { input: input.clone(), error: None });
        self.dialog = Some(NameDialog { field: field.clone(), submit, _enter: enter });
        let this = cx.entity().downgrade();
        let first = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.focus_handle(cx).focus(window, cx);
                input.update(cx, |s, cx| s.select_all(window, cx));
            }
            let this = this.clone();
            // `submit_name` closes the dialog once the name is taken.
            dialog.title(title).w(px(360.0)).child(field.clone()).on_ok(|_, _, _| false).footer(
                DialogFooter::new()
                    .child(Button::new("cancel").label(tr("Cancel")).on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("ok").primary().label(ok).on_click(move |_, window, cx| {
                        let _ = this.update(cx, |v, cx| v.submit_name(window, cx));
                    })),
            )
        });
    }

    fn submit_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &self.dialog else { return };
        let field = d.field.clone();
        let name = field.read(cx).input.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        let submit = d.submit.clone();
        match submit(self, name, cx) {
            Ok(()) => {
                self.dialog = None;
                self.error = None;
                window.close_dialog(cx);
            }
            // Keep the dialog and the typed text; say what went wrong inside it.
            Err(e) => field.update(cx, |f, cx| {
                f.error = Some(e.into());
                cx.notify();
            }),
        }
    }

    fn confirm_delete(&self, title: String, description: &'static str, on_ok: impl Fn(&mut Self, &mut Context<Self>) + 'static, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let on_ok = Rc::new(on_ok);
        let title: SharedString = title.into();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (this, on_ok) = (this.clone(), on_ok.clone());
            alert
                .confirm()
                .title(title.clone())
                .description(description)
                .ok_text(tr("Delete"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let on_ok = on_ok.clone();
                    let _ = this.update(cx, |v, cx| on_ok(v, cx));
                    true
                })
        });
    }

    // ---- actions ----

    fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let submit: Submit = Rc::new(|v, name, cx| {
            let r = v.lib.create_folder(&name);
            let id = r.as_ref().ok().cloned();
            v.changed(t!("Couldn't create the folder"), r.map(|_| ()), cx)?;
            if let Some(id) = id {
                v.select(id, cx);
            }
            Ok(())
        });
        self.open_name_dialog(tr("New folder"), tr("Create"), String::new(), submit, window, cx);
    }

    fn folder_settings(&mut self, id: &FolderId, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let r = folder_settings::open(&self.lib, id, name, window, cx);
        self.report(r, cx);
    }

    fn rename_folder(&mut self, id: FolderId, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let submit: Submit = Rc::new(move |v, name, cx| {
            let r = v.lib.rename_folder(&id, &name);
            v.changed(t!("Couldn't rename the folder"), r, cx)
        });
        self.open_name_dialog(tr("Rename folder"), tr("Rename"), name, submit, window, cx);
    }

    fn delete_folder(&mut self, id: FolderId, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_delete(
            trf!("Delete “{name}”?", name = name),
            tr("Its meetings move to Inbox."),
            move |v, cx| {
                ask_jobs::cancel(&Subject::Folder(id.clone()), cx);
                let r = v.lib.delete_folder(&id);
                let r = v.changed(t!("Couldn't delete the folder"), r, cx);
                v.report(r, cx);
            },
            window,
            cx,
        );
    }

    fn rename_meeting(&mut self, id: MeetingId, title: String, window: &mut Window, cx: &mut Context<Self>) {
        let submit: Submit = Rc::new(move |v, title, cx| {
            let r = v.lib.rename_meeting(&id, &title);
            v.changed(t!("Couldn't rename the meeting"), r, cx)
        });
        self.open_name_dialog(tr("Rename meeting"), tr("Rename"), title, submit, window, cx);
    }

    fn move_meeting(&mut self, id: MeetingId, folder: FolderId, cx: &mut Context<Self>) {
        let r = self.lib.move_meeting(&id, &folder);
        let r = self.changed(t!("Couldn't move the meeting"), r, cx);
        self.report(r, cx);
    }

    fn delete_meeting(&mut self, id: MeetingId, title: String, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_delete(
            trf!("Delete “{name}”?", name = title),
            tr("Its recordings are removed from this Mac."),
            move |v, cx| {
                summary_jobs::cancel(&id, cx);
                ask_jobs::cancel(&Subject::Meeting(id.clone()), cx);
                let r = v.lib.delete_meeting(&id);
                let r = v.changed(t!("Couldn't delete the meeting"), r, cx);
                v.report(r, cx);
            },
            window,
            cx,
        );
    }

    fn export(&mut self, id: &MeetingId, format: export::Format, cx: &mut Context<Self>) {
        // The newest one.
        let summary = self.lib.summaries(id).ok().and_then(|s| s.into_iter().next());
        export::save(&self.lib, id, format, summary, cx, show_error);
    }

    fn reveal(&mut self, id: MeetingId, cx: &mut Context<Self>) {
        let r = reveal_in_finder(&self.lib.meeting_dir(&id)).map_err(|e| trf!("Couldn't show the meeting in Finder. {reason}", reason = e));
        self.report(r, cx);
    }

    // ---- rendering ----

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let recording = self.render_recording_row(cx);
        let t = cx.theme();
        let inbox = self.lib.inbox();
        let this = cx.entity().downgrade();
        let folder_selected = !matches!(self.route, Route::Live);
        let rows = self.model.sections().iter().enumerate().map(|(ix, s)| {
            let selected = folder_selected && s.folder.id == self.folder;
            let is_inbox = s.folder.id == inbox;
            let id = s.folder.id.clone();
            let row = h_flex()
                .id(("folder", ix))
                .gap_2()
                .px_2()
                .py_1()
                .rounded_md()
                .text_sm()
                .when(selected, |d| d.bg(t.list_active))
                .when(!selected, |d| d.hover(|d| d.bg(t.list_hover)))
                .child(Icon::new(if is_inbox { IconName::Inbox } else { IconName::Folder }).small().text_color(t.muted_foreground))
                .child(div().flex_1().min_w_0().truncate().child(s.folder.name.clone()))
                .when(!s.meetings.is_empty(), |d| d.child(div().text_xs().text_color(t.muted_foreground).child(s.meetings.len().to_string())))
                .on_click(cx.listener(move |v, _, _, cx| v.select(id.clone(), cx)));
            // A meeting dragged here moves here, unless it is here already.
            let (to, accepts, lit) = (s.folder.id.clone(), s.folder.id.clone(), t.list_active);
            let row = row
                .debug_selector(move || format!("folder-{ix}"))
                .can_drop(move |dragged, _, _| dragged.downcast_ref::<DraggedMeeting>().is_some_and(|m| m.from != accepts))
                .drag_over::<DraggedMeeting>(move |style, _, _, _| style.bg(lit))
                .on_drop(cx.listener(move |v, m: &DraggedMeeting, _, cx| v.move_meeting(m.id.clone(), to.clone(), cx)));
            let (id, name, this) = (s.folder.id.clone(), s.folder.name.clone(), this.clone());
            row.context_menu(move |menu, _, _| folder_menu(menu, &this, &id, &name, is_inbox)).into_any_element()
        });
        v_flex()
            .w(SIDEBAR_WIDTH)
            .flex_none()
            .h_full()
            .bg(t.sidebar)
            .border_r_1()
            .border_color(t.sidebar_border)
            .child(
                h_flex()
                    .id("search")
                    .debug_selector(|| "search".into())
                    .mx_1p5()
                    .mt_2()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_sm()
                    .hover(|d| d.bg(t.list_hover))
                    .child(Icon::new(IconName::Search).small().text_color(t.muted_foreground))
                    .child(tr("Search"))
                    .on_click(cx.listener(|v, _, window, cx| SearchDialog::open(v.lib.clone(), window, cx))),
            )
            .when_some(recording, |d, row| d.child(div().px_1p5().pt_2().child(row)))
            .child(
                h_flex()
                    .justify_between()
                    .pl_3()
                    .pr_1p5()
                    .pt_2()
                    .pb_1()
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(t.muted_foreground).child(tr("Folders")))
                    .child(
                        Button::new("new-folder")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .tooltip(tr("New folder"))
                            .on_click(cx.listener(|v, _, window, cx| v.new_folder(window, cx))),
                    ),
            )
            .child(div().id("folders").flex_1().min_h_0().px_1p5().pb_2().overflow_y_scrollbar().child(v_flex().gap_0p5().children(rows)))
    }

    /// While recording: the "Recording" row above the folders, opening the live view.
    fn render_recording_row(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let status = self.live.as_ref()?.read(cx).status();
        let t = cx.theme();
        let selected = self.route == Route::Live;
        let (label, elapsed) = status_text(status);
        Some(
            h_flex()
                .id("recording")
                .gap_2()
                .px_2()
                .py_1()
                .rounded_md()
                .text_sm()
                .when(selected, |d| d.bg(t.list_active))
                .when(!selected, |d| d.hover(|d| d.bg(t.list_hover)))
                .child(div().flex_none().w(px(16.0)).flex().justify_center().child(status_glyph(status, t)))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .child(div().text_xs().text_color(t.muted_foreground).child(elapsed))
                .on_click(cx.listener(|v, _, _, cx| v.navigate(Route::Live, cx))),
        )
    }

    fn render_meeting(&self, ix: usize, m: &MeetingRow, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme();
        let ctx = Rc::new(MeetingMenu {
            view: cx.entity().downgrade(),
            id: m.id.clone(),
            title: m.title.clone(),
            busy: matches!(m.status, MeetingStatus::Recording | MeetingStatus::Finalizing),
            folders: self
                .model
                .sections()
                .iter()
                .filter(|s| s.folder.id != self.folder)
                .map(|s| (s.folder.id.clone(), s.folder.name.clone()))
                .collect(),
        });
        let badge = match m.status {
            MeetingStatus::Recovered => Some((tr("Recovered"), t.warning)),
            MeetingStatus::Failed => Some((tr("Failed"), t.danger)),
            _ => None,
        };
        let trailing = match m.status {
            MeetingStatus::Recording => tr("Recording…").to_owned(),
            MeetingStatus::Finalizing => tr("Saving…").to_owned(),
            _ => m.duration_label.clone(),
        };
        let meta = if m.has_video { trf!("{date} · Video", date = m.started_at_label) } else { m.started_at_label.clone() };
        let (menu_ctx, button_ctx) = (ctx.clone(), ctx);
        let route = route_for_row(m, self.live_meeting(cx).as_ref());
        let dragged = DraggedMeeting { id: m.id.clone(), title: m.title.clone().into(), from: self.folder.clone() };
        h_flex()
            .id(("meeting", ix))
            .debug_selector(move || format!("meeting-{ix}"))
            // To a folder in the sidebar; the chip is what follows the pointer.
            .on_drag(dragged, |m, grabbed_at, _, cx| cx.new(|_| DragChip { title: m.title.clone(), grabbed_at }))
            .gap_3()
            .px_3()
            .py_2()
            .rounded_md()
            .hover(|d| d.bg(t.list_hover))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .child(div().min_w_0().truncate().text_sm().font_weight(FontWeight::MEDIUM).child(m.title.clone()))
                            .when_some(badge, |d, (label, color)| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .px_1p5()
                                        .rounded(px(4.0))
                                        .bg(color.alpha(0.16))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.foreground)
                                        .child(label),
                                )
                            }),
                    )
                    .child(div().text_xs().text_color(t.muted_foreground).child(meta)),
            )
            .child(div().flex_none().text_sm().text_color(t.muted_foreground).child(trailing))
            .child(
                // Its clicks must not open the meeting too.
                div().id(("meeting-menu-wrap", ix)).on_click(|_, _, cx| cx.stop_propagation()).child(
                    Button::new(("meeting-menu", ix))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Ellipsis)
                        .tooltip(tr("Actions"))
                        .dropdown_menu(move |menu, window, cx| meeting_menu(menu, &button_ctx, window, cx)),
                ),
            )
            .on_click(cx.listener(move |v, _, _, cx| v.navigate(route.clone(), cx)))
            .context_menu(move |menu, window, cx| meeting_menu(menu, &menu_ctx, window, cx))
            // The click that closes the menu must not open the meeting below it.
            .occlude(true)
            .into_any_element()
    }

    /// What went wrong, above every route's pane.
    fn render_banners(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let t = cx.theme().clone();
        let banner = |id: &'static str, e: SharedString, dismiss: bool, cx: &mut Context<Self>| {
            h_flex()
                .flex_none()
                .mx_5()
                .mt_2()
                .gap_2()
                .px_3()
                .py_1p5()
                .rounded_md()
                .bg(t.danger.alpha(0.1))
                .border_1()
                .border_color(t.danger.alpha(0.3))
                .text_sm()
                .child(div().flex_1().child(e))
                .child(if dismiss {
                    Button::new(id).ghost().xsmall().icon(IconName::Close).tooltip(tr("Dismiss")).on_click(cx.listener(|v, _, _, cx| {
                        v.error = None;
                        cx.notify();
                    }))
                } else {
                    Button::new(id).ghost().xsmall().label(tr("Try again")).on_click(cx.listener(|v, _, _, cx| v.reload(cx)))
                })
        };
        let mut banners = Vec::new();
        // Without any folder the folder pane itself says what went wrong.
        if let Some(e) = self.load_error.clone().filter(|_| self.section().is_some()) {
            banners.push(banner("retry-load", e, false, cx));
        }
        if let Some(e) = self.error.clone() {
            banners.push(banner("dismiss-error", e, true, cx));
        }
        banners
    }

    /// The right side: any banners above the route's pane.
    fn render_main(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let pane = match (&self.route, &self.live) {
            (Route::Live, Some(live)) => live.clone().into_any_element(),
            (Route::Meeting(_), _) if let Some((page, _)) = &self.page => page.clone().into_any_element(),
            _ => self.render_folder(window, cx),
        };
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .children(self.render_banners(cx))
            .child(div().flex().flex_1().min_h_0().w_full().child(pane))
    }

    /// A folder's meetings, and beside them the questions about them while those are asked for. A
    /// narrow window shows the questions in place of the meetings.
    fn render_folder(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let Some(section) = self.section().cloned() else {
            // Nothing could be read yet (e.g. the database is locked or damaged).
            let msg = self.load_error.clone().unwrap_or_else(|| tr("The library is empty.").into());
            return v_flex()
                .flex_1()
                .h_full()
                .items_center()
                .justify_center()
                .gap_3()
                .px_8()
                .child(div().max_w(px(360.0)).text_center().text_sm().text_color(t.muted_foreground).child(msg))
                .child(Button::new("retry").outline().small().label(tr("Try again")).on_click(cx.listener(|v, _, _, cx| v.reload(cx))))
                .into_any_element();
        };
        let is_inbox = section.folder.id == self.lib.inbox();
        let count = match section.meetings.len() {
            1 => tr("1 meeting").to_owned(),
            n => trf!("{n} meetings", n = n),
        };
        let this = cx.entity().downgrade();
        let (fid, fname) = (section.folder.id.clone(), section.folder.name.clone());
        let header = h_flex()
            .gap_2()
            .px_5()
            .pt_3()
            .pb_2()
            .child(div().text_base().font_weight(FontWeight::SEMIBOLD).truncate().child(section.folder.name.clone()))
            .child(div().text_sm().text_color(t.muted_foreground).child(count))
            .child(div().flex_1())
            .child(
                div().debug_selector(|| "ask-folder".into()).child(
                    Button::new("ask-folder")
                        .outline()
                        .xsmall()
                        .label(tr("Ask"))
                        .selected(self.asking)
                        .toggled(self.asking)
                        .tooltip(tr("Ask about the meetings in this folder"))
                        .on_click(cx.listener(|v, _, window, cx| v.toggle_asking(window, cx))),
                ),
            )
            .child(
                Button::new("folder-menu")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Ellipsis)
                    .tooltip(tr("Folder actions"))
                    .dropdown_menu(move |menu, _, _| folder_menu(menu, &this, &fid, &fname, is_inbox)),
            );
        let body = if section.meetings.is_empty() {
            let copy: SharedString = if self.model.is_empty() { empty_copy(cx) } else { tr("No meetings in this folder.").into() };
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .px_8()
                .pb_8()
                .child(div().max_w(px(320.0)).text_center().text_sm().text_color(t.muted_foreground).child(copy))
                .into_any_element()
        } else {
            let rows: Vec<_> = section.meetings.iter().enumerate().map(|(ix, m)| self.render_meeting(ix, m, cx)).collect();
            div().id("meetings").debug_selector(|| "meetings".into()).flex_1().min_h_0().px_2().pb_2().overflow_y_scrollbar().child(v_flex().gap_0p5().children(rows)).into_any_element()
        };
        let page = v_flex().flex_1().min_w_0().h_full().child(header);
        let Some((ask, _)) = &self.folder_ask else { return page.child(body).into_any_element() };
        if is_narrow(window) {
            return page.child(div().flex_1().min_h_0().w_full().border_t_1().border_color(t.border).child(ask.clone())).into_any_element();
        }
        h_resizable("folder-page")
            .child(resizable_panel().child(page.child(body)))
            .child(resizable_panel().size(px(340.0)).size_range(px(280.0)..px(520.0)).fixed().child(ask.clone()))
            .into_any_element()
    }
}

/// A meeting on its way to another folder.
struct DraggedMeeting {
    id: MeetingId,
    title: SharedString,
    /// The folder it is in.
    from: FolderId,
}

/// What follows the pointer while a meeting is dragged: its title.
struct DragChip {
    title: SharedString,
    /// Where in its row the meeting was grabbed. What is dragged is drawn from the row's corner,
    /// which is far from the pointer in a wide row: this much room brings the chip back to it.
    grabbed_at: Point<Pixels>,
}

impl Render for DragChip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        div().pl(self.grabbed_at.x + px(12.0)).pt(self.grabbed_at.y + px(8.0)).child(
            div()
                .max_w(px(260.0))
                .px_2()
                .py_1()
                .rounded_md()
                .bg(t.popover)
                .border_1()
                .border_color(t.border)
                .shadow_md()
                .text_sm()
                .text_color(t.popover_foreground)
                .truncate()
                .child(self.title.clone()),
        )
    }
}

/// What a meeting's menu acts on.
struct MeetingMenu {
    view: WeakEntity<LibraryView>,
    id: MeetingId,
    title: String,
    /// Still recording or finalizing: it cannot be deleted yet.
    busy: bool,
    /// Folders it can move to (not its own).
    folders: Vec<(FolderId, String)>,
}

fn meeting_menu(menu: PopupMenu, m: &Rc<MeetingMenu>, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let item = |label: &'static str, f: fn(&mut LibraryView, &MeetingMenu, &mut Window, &mut Context<LibraryView>)| {
        let m = m.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            let _ = m.view.update(cx, |v, cx| f(v, &m, window, cx));
        })
    };
    let targets = m.clone();
    let menu = menu.item(item(tr("Rename"), |v, m, w, cx| v.rename_meeting(m.id.clone(), m.title.clone(), w, cx)));
    let menu = if m.folders.is_empty() {
        menu
    } else {
        menu.submenu(tr("Move to"), window, cx, move |mut sub, _, _| {
            for (fid, name) in &targets.folders {
                let (m, fid) = (targets.clone(), fid.clone());
                sub = sub.item(PopupMenuItem::new(name.clone()).on_click(move |_, _, cx| {
                    let _ = m.view.update(cx, |v, cx| v.move_meeting(m.id.clone(), fid.clone(), cx));
                }));
            }
            sub
        })
    };
    let exported = m.clone();
    let menu = menu.submenu(tr("Export"), window, cx, move |sub, _, cx| {
        let m = exported.clone();
        let lines = m.view.upgrade().map_or_else(Default::default, |v| export::lines(&v.read(cx).lib, &m.id));
        export::menu(sub, lines, move |format, cx| {
            let _ = m.view.update(cx, |v, cx| v.export(&m.id, format, cx));
        })
    });
    menu.item(item(tr("Reveal in Finder"), |v, m, _, cx| v.reveal(m.id.clone(), cx)))
        .separator()
        .item(item(tr("Delete"), |v, m, w, cx| v.delete_meeting(m.id.clone(), m.title.clone(), w, cx)).danger().disabled(m.busy))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FolderAction {
    Settings,
    Rename,
    Delete,
}

/// The Inbox stays as it is, but its summaries have settings too.
fn folder_actions(is_inbox: bool) -> &'static [FolderAction] {
    use FolderAction::*;
    if is_inbox { &[Settings] } else { &[Settings, Rename, Delete] }
}

fn folder_menu(mut menu: PopupMenu, view: &WeakEntity<LibraryView>, id: &FolderId, name: &str, is_inbox: bool) -> PopupMenu {
    for &action in folder_actions(is_inbox) {
        let (view, id, name) = (view.clone(), id.clone(), name.to_owned());
        let item = match action {
            FolderAction::Settings => PopupMenuItem::new(tr("Folder Settings…")),
            FolderAction::Rename => PopupMenuItem::new(tr("Rename")),
            FolderAction::Delete => {
                menu = menu.separator();
                PopupMenuItem::new(tr("Delete")).danger()
            }
        };
        menu = menu.item(item.on_click(move |_, window, cx| {
            let _ = view.update(cx, |v, cx| match action {
                FolderAction::Settings => v.folder_settings(&id, &name, window, cx),
                FolderAction::Rename => v.rename_folder(id.clone(), name.clone(), window, cx),
                FolderAction::Delete => v.delete_folder(id.clone(), name.clone(), window, cx),
            });
        }));
    }
    menu
}

impl Render for LibraryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        let (bg, fg) = (t.background, t.foreground);
        h_flex()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|v, _: &TogglePlayback, window, cx| {
                let toggled = v.page.as_ref().is_some_and(|(p, _)| p.update(cx, |p, cx| p.toggle(window, cx)));
                if !toggled {
                    // Nothing to play: Space presses the focused button.
                    cx.propagate();
                }
            }))
            .size_full()
            .items_start()
            .bg(bg)
            .text_color(fg)
            .child(self.render_sidebar(cx))
            .child(self.render_main(window, cx))
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui_kit::component::{ActiveTheme as _, Root, Theme, ThemeMode, WindowExt as _};
    use gpui_kit::{AppContext as _, Context, Empty, Entity, IntoElement, Modifiers, MouseButton, Render, TestAppContext, VisualTestContext, Window, point, px, size};
    use tmee_model::{AudioPreset, MeetingStatus};
    use tmee_store::Library;

    use super::super::meeting_view::test_support::{Players, add_lines, library, meeting, services};
    use super::super::ask_jobs::{self, Subject};
    use super::super::summary_jobs;
    use super::super::summary_jobs::test_support::{answers, wait, with_ai};
    use super::super::transcript_list::on_white;
    use super::{FolderAction, LibraryView, Route, Services, captions, empty_copy, folder_actions, install, only_captions, readable_warnings};
    use crate::transcript::TranscriptModel;

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            Empty
        }
    }

    /// The action arrives inside the window's own update, where the window cannot be updated.
    #[gpui_kit::test]
    fn cmd_w_closes_the_key_window(cx: &mut TestAppContext) {
        cx.update(install);
        let window = cx.add_window(|_, _| Blank);
        window.update(cx, |_, window, _| window.activate_window()).unwrap();
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.active_window()).is_some());
        cx.simulate_keystrokes(window.into(), "cmd-w");
        assert_eq!(cx.update(|cx| cx.windows().len()), 0);
    }

    /// The Dock icon goes with the last real window; the captions panel keeps none.
    #[gpui_kit::test]
    fn the_captions_panel_does_not_count_as_a_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);
            let model = cx.new(|_| TranscriptModel::new(AudioPreset::SystemAndMic));
            captions::open(model, None, |_, _| {}, |_, _| {}, |_| {}, cx);
        });
        cx.run_until_parked();
        cx.update(|cx| assert!(cx.windows().len() == 1 && only_captions(cx)));
        cx.add_window(|_, _| Blank);
        cx.update(|cx| assert!(!only_captions(cx)));
    }

    /// Closed without `captions::close`, e.g. by Cmd-W.
    #[gpui_kit::test]
    fn a_panel_whose_window_is_gone_is_closed(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);
            let model = cx.new(|_| TranscriptModel::new(AudioPreset::SystemAndMic));
            captions::open(model, None, |_, _| {}, |_, _| {}, |_| {}, cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let panel = cx.windows()[0];
            panel.update(cx, |_, window, _| window.remove_window()).unwrap();
            assert!(!captions::is_open(cx));
        });
    }

    /// It is the one of the settings, also after it changed there.
    #[gpui_kit::test]
    fn an_empty_library_names_the_shortcut(cx: &mut TestAppContext) {
        cx.update(|cx| {
            assert!(empty_copy(cx).ends_with("or press ⌃⌥⌘R."), "{}", empty_copy(cx));
            let settings = crate::settings::Settings { hotkey: "Alt+F6".into(), ..Default::default() };
            super::set_services(Services { settings, ..services(&Arc::default()) }, cx);
            assert!(empty_copy(cx).ends_with("or press ⌥F6."), "{}", empty_copy(cx));
        });
    }

    #[gpui_kit::test]
    fn warnings_can_be_read_on_a_light_window(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let mut shown = |mode| {
                Theme::change(mode, None, cx);
                let of_the_theme = cx.theme().warning;
                readable_warnings(cx);
                (of_the_theme, cx.theme().warning)
            };
            let (dark, light) = (shown(ThemeMode::Dark), shown(ThemeMode::Light));
            assert!(on_white(light.1) >= 4.5, "{}", on_white(light.1));
            assert_eq!(dark.0, dark.1);
            assert_eq!(shown(ThemeMode::Dark), dark, "the change is not carried over");
        });
    }

    /// The main window's content with fake players.
    fn window<'a>(cx: &'a mut TestAppContext, lib: &Library, players: &Arc<Players>) -> (Entity<LibraryView>, &'a mut VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);
        });
        let mut view = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let v = cx.new(|cx| LibraryView::new(lib.clone(), None, window, cx));
            v.update(cx, |v, _| v.open_player = players.opener());
            v.read(cx).focus.clone().focus(window, cx);
            view = Some(v.clone());
            Root::new(v, window, cx)
        });
        cx.update(|window, _| window.activate_window());
        (view.unwrap(), cx)
    }

    fn go(view: &Entity<LibraryView>, route: Route, cx: &mut VisualTestContext) {
        view.update(cx, |v, cx| v.navigate(route, cx));
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn space_plays_unless_a_text_field_has_the_focus(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        let players = Arc::<Players>::default();
        let (view, cx) = window(cx, &lib, &players);
        go(&view, Route::Meeting(id), cx);
        cx.simulate_keystrokes("space");
        assert!(players.is_playing());
        cx.simulate_keystrokes("space");
        assert!(!players.is_playing());

        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_name_dialog("Rename", "OK", String::new(), Rc::new(|_, _, _| Ok(())), window, cx));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("a space b");
        assert!(!players.is_playing());
        let typed = view.read_with(cx, |v, cx| v.dialog.as_ref().unwrap().field.read(cx).input.read(cx).value());
        assert_eq!(typed, "a b");

        cx.update(|window, cx| window.close_dialog(cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("space");
        assert!(players.is_playing());
    }

    #[gpui_kit::test]
    fn search_opens_the_matching_meeting_and_plays_from_the_hit(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 3);
        let players = Arc::<Players>::default();
        let other = meeting(&lib, MeetingStatus::Ready);
        let (view, cx) = window(cx, &lib, &players);
        go(&view, Route::Meeting(other), cx);
        let target = cx.debug_bounds("search").unwrap();
        cx.simulate_click(target.center(), Default::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("l i n e space");
        cx.executor().advance_clock(std::time::Duration::from_millis(100));
        cx.simulate_keystrokes("2");
        cx.executor().advance_clock(std::time::Duration::from_millis(150));
        cx.run_until_parked();
        assert!(cx.debug_bounds("hit-0").is_none());
        cx.executor().advance_clock(std::time::Duration::from_millis(300));
        cx.run_until_parked();
        assert!(cx.debug_bounds("hit-1").is_none());
        let target = cx.debug_bounds("hit-0").unwrap();
        cx.simulate_click(target.center(), Default::default());
        cx.run_until_parked();
        view.read_with(cx, |v, _| assert_eq!(v.route, Route::Meeting(id)));
        assert_eq!((players.is_playing(), players.position()), (true, 4000));
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    }

    #[gpui_kit::test]
    fn enter_keeps_a_dialog_it_has_nothing_to_do_for(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 3);
        let (view, cx) = window(cx, &lib, &Arc::default());
        let open = |cx: &mut VisualTestContext| cx.update(|window, cx| window.has_active_dialog(cx));
        click("search", cx);
        cx.simulate_input("line 2");
        // Before the search has run.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(open(cx));
        cx.executor().advance_clock(std::time::Duration::from_millis(300));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!open(cx));
        view.read_with(cx, |v, _| assert_eq!(v.route, Route::Meeting(id)));

        cx.update(|window, cx| view.update(cx, |v, cx| v.new_folder(window, cx)));
        cx.run_until_parked();
        let folders = lib.list_folders().unwrap().len();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(open(cx), "a folder needs a name");
        cx.simulate_input("Atlas");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!open(cx));
        assert_eq!(lib.list_folders().unwrap().len(), folders + 1);
    }

    #[gpui_kit::test]
    fn leaving_a_page_stops_its_playback(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (a, b) = (meeting(&lib, MeetingStatus::Ready), meeting(&lib, MeetingStatus::Ready));
        add_lines(&lib, &a, 3);
        let players = Arc::<Players>::default();
        let (view, cx) = window(cx, &lib, &players);
        go(&view, Route::Meeting(a.clone()), cx);
        cx.simulate_keystrokes("space");
        assert!(players.is_playing());
        // Reloading keeps the page and its playback.
        view.update(cx, |v, cx| v.reload(cx));
        cx.run_until_parked();
        assert_eq!((players.is_playing(), players.opened()), (true, 1));

        // On to another meeting, then to the folder while that one's player still opens.
        go(&view, Route::Meeting(b.clone()), cx);
        assert_eq!((players.is_playing(), players.alive()), (false, 1));
        let inbox = Route::Folder(lib.inbox());
        go(&view, inbox.clone(), cx);
        view.update(cx, |v, cx| {
            v.navigate(Route::Meeting(b), cx);
            v.navigate(inbox.clone(), cx);
        });
        cx.run_until_parked();
        assert_eq!(players.alive(), 0);

        // Deleting the shown meeting.
        go(&view, Route::Meeting(a.clone()), cx);
        cx.simulate_keystrokes("space");
        lib.delete_meeting(&a).unwrap();
        view.update(cx, |v, cx| v.reload(cx));
        assert_eq!((players.is_playing(), players.alive()), (false, 0));
        view.read_with(cx, |v, _| assert_eq!(v.route, inbox));
    }

    #[gpui_kit::test]
    fn closing_the_window_stops_playback(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        let players = Arc::<Players>::default();
        let (view, cx) = window(cx, &lib, &players);
        go(&view, Route::Meeting(id), cx);
        cx.simulate_keystrokes("space");
        assert!(players.is_playing());
        // Only the window keeps the view alive.
        drop(view);
        cx.simulate_keystrokes("cmd-w");
        cx.run_until_parked();
        assert_eq!((players.is_playing(), players.alive()), (false, 0));
    }

    #[test]
    fn the_inbox_has_settings_but_no_rename() {
        assert_eq!(folder_actions(true), [FolderAction::Settings]);
        assert_eq!(folder_actions(false), [FolderAction::Settings, FolderAction::Rename, FolderAction::Delete]);
    }

    #[gpui_kit::test]
    fn deleting_the_meeting_cancels_its_jobs(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 1);
        cx.update(|cx| cx.set_global(services(&Arc::default())));
        let (view, cx) = window(cx, &lib, &Arc::default());
        // Without a provider the jobs fail at once, which is a state to forget too.
        cx.update(|_, cx| summary_jobs::start(&lib, &id, None, cx));
        let about = Subject::Meeting(id.clone());
        cx.update(|_, cx| ask_jobs::start(&lib, &about, "Why?", cx));
        assert!(cx.update(|_, cx| summary_jobs::state(&id, cx)).is_some());
        assert!(cx.update(|_, cx| ask_jobs::asked(&about, cx)).is_some());
        cx.update(|window, cx| view.update(cx, |v, cx| v.delete_meeting(id.clone(), "Sync".into(), window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(lib.meeting(&id).is_err());
        assert_eq!(cx.update(|_, cx| summary_jobs::state(&id, cx)), None);
        assert_eq!(cx.update(|_, cx| ask_jobs::asked(&about, cx)), None);
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let b = cx.debug_bounds(selector).unwrap_or_else(|| panic!("no {selector}"));
        cx.simulate_click(b.center(), Modifiers::default());
        cx.run_until_parked();
    }

    /// Types a question about the folder that is shown and sends it with Return; back once it is
    /// answered.
    fn ask_folder(question: &str, lib: &Library, cx: &mut VisualTestContext) {
        click("question", cx);
        cx.simulate_input(question);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let about = Subject::Folder(lib.inbox());
        wait(cx, "the answer", |cx| cx.update(|_, cx| ask_jobs::asked(&about, cx)).is_none());
    }

    #[gpui_kit::test]
    fn a_folder_is_asked_about_and_a_citation_opens_its_meeting(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        for lines in [3, 2] {
            add_lines(&lib, &meeting(&lib, MeetingStatus::Ready), lines);
        }
        let players = Arc::<Players>::default();
        cx.update(|cx| cx.set_global(with_ai(vec![answers("[5] moved to Monday")])));
        let (view, cx) = window(cx, &lib, &players);
        cx.simulate_resize(size(px(1080.0), px(680.0)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("meetings").is_some() && cx.debug_bounds("question").is_none());

        click("ask-folder", cx);
        assert!(cx.debug_bounds("meetings").is_some() && cx.debug_bounds("suggestion-0").is_some(), "beside the meetings");
        cx.simulate_input("When do we");
        ask_folder(" ship?", &lib, cx);
        let asked = lib.folder_answers(&lib.inbox()).unwrap();
        assert_eq!((asked.len(), asked[0].question.as_str(), asked[0].meetings_read, asked[0].meetings_total), (1, "When do we ship?", 2, 2));
        // The last line of the meeting that is read last: which of the two, their ids decide.
        let cited = asked[0].citations[0].clone();
        assert_eq!((cited.n, cited.title.as_str()), (5, "Sync"));
        assert!(cx.debug_bounds("suggestion-0").is_none(), "the answers take their place");

        // The answer starts with its citation, below the question.
        let list = cx.debug_bounds("answers").expect("the answers");
        cx.simulate_click(list.origin + point(px(24.0), px(68.0)), Modifiers::default());
        cx.run_until_parked();
        view.read_with(cx, |v, _| assert_eq!(v.route, Route::Meeting(cited.meeting.clone())));
        assert_eq!((players.is_playing(), players.position()), (true, cited.start_ms));
        assert_eq!(cx.opened_url(), None);

        // Back in the folder the answer is still beside its meetings.
        go(&view, Route::Folder(lib.inbox()), cx);
        assert!(cx.debug_bounds("answers").is_some() && cx.debug_bounds("meetings").is_some());
        click("ask-folder", cx);
        assert!(cx.debug_bounds("answers").is_none() && cx.debug_bounds("meetings").is_some());
    }

    #[gpui_kit::test]
    fn the_questions_beside_a_folder_are_its_own(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        add_lines(&lib, &meeting(&lib, MeetingStatus::Ready), 2);
        let empty = lib.create_folder("Atlas").unwrap();
        cx.update(|cx| cx.set_global(with_ai(vec![answers("On Monday [2].")])));
        let (view, cx) = window(cx, &lib, &Arc::default());
        cx.simulate_resize(size(px(1080.0), px(680.0)));
        click("ask-folder", cx);
        ask_folder("When?", &lib, cx);
        assert!(cx.debug_bounds("answers").is_some());

        // Another folder: nothing was asked there, and without a transcript nothing can be.
        go(&view, Route::Folder(empty.clone()), cx);
        assert!(cx.debug_bounds("answers").is_none() && cx.debug_bounds("suggestion-0").is_some());
        click("suggestion-0", cx);
        click("question", cx);
        cx.simulate_input("Why?");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| ask_jobs::asked(&Subject::Folder(empty.clone()), cx)), None);
        assert!(lib.folder_answers(&empty).unwrap().is_empty());

        go(&view, Route::Folder(lib.inbox()), cx);
        assert!(cx.debug_bounds("answers").is_some() && cx.debug_bounds("suggestion-0").is_none());

        // A meeting with a transcript arrives in the other folder while its questions are shown.
        go(&view, Route::Folder(empty.clone()), cx);
        let moved = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &moved, 1);
        lib.move_meeting(&moved, &empty).unwrap();
        cx.update(|_, cx| {
            cx.set_global(with_ai(vec![answers("Because [1].")]));
            view.update(cx, |v, cx| v.reload(cx));
        });
        cx.run_until_parked();
        click("suggestion-0", cx);
        let about = Subject::Folder(empty.clone());
        wait(cx, "the answer", |cx| cx.update(|_, cx| ask_jobs::asked(&about, cx)).is_none());
        assert_eq!(lib.folder_answers(&empty).unwrap().len(), 1);
    }

    /// Presses on `from`, moves to `to` and lets go there.
    fn drag(from: &'static str, to: &'static str, cx: &mut VisualTestContext) {
        let center = |id: &'static str, cx: &mut VisualTestContext| cx.debug_bounds(id).unwrap_or_else(|| panic!("{id} is not shown")).center();
        let (a, b) = (center(from, cx), center(to, cx));
        cx.simulate_mouse_down(a, MouseButton::Left, Modifiers::default());
        for step in 1..=4 {
            let part = step as f32 / 4.0;
            cx.simulate_mouse_move(point(a.x + (b.x - a.x) * part, a.y + (b.y - a.y) * part), MouseButton::Left, Modifiers::default());
        }
        cx.simulate_mouse_up(b, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn a_meeting_dragged_onto_a_folder_moves_there(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        let atlas = lib.create_folder("Atlas").unwrap();
        let (view, cx) = window(cx, &lib, &Arc::default());
        let folders = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.model.sections().iter().map(|s| (s.folder.id.clone(), s.meetings.len())).collect::<Vec<_>>());
        assert_eq!(folders(cx), [(lib.inbox(), 1), (atlas.clone(), 0)]);

        drag("meeting-0", "folder-1", cx);
        assert_eq!(lib.meeting(&id).unwrap().folder, atlas);
        // The list is the inbox's still, which it has left.
        assert_eq!(folders(cx), [(lib.inbox(), 0), (atlas.clone(), 1)]);
        assert!(cx.debug_bounds("meeting-0").is_none());
        assert_eq!(view.read_with(cx, |v, _| (v.route.clone(), v.error.clone())), (Route::Folder(lib.inbox()), None));

        // Back again, from the folder it is in now.
        go(&view, Route::Folder(atlas.clone()), cx);
        drag("meeting-0", "folder-0", cx);
        assert_eq!(lib.meeting(&id).unwrap().folder, lib.inbox());

        // Let go anywhere else, it stays, and a click opens it as before.
        go(&view, Route::Folder(lib.inbox()), cx);
        drag("meeting-0", "search", cx);
        assert_eq!(lib.meeting(&id).unwrap().folder, lib.inbox());
        assert_eq!(view.read_with(cx, |v, _| v.route.clone()), Route::Folder(lib.inbox()));
        click("meeting-0", cx);
        assert_eq!(view.read_with(cx, |v, _| v.route.clone()), Route::Meeting(id.clone()));
    }

    #[gpui_kit::test]
    fn a_narrow_window_shows_the_questions_in_place_of_the_meetings(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        add_lines(&lib, &meeting(&lib, MeetingStatus::Ready), 2);
        cx.update(|cx| cx.set_global(with_ai(vec![])));
        let (_view, cx) = window(cx, &lib, &Arc::default());
        cx.simulate_resize(size(px(780.0), px(520.0)));
        cx.run_until_parked();
        click("ask-folder", cx);
        assert!(cx.debug_bounds("question").is_some() && cx.debug_bounds("meetings").is_none());
        click("ask-folder", cx);
        assert!(cx.debug_bounds("question").is_none() && cx.debug_bounds("meetings").is_some());
    }

    #[gpui_kit::test]
    fn deleting_the_folder_stops_the_question_about_it(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let folder = lib.create_folder("Atlas").unwrap();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 1);
        lib.move_meeting(&id, &folder).unwrap();
        cx.update(|cx| cx.set_global(with_ai(vec![Ok(tmee_ai::fake::FakeModel::answering(&["half"]).hanging())])));
        let (view, cx) = window(cx, &lib, &Arc::default());
        let about = Subject::Folder(folder.clone());
        cx.update(|_, cx| ask_jobs::start(&lib, &about, "Why?", cx));
        wait(cx, "some text", |cx| cx.update(|_, cx| ask_jobs::asked(&about, cx)).is_some_and(|a| a.state == ask_jobs::AskState::Writing("half".into())));
        cx.update(|window, cx| view.update(cx, |v, cx| v.delete_folder(folder.clone(), "Atlas".into(), window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(lib.list_folders().unwrap().iter().all(|f| f.id != folder));
        assert_eq!(cx.update(|_, cx| ask_jobs::asked(&about, cx)), None);
        assert_eq!(lib.meeting(&id).unwrap().folder, lib.inbox());
    }
}
