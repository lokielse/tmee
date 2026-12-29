//! The floating captions panel (mode 3): a non-activating, always-on-top panel that shows the
//! latest lines of the live transcript over any app, full-screen ones included.
//!
//! It stays dark in both appearances so it reads over any background. Hovering shows its
//! controls and lets the user scroll back through every line; leaving jumps back to the latest.
//! Dragging the background moves it; its bounds are reported (debounced) so the next recording
//! opens it in the same place.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use objc2_app_kit::{NSAppearance, NSAppearanceCustomization as _, NSAppearanceNameDarkAqua, NSView, NSWindowStyleMask};
use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
use tmee_capture::macos::notify::notify;
use tmee_model::MeetingId;

use crate::l10n::{tr, tr_text};
use crate::library_window::captions_changed;
use crate::library_window::transcript_list::{LineStyle, ListSync, caption_lines, line_turn, speaker_color};
use crate::settings_window;
use crate::transcript::{LiveStatus, TranscriptModel};

/// Finals shown while not hovered (partials come on top of these).
const TURNS: usize = 3;
const DEFAULT_SIZE: Size<Pixels> = size(px(720.0), px(150.0));
const MIN_SIZE: Size<Pixels> = size(px(360.0), px(96.0));
/// Distance of the default panel's bottom edge above the bottom of the main display.
const BOTTOM_MARGIN: Pixels = px(80.0);
const BOUNDS_DEBOUNCE: Duration = Duration::from_millis(500);

const WHITE: Hsla = Hsla { h: 0.0, s: 0.0, l: 1.0, a: 1.0 };
const LINK: u32 = 0x64D2FF;

fn panel_fill() -> Hsla {
    Rgba { r: 18.0 / 255.0, g: 18.0 / 255.0, b: 20.0 / 255.0, a: 0.72 }.into()
}

fn line_style() -> LineStyle {
    LineStyle {
        primary_size: px(18.0),
        primary_weight: FontWeight::MEDIUM,
        primary_color: WHITE,
        secondary_size: px(13.0),
        secondary_color: WHITE.opacity(0.6),
        // The approved mockup's partial color.
        partial_color: WHITE.opacity(0.42),
        dark: true,
    }
}

/// How the recording the panel showed ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub meeting: MeetingId,
    /// `false`: stopping it failed, so parts may be missing.
    pub ok: bool,
}

impl Ended {
    fn copy(&self) -> &'static str {
        if self.ok { tr("Recording saved") } else { tr("Recording stopped with an error") }
    }
}

type OnBounds = Rc<dyn Fn([f32; 4], &mut App)>;
type OnOpenMeeting = Rc<dyn Fn(MeetingId, &mut App)>;
type OnShowMain = Rc<dyn Fn(&mut App)>;

enum Slot {
    Closed,
    /// `open_window` was called and has not finished yet. Set meanwhile: `ended`, a later
    /// `open`'s model and callbacks (`latest`), and `close`.
    Opening { ended: Option<Ended>, latest: Option<(Entity<TranscriptModel>, Callbacks)>, closed: bool },
    Open(AnyWindowHandle, WeakEntity<CaptionsView>),
}

thread_local! {
    static PANEL: RefCell<Slot> = const { RefCell::new(Slot::Closed) };
}

/// The open panel's view (`None` while closed or opening, or once its window is gone).
fn open_view() -> Option<(AnyWindowHandle, Entity<CaptionsView>)> {
    PANEL.with(|p| match &*p.borrow() {
        Slot::Open(h, v) => v.upgrade().map(|v| (*h, v)),
        _ => None,
    })
}

