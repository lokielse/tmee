//! The library window (gpui-kit). One instance at a time; opening it gives the app a Dock icon
//! (activation policy `Regular`), and closing the last window returns to the menu bar only
//! (`Accessory`).

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, Theme, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use objc2_app_kit::{NSColor, NSColorSpace, NSWorkspace};
use objc2_foundation::{NSArray, NSString, NSURL};
use tmee_model::{FolderId, MeetingId, MeetingStatus};
use tmee_capture::macos::notify::notify;
use tmee_store::Library;

use super::{FolderSection, LibraryModel, MeetingRow};

actions!(tmee_library, [
    /// Closes the key window (File → Close Window, Cmd-W).
    CloseWindow
]);

enum Slot {
    Closed,
    /// `open_window` was called and has not finished yet.
    Opening,
    Open(AnyWindowHandle, WeakEntity<LibraryView>),
}

thread_local! {
    static WINDOW: RefCell<Slot> = const { RefCell::new(Slot::Closed) };
}

/// Call once at launch: Cmd-W closes the key window, and closing the last window hides the
/// Dock icon again (the permissions window counts too).
pub fn install(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("cmd-w", CloseWindow, None)]);
    cx.on_action(|_: &CloseWindow, cx| {
        if let Some(w) = cx.active_window() {
            let _ = w.update(cx, |_, window, _| window.remove_window());
        }
    });
    cx.on_window_closed(|cx, id| {
        let opening = WINDOW.with(|w| {
            let mut w = w.borrow_mut();
            if matches!(&*w, Slot::Open(h, _) if h.window_id() == id) {
                *w = Slot::Closed;
            }
            matches!(&*w, Slot::Opening)
        });
        if cx.windows().is_empty() && !opening {
            cx.set_activation_policy(ActivationPolicy::Accessory);
        }
    })
    .detach();
}

/// Opens the library window, or brings the open one to the front. `shortcut` is the start/stop
/// shortcut shown in the empty state, e.g. "⌃⌥⌘R".
pub fn open(lib: Library, shortcut: String, cx: &mut App) {
    cx.set_activation_policy(ActivationPolicy::Regular);
    cx.activate(true);
    // Set the guard before opening, so a second request meanwhile does not open a second window.
    let previous = WINDOW.with(|w| {
        let mut w = w.borrow_mut();
        match &*w {
            Slot::Closed => {
                *w = Slot::Opening;
                None
            }
            Slot::Opening => Some(None),
            Slot::Open(h, v) => Some(Some((*h, v.clone()))),
        }
    });
    match previous {
        Some(Some((handle, view))) => {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            let _ = view.update(cx, |v, cx| {
                v.set_shortcut(&shortcut);
                v.reload(cx);
            });
            return;
        }
        Some(None) => return,
        None => {}
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(780.0), px(520.0)), cx))),
        window_min_size: Some(size(px(560.0), px(360.0))),
        titlebar: Some(TitlebarOptions { title: Some("Tmee Library".into()), ..Default::default() }),
        kind: WindowKind::Normal,
        focus: true,
        ..Default::default()
    };
    let task = gpui_kit::open_window(options, cx, move |window, cx| {
        sync_theme(window, cx);
        let view = cx.new(|cx| LibraryView::new(lib, shortcut, window, cx));
        view.read(cx).focus.clone().focus(window, cx);
        view
    });
    cx.spawn(async move |cx| {
        let slot = match task.await {
            Ok((handle, view)) => Slot::Open(handle, view.downgrade()),
            Err(e) => {
                notify("library-failed", "Tmee couldn't open the library", &e.to_string(), None, None);
                Slot::Closed
            }
        };
        let failed = matches!(slot, Slot::Closed);
        WINDOW.with(|w| *w.borrow_mut() = slot);
        if failed {
            cx.update(|cx| {
                if cx.windows().is_empty() {
                    cx.set_activation_policy(ActivationPolicy::Accessory);
                }
            });
        }
    })
    .detach();
}

/// Reloads the open library window from the store (no-op when it is closed).
pub fn reload(cx: &mut App) {
    let view = WINDOW.with(|w| match &*w.borrow() {
        Slot::Open(_, v) => v.upgrade(),
        _ => None,
    });
    if let Some(v) = view {
        v.update(cx, |v, cx| v.reload(cx));
    }
}

/// Follows the system light/dark appearance and accent color.
pub fn sync_theme(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
    if let Some(accent) = system_accent() {
        Theme::update(cx, |t| {
            t.primary = accent;
            t.primary_hover = accent.opacity(0.9);
            t.primary_active = accent.opacity(0.8);
            t.button_primary = accent;
            t.button_primary_hover = accent.opacity(0.9);
            t.button_primary_active = accent.opacity(0.8);
            t.ring = accent;
            t.list_active = accent.alpha(0.18);
            t.list_active_border = accent;
        });
    }
}

fn system_accent() -> Option<Hsla> {
    let c = NSColor::controlAccentColor().colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    Some(Rgba { r: c.redComponent() as f32, g: c.greenComponent() as f32, b: c.blueComponent() as f32, a: 1.0 }.into())
}

fn empty_copy(shortcut: &str) -> SharedString {
    format!("No recordings yet. Start one from the menu bar or press {shortcut}.").into()
}

fn reveal_in_finder(dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        return Err("Its folder is missing on disk.".into());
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

pub struct LibraryView {
    lib: Library,
    model: LibraryModel,
    selected: FolderId,
    /// The last change that failed.
    error: Option<SharedString>,
    /// The library could not be read; `model` is the last good snapshot (empty at first).
    load_error: Option<SharedString>,
    empty_copy: SharedString,
    focus: FocusHandle,
    dialog: Option<NameDialog>,
    _subs: Vec<Subscription>,
}

impl LibraryView {
    fn new(lib: Library, shortcut: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subs = vec![
            window.observe_window_appearance(|window, cx| sync_theme(window, cx)),
            cx.observe_window_activation(window, |v, window, cx| {
                if window.is_window_active() {
                    sync_theme(window, cx);
                    v.reload(cx);
                }
            }),
        ];
        let mut v = LibraryView {
            selected: lib.inbox(),
            lib,
            model: LibraryModel::default(),
            error: None,
            load_error: None,
            empty_copy: empty_copy(&shortcut),
            focus: cx.focus_handle(),
            dialog: None,
            _subs: subs,
        };
        v.reload(cx);
        v
    }

    fn set_shortcut(&mut self, shortcut: &str) {
        self.empty_copy = empty_copy(shortcut);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        match LibraryModel::load(&self.lib) {
            Ok(m) => {
                if !m.sections().iter().any(|s| s.folder.id == self.selected) {
                    self.selected = self.lib.inbox();
                }
                self.model = m;
                self.load_error = None;
            }
            Err(e) => self.load_error = Some(format!("Couldn't read the library: {e}").into()),
        }
        cx.notify();
    }

    /// Reloads after a library change; returns the change's error as user-facing text.
    fn changed(&mut self, what: &str, r: tmee_store::Result<()>, cx: &mut Context<Self>) -> Result<(), String> {
        self.reload(cx);
        r.map_err(|e| format!("Couldn't {what}: {e}"))
    }

    /// Shows the outcome of a change in the window's banner.
    fn report(&mut self, r: Result<(), String>, cx: &mut Context<Self>) {
        self.error = r.err().map(Into::into);
        cx.notify();
    }

    fn section(&self) -> Option<&FolderSection> {
        self.model.sections().iter().find(|s| s.folder.id == self.selected)
    }

    fn select(&mut self, id: FolderId, cx: &mut Context<Self>) {
        self.selected = id;
        cx.notify();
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
            dialog.title(title).w(px(360.0)).child(field.clone()).footer(
                DialogFooter::new()
                    .child(Button::new("cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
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
                .ok_text("Delete")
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
            v.changed("create the folder", r.map(|_| ()), cx)?;
            if let Some(id) = id {
                v.select(id, cx);
            }
            Ok(())
        });
        self.open_name_dialog("New folder", "Create", String::new(), submit, window, cx);
    }

    fn rename_folder(&mut self, id: FolderId, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let submit: Submit = Rc::new(move |v, name, cx| {
            let r = v.lib.rename_folder(&id, &name);
            v.changed("rename the folder", r, cx)
        });
        self.open_name_dialog("Rename folder", "Rename", name, submit, window, cx);
    }

    fn delete_folder(&mut self, id: FolderId, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_delete(
            format!("Delete “{name}”?"),
            "Its meetings move to Inbox.",
            move |v, cx| {
                let r = v.lib.delete_folder(&id);
                let r = v.changed("delete the folder", r, cx);
                v.report(r, cx);
            },
            window,
            cx,
        );
    }

    fn rename_meeting(&mut self, id: MeetingId, title: String, window: &mut Window, cx: &mut Context<Self>) {
        let submit: Submit = Rc::new(move |v, title, cx| {
            let r = v.lib.rename_meeting(&id, &title);
            v.changed("rename the meeting", r, cx)
        });
        self.open_name_dialog("Rename meeting", "Rename", title, submit, window, cx);
    }

    fn move_meeting(&mut self, id: MeetingId, folder: FolderId, cx: &mut Context<Self>) {
        let r = self.lib.move_meeting(&id, &folder);
        let r = self.changed("move the meeting", r, cx);
        self.report(r, cx);
    }

    fn delete_meeting(&mut self, id: MeetingId, title: String, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_delete(
            format!("Delete “{title}”?"),
            "Its recordings are removed from this Mac.",
            move |v, cx| {
                let r = v.lib.delete_meeting(&id);
                let r = v.changed("delete the meeting", r, cx);
                v.report(r, cx);
            },
            window,
            cx,
        );
    }

    fn reveal(&mut self, id: MeetingId, cx: &mut Context<Self>) {
        let r = reveal_in_finder(&self.lib.meeting_dir(&id)).map_err(|e| format!("Couldn't show the meeting in Finder. {e}"));
        self.report(r, cx);
    }

    // ---- rendering ----

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme();
        let inbox = self.lib.inbox();
        let this = cx.entity().downgrade();
        let rows = self.model.sections().iter().enumerate().map(|(ix, s)| {
            let selected = s.folder.id == self.selected;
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
            if is_inbox {
                return row.into_any_element();
            }
            let (id, name, this) = (s.folder.id.clone(), s.folder.name.clone(), this.clone());
            row.context_menu(move |menu, _, _| folder_menu(menu, &this, &id, &name)).into_any_element()
        });
        v_flex()
            .w(px(210.0))
            .flex_none()
            .h_full()
            .bg(t.sidebar)
            .border_r_1()
            .border_color(t.sidebar_border)
            .child(
                h_flex()
                    .justify_between()
                    .pl_3()
                    .pr_1p5()
                    .pt_2()
                    .pb_1()
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(t.muted_foreground).child("Folders"))
                    .child(
                        Button::new("new-folder")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .tooltip("New folder")
                            .on_click(cx.listener(|v, _, window, cx| v.new_folder(window, cx))),
                    ),
            )
            .child(div().id("folders").flex_1().min_h_0().px_1p5().pb_2().overflow_y_scrollbar().child(v_flex().gap_0p5().children(rows)))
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
                .filter(|s| s.folder.id != self.selected)
                .map(|s| (s.folder.id.clone(), s.folder.name.clone()))
                .collect(),
        });
        let badge = match m.status {
            MeetingStatus::Recovered => Some(("Recovered", t.warning)),
            MeetingStatus::Failed => Some(("Failed", t.danger)),
            _ => None,
        };
        let trailing = match m.status {
            MeetingStatus::Recording => "Recording…".to_owned(),
            MeetingStatus::Finalizing => "Saving…".to_owned(),
            _ => m.duration_label.clone(),
        };
        let meta = if m.has_video { format!("{} · Video", m.started_at_label) } else { m.started_at_label.clone() };
        let (menu_ctx, button_ctx) = (ctx.clone(), ctx);
        h_flex()
            .id(("meeting", ix))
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
                Button::new(("meeting-menu", ix))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Ellipsis)
                    .tooltip("Actions")
                    .dropdown_menu(move |menu, window, cx| meeting_menu(menu, &button_ctx, window, cx)),
            )
            .context_menu(move |menu, window, cx| meeting_menu(menu, &menu_ctx, window, cx))
            .into_any_element()
    }

    fn render_main(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme().clone();
        let Some(section) = self.section().cloned() else {
            // Nothing could be read yet (e.g. the database is locked or damaged).
            let msg = self.load_error.clone().unwrap_or_else(|| "The library is empty.".into());
            return v_flex()
                .flex_1()
                .h_full()
                .items_center()
                .justify_center()
                .gap_3()
                .px_8()
                .child(div().max_w(px(360.0)).text_center().text_sm().text_color(t.muted_foreground).child(msg))
                .child(Button::new("retry").outline().small().label("Try again").on_click(cx.listener(|v, _, _, cx| v.reload(cx))))
                .into_any_element();
        };
        let is_inbox = section.folder.id == self.lib.inbox();
        let count = match section.meetings.len() {
            1 => "1 meeting".to_owned(),
            n => format!("{n} meetings"),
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
            .when(!is_inbox, |d| {
                d.child(
                    Button::new("folder-menu")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Ellipsis)
                        .tooltip("Folder actions")
                        .dropdown_menu(move |menu, _, _| folder_menu(menu, &this, &fid, &fname)),
                )
            });
        let banner = |id: &'static str, e: SharedString, dismiss: bool, cx: &mut Context<Self>| {
            h_flex()
                .mx_5()
                .mb_2()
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
                    Button::new(id).ghost().xsmall().icon(IconName::Close).tooltip("Dismiss").on_click(cx.listener(|v, _, _, cx| {
                        v.error = None;
                        cx.notify();
                    }))
                } else {
                    Button::new(id).ghost().xsmall().label("Try again").on_click(cx.listener(|v, _, _, cx| v.reload(cx)))
                })
        };
        let mut banners = Vec::new();
        if let Some(e) = self.load_error.clone() {
            banners.push(banner("retry-load", e, false, cx));
        }
        if let Some(e) = self.error.clone() {
            banners.push(banner("dismiss-error", e, true, cx));
        }
        let body = if section.meetings.is_empty() {
            let copy: SharedString = if self.model.is_empty() { self.empty_copy.clone() } else { "No meetings in this folder.".into() };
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
            div().id("meetings").flex_1().min_h_0().px_2().pb_2().overflow_y_scrollbar().child(v_flex().gap_0p5().children(rows)).into_any_element()
        };
        v_flex().flex_1().min_w_0().h_full().child(header).children(banners).child(body).into_any_element()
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
    let menu = menu.item(item("Rename", |v, m, w, cx| v.rename_meeting(m.id.clone(), m.title.clone(), w, cx)));
    let menu = if m.folders.is_empty() {
        menu
    } else {
        menu.submenu("Move to", window, cx, move |mut sub, _, _| {
            for (fid, name) in &targets.folders {
                let (m, fid) = (targets.clone(), fid.clone());
                sub = sub.item(PopupMenuItem::new(name.clone()).on_click(move |_, _, cx| {
                    let _ = m.view.update(cx, |v, cx| v.move_meeting(m.id.clone(), fid.clone(), cx));
                }));
            }
            sub
        })
    };
    menu.item(item("Reveal in Finder", |v, m, _, cx| v.reveal(m.id.clone(), cx)))
        .separator()
        .item(item("Delete", |v, m, w, cx| v.delete_meeting(m.id.clone(), m.title.clone(), w, cx)).danger().disabled(m.busy))
}

fn folder_menu(menu: PopupMenu, view: &WeakEntity<LibraryView>, id: &FolderId, name: &str) -> PopupMenu {
    let (v1, id1, n1) = (view.clone(), id.clone(), name.to_owned());
    let (v2, id2, n2) = (view.clone(), id.clone(), name.to_owned());
    menu.item(PopupMenuItem::new("Rename").on_click(move |_, window, cx| {
        let _ = v1.update(cx, |v, cx| v.rename_folder(id1.clone(), n1.clone(), window, cx));
    }))
    .separator()
    .item(PopupMenuItem::new("Delete").danger().on_click(move |_, window, cx| {
        let _ = v2.update(cx, |v, cx| v.delete_folder(id2.clone(), n2.clone(), window, cx));
    }))
}

impl Render for LibraryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        let (bg, fg) = (t.background, t.foreground);
        h_flex()
            .track_focus(&self.focus)
            .size_full()
            .items_start()
            .bg(bg)
            .text_color(fg)
            .child(self.render_sidebar(cx))
            .child(self.render_main(cx))
    }
}