/// Opens the panel showing `model`, or points the open one at `model`. `bounds` are the
/// `[x, y, width, height]` last reported through `on_bounds`, relative to the main display
/// (`None`, or bounds no longer on it, use the default place: centered, 80 pt above its bottom).
/// Never activates the app or takes focus.
pub fn open(
    model: Entity<TranscriptModel>,
    bounds: Option<[f32; 4]>,
    on_bounds: impl Fn([f32; 4], &mut App) + 'static,
    on_open_meeting: impl Fn(MeetingId, &mut App) + 'static,
    on_show_main: impl Fn(&mut App) + 'static,
    cx: &mut App,
) {
    let callbacks = Callbacks { on_bounds: Rc::new(on_bounds), on_open_meeting: Rc::new(on_open_meeting), on_show_main: Rc::new(on_show_main) };
    if let Some((_, view)) = open_view() {
        view.update(cx, |v, cx| v.set_model(model, callbacks, cx));
        return;
    }
    // Set the guard before opening, so a second request meanwhile does not open a second panel;
    // that request's model and callbacks are applied once the panel is open.
    let pending = PANEL.with(|p| {
        let mut p = p.borrow_mut();
        if let Slot::Opening { latest, closed, .. } = &mut *p {
            *latest = Some((model.clone(), callbacks.clone()));
            *closed = false;
            return true;
        }
        *p = Slot::Opening { ended: None, latest: None, closed: false };
        false
    });
    captions_changed(cx);
    if pending {
        return;
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(initial_bounds(bounds, cx))),
        window_min_size: Some(MIN_SIZE),
        titlebar: None,
        kind: WindowKind::PopUp,
        focus: false,
        is_movable: true,
        is_resizable: true,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Blurred,
        ..Default::default()
    };
    // A plain window, not `gpui_kit::open_window`: its root paints the opaque theme background.
    let task = cx.open_window(options, move |window, cx| {
        style_native_panel(window);
        cx.new(|cx| CaptionsView::new(model, callbacks, window, cx))
    });
    cx.spawn(async move |cx| match task.await {
        Ok(handle) => {
            let view = handle.update(cx, |_, _, cx| cx.entity()).ok();
            let (ended, latest, closed) = PANEL.with(|p| {
                let mut p = p.borrow_mut();
                let (ended, latest, closed) = match &mut *p {
                    Slot::Opening { ended, latest, closed } => (ended.take(), latest.take(), *closed),
                    _ => (None, None, true),
                };
                *p = match &view {
                    Some(v) if !closed => Slot::Open(handle.into(), v.downgrade()),
                    _ => Slot::Closed,
                };
                (ended, latest, closed)
            });
            match view {
                _ if closed => cx.update(|cx| remove_panel(handle.into(), cx)),
                Some(v) => v.update(cx, |v, cx| {
                    if let Some((model, callbacks)) = latest {
                        v.set_model(model, callbacks, cx);
                    }
                    if ended.is_some() {
                        v.set_ended(ended, cx);
                    }
                }),
                None => {}
            }
        }
        Err(e) => {
            PANEL.with(|p| *p.borrow_mut() = Slot::Closed);
            cx.update(captions_changed);
            notify("captions-failed", tr("Tmee couldn't show live captions"), &e.to_string(), None, None);
        }
    })
    .detach();
}

/// Closes the panel (no-op when it is closed).
pub fn close(cx: &mut App) {
    let open = open_view();
    PANEL.with(|p| {
        let mut p = p.borrow_mut();
        match &mut *p {
            Slot::Open(..) => *p = Slot::Closed,
            Slot::Opening { closed, .. } => *closed = true,
            Slot::Closed => {}
        }
    });
    captions_changed(cx);
    if let Some((handle, _)) = open {
        remove_panel(handle, cx);
    }
}

/// Any window was closed: forgets the panel if it was that one (e.g. by Cmd-W, not `close`).
pub(crate) fn window_closed(id: WindowId, cx: &mut App) {
    let ours = PANEL.with(|p| {
        let mut p = p.borrow_mut();
        let ours = matches!(&*p, Slot::Open(h, _) if h.window_id() == id);
        if ours {
            *p = Slot::Closed;
        }
        ours
    });
    if ours {
        captions_changed(cx);
    }
}

/// `window` is a captions panel, also while it is opening or closing.
pub(crate) fn is_panel(window: AnyWindowHandle) -> bool {
    window.downcast::<CaptionsView>().is_some()
}

/// Removes the panel's window. Deferred: while GPUI dispatches an event to a window (the × button
/// calls `close`), that window is out of `cx.windows` and updating it fails.
fn remove_panel(handle: AnyWindowHandle, cx: &mut App) {
    cx.defer(move |cx| {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    });
}

/// The panel is open (or opening).
pub fn is_open(_cx: &App) -> bool {
    PANEL.with(|p| match &*p.borrow() {
        Slot::Closed => false,
        Slot::Opening { closed, .. } => !closed,
        Slot::Open(_, v) => v.upgrade().is_some(),
    })
}

/// `Some`: the recording ended; the panel shows "Recording saved" (or that it stopped with an
/// error) and "Open transcript", which opens the meeting through `on_open_meeting`. `None` hides
/// that footer again (a new recording started).
pub fn set_ended(how: Option<Ended>, cx: &mut App) {
    if let Some((_, view)) = open_view() {
        view.update(cx, |v, cx| v.set_ended(how, cx));
        return;
    }
    PANEL.with(|p| {
        if let Slot::Opening { ended, .. } = &mut *p.borrow_mut() {
            *ended = how;
        }
    });
}

/// What the footer of the open panel is about.
#[cfg(test)]
pub(crate) fn ended(cx: &App) -> Option<Ended> {
    open_view().and_then(|(_, v)| v.read(cx).ended.clone())
}

/// The remembered bounds when they are still on the main display, else the default place. The
/// panel opens on the main display: GPUI places new windows relative to it.
fn initial_bounds(saved: Option<[f32; 4]>, cx: &App) -> Bounds<Pixels> {
    let display = cx.primary_display().map(|d| d.bounds()).unwrap_or_else(|| Bounds::new(point(px(0.0), px(0.0)), size(px(1440.0), px(900.0))));
    let saved = saved
        .map(|[x, y, w, h]| Bounds::new(point(px(x), px(y)), size(px(w).max(MIN_SIZE.width), px(h).max(MIN_SIZE.height))))
        .filter(|b| display.intersects(b));
    if let Some(b) = saved {
        return b;
    }
    let origin = point(
        display.origin.x + (display.size.width - DEFAULT_SIZE.width) / 2.0,
        display.origin.y + display.size.height - BOTTOM_MARGIN - DEFAULT_SIZE.height,
    );
    Bounds::new(origin, DEFAULT_SIZE)
}

/// What GPUI does not set for a title-less panel: hidden traffic lights, user resizing (GPUI only
/// applies `is_resizable` to windows with a titlebar), and the dark appearance so the blur
/// behind the fill stays dark over light backgrounds too.
fn style_native_panel(window: &mut Window) {
    window.set_native_titlebar_visibility(false);
    let Ok(handle) = window.window_handle() else { return };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return };
    // SAFETY: GPUI's AppKit handle is its live content view; this runs on the main thread while
    // the window is being built, so the view outlives this borrow.
    let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
    let Some(ns_window) = view.window() else { return };
    ns_window.setStyleMask(ns_window.styleMask() | NSWindowStyleMask::Resizable);
    // SAFETY: an AppKit constant string.
    if let Some(dark) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }) {
        ns_window.setAppearance(Some(&dark));
    }
}

#[derive(Clone)]
struct Callbacks {
    on_bounds: OnBounds,
    on_open_meeting: OnOpenMeeting,
    on_show_main: OnShowMain,
}

pub struct CaptionsView {
    model: Entity<TranscriptModel>,
    callbacks: Callbacks,
    ended: Option<Ended>,
    /// Hovered: the controls show and every line scrolls (`list`); otherwise the latest lines.
    hovered: bool,
    list: ListSync,
    bounds_report: Option<Task<()>>,
    _model_sub: Subscription,
    _bounds_sub: Subscription,
}

impl CaptionsView {
    fn new(model: Entity<TranscriptModel>, callbacks: Callbacks, window: &mut Window, cx: &mut Context<Self>) -> Self {
        CaptionsView {
            _model_sub: cx.observe(&model, |v, _, cx| v.model_changed(cx)),
            _bounds_sub: cx.observe_window_bounds(window, |v, window, cx| v.bounds_changed(window, cx)),
            model,
            callbacks,
            ended: None,
            hovered: false,
            list: ListSync::new(ListState::new(0, ListAlignment::Bottom, px(200.0))),
            bounds_report: None,
        }
    }

    fn set_model(&mut self, model: Entity<TranscriptModel>, callbacks: Callbacks, cx: &mut Context<Self>) {
        self.callbacks = callbacks;
        if model != self.model {
            self._model_sub = cx.observe(&model, |v, _, cx| v.model_changed(cx));
            self.model = model;
            self.reset_list(cx);
        }
        cx.notify();
    }

    fn set_ended(&mut self, how: Option<Ended>, cx: &mut Context<Self>) {
        self.ended = how;
        cx.notify();
    }

    /// Forgets every measured row and shows the latest lines at the bottom.
    fn reset_list(&mut self, cx: &App) {
        self.list.reset(self.model.read(cx));
    }

    fn model_changed(&mut self, cx: &mut Context<Self>) {
        if self.hovered {
            // Keeps the scroll position when the user is reading further back.
            self.list.update(self.model.read(cx));
        }
        cx.notify();
    }

    fn set_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if hovered == self.hovered {
            return;
        }
        self.hovered = hovered;
        if hovered {
            self.reset_list(cx);
        }
        cx.notify();
    }

    fn bounds_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Replacing the task cancels the pending report.
        self.bounds_report = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(BOUNDS_DEBOUNCE).await;
            let _ = this.update_in(cx, |v, window, cx| {
                let b = window.bounds();
                (v.callbacks.on_bounds)([b.origin.x.as_f32(), b.origin.y.as_f32(), b.size.width.as_f32(), b.size.height.as_f32()], cx);
            });
        }));
    }

    // ---- rendering ----

    /// The latest lines, bottom-aligned; older ones fade (all of them once the recording ended).
    fn render_latest(&self, cx: &App) -> Div {
        let style = line_style();
        let lines = caption_lines(self.model.read(cx), TURNS);
        let n = lines.len();
        let ended = self.ended.is_some();
        div().flex_1().min_h_0().overflow_hidden().flex().flex_col().justify_end().gap(px(10.0)).children(
            lines.into_iter().enumerate().map(|(i, l)| line_turn(l, &style).flex_none().when(ended || i + 2 < n, |d| d.opacity(0.55))),
        )
    }

    /// Every line, scrollable; virtualized so a two-hour meeting stays cheap.
    fn render_all(&self) -> impl IntoElement {
        let model = self.model.downgrade();
        let style = line_style();
        list(self.list.list.clone(), move |ix, _, cx| {
            let Some(model) = model.upgrade() else { return div().into_any_element() };
            match model.read(cx).lines().get(ix) {
                Some(l) => line_turn(l, &style).when(ix > 0, |d| d.pt(px(10.0))).into_any_element(),
                None => div().into_any_element(),
            }
        })
        .flex_1()
        .min_h_0()
    }

    /// The status shown instead of lines: preparing, listening, failed or not started.
    fn render_status(&self, status: &LiveStatus) -> Div {
        let row = div().flex().items_center().gap(px(8.0)).text_size(px(13.0)).text_color(WHITE.opacity(0.75));
        match status {
            LiveStatus::Preparing => row.child(Spinner::new().xsmall().color(WHITE)).child(tr("Downloading speech model…")),
            LiveStatus::Listening => row.child(div().flex_none().size(px(6.0)).rounded_full().bg(speaker_color("Others"))).child(tr("Listening…")),
            LiveStatus::Failed(reason) => row.child(unavailable_copy(reason, self.ended.is_none())),
            LiveStatus::Idle => row.child(tr("Starting live captions…")),
        }
    }

    /// A small line under the captions with a top hairline.
    fn note() -> Div {
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.0))
            .mt(px(8.0))
            .pt(px(8.0))
            .border_t(px(0.5))
            .border_color(WHITE.opacity(0.12))
            .text_size(px(12.0))
    }

    fn link(id: &'static str, label: &'static str, on_click: impl Fn(&mut App) + 'static) -> Stateful<Div> {
        div()
            .id(id)
            .flex_none()
            .cursor_pointer()
            .text_color(rgb(LINK))
            .hover(|d| d.underline())
            .child(label)
            // Not a window drag.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| on_click(cx))
    }

    fn control(id: &'static str, icon: IconName, on_click: impl Fn(&mut App) + 'static) -> Stateful<Div> {
        div()
            .id(id)
            .size(px(22.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .bg(WHITE.opacity(0.12))
            .hover(|d| d.bg(WHITE.opacity(0.22)))
            .cursor_pointer()
            .child(Icon::new(icon).size(px(12.0)).text_color(WHITE.opacity(0.8)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| on_click(cx))
    }
}

/// "Live captions unavailable: <reason>", plus "Recording continues." while recording.
fn unavailable_copy(reason: &str, recording: bool) -> String {
    let mut s = trf!("Live captions unavailable: {reason}", reason = tr_text(reason.trim()));
    if recording {
        if !s.ends_with(['.', '!', '?', '。', '！', '？']) {
            s.push_str(tr("."));
        }
        s.push_str(tr(" Recording continues."));
    }
    s
}

impl Render for CaptionsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let status = model.status();
        let has_lines = !model.lines().is_empty();
        let hint = model.translation_hint();
        let failed = matches!(status, LiveStatus::Failed(_));
        let body = if !has_lines {
            div().flex_1().min_h_0().flex().flex_col().justify_center().child(self.render_status(&status))
        } else if self.hovered {
            div().flex_1().min_h_0().flex().flex_col().child(self.render_all())
        } else {
            self.render_latest(cx)
        };
        let on_show_main = self.callbacks.on_show_main.clone();
        let on_open_meeting = self.callbacks.on_open_meeting.clone();
        div()
            .id("captions")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .p(px(16.0))
            .rounded(px(14.0))
            .bg(panel_fill())
            .font_family(cx.theme().font_family.clone())
            .text_color(WHITE)
            .on_hover(cx.listener(|v, hovered: &bool, _, cx| v.set_hovered(*hovered, cx)))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .child(body)
            // Lines are still shown when the engine fails later on; say why they stopped.
            .when(has_lines && failed, |d| d.child(Self::note().text_color(WHITE.opacity(0.62)).child(self.render_status(&status))))
            .when_some(hint, |d, hint| {
                d.child(
                    Self::note()
                        .text_color(WHITE.opacity(0.62))
                        .child(div().min_w_0().child(tr_text(&hint.text)))
                        .child(Self::link("translation-settings", tr("Open Settings"), move |cx| settings_window::fix_translation(hint.by_provider, cx))),
                )
            })
            .when_some(self.ended.clone(), |d, ended| {
                d.child(
                    Self::note()
                        .mt(px(10.0))
                        .pt(px(9.0))
                        .justify_between()
                        .text_color(WHITE.opacity(0.7))
                        .child(ended.copy())
                        .child(Self::link("open-transcript", tr("Open transcript"), move |cx| on_open_meeting(ended.meeting.clone(), cx))),
                )
            })
            .when(self.hovered, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(10.0))
                        .right(px(12.0))
                        .flex()
                        .gap(px(6.0))
                        .child(Self::control("show-main", IconName::PanelLeft, move |cx| on_show_main(cx)))
                        .child(Self::control("close", IconName::Close, close)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Ended, MeetingId, unavailable_copy};

    #[test]
    fn a_failed_stop_is_not_called_saved() {
        let copy = |ok| Ended { meeting: MeetingId("m".into()), ok }.copy();
        assert_eq!((copy(true), copy(false)), ("Recording saved", "Recording stopped with an error"));
    }

    #[test]
    fn unavailable_copy_says_recording_continues() {
        assert_eq!(
            unavailable_copy("the speech model couldn't be downloaded", true),
            "Live captions unavailable: the speech model couldn't be downloaded. Recording continues."
        );
        assert_eq!(unavailable_copy("No speech engine.", true), "Live captions unavailable: No speech engine. Recording continues.");
        assert_eq!(unavailable_copy("No speech engine.", false), "Live captions unavailable: No speech engine.");
    }
}
