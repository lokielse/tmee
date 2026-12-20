//! Permissions: the one-time explanation window, Screen Recording preflight, and the System
//! Settings deep links used by the window and by health-warning notifications.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Sizable, Theme};
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder as _;

pub const MICROPHONE_URL: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";
pub const AUDIO_CAPTURE_URL: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_AudioCapture";
pub const SCREEN_CAPTURE_URL: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

/// Screen Recording is granted (never prompts).
pub fn screen_capture_granted() -> bool {
    // SAFETY: no arguments; safe to call from any thread.
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// Asks for Screen Recording: macOS shows its prompt once, later calls return the current state.
pub fn request_screen_capture() -> bool {
    // SAFETY: no arguments.
    unsafe { CGRequestScreenCaptureAccess() }
}

struct Row {
    id: &'static str,
    title: &'static str,
    why: &'static str,
    path: &'static str,
    url: &'static str,
}

const MICROPHONE: Row = Row {
    id: "mic",
    title: "Microphone",
    why: "Records your voice, so you are part of the meeting transcript.",
    path: "Privacy & Security → Microphone",
    url: MICROPHONE_URL,
};
const SYSTEM_AUDIO: Row = Row {
    id: "system-audio",
    title: "System audio",
    why: "Records the sound your Mac plays, so the other participants are in the transcript.",
    path: "Privacy & Security → Screen & System Audio Recording",
    url: AUDIO_CAPTURE_URL,
};
const SCREEN: Row = Row {
    id: "screen",
    title: "Screen recording",
    why: "Records the display or window you chose under Video.",
    path: "Privacy & Security → Screen & System Audio Recording",
    url: SCREEN_CAPTURE_URL,
};

enum Slot {
    Closed,
    /// `open_window` was called and has not finished yet.
    Opening,
    Open(AnyWindowHandle),
}

thread_local! {
    /// The permissions window, replaced when it is opened again.
    static WINDOW: std::cell::RefCell<Slot> = const { std::cell::RefCell::new(Slot::Closed) };
}

pub struct PermissionsView {
    show_screen: bool,
    _appearance: Subscription,
}

impl PermissionsView {
    fn row(&self, row: &Row, first: bool, cx: &App) -> impl IntoElement + use<> {
        let t = cx.theme();
        let url = row.url;
        div()
            .flex()
            .items_center()
            .gap_4()
            .px_4()
            .py_3()
            .when(!first, |d| d.border_t_1().border_color(t.border))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .gap_0p5()
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(row.title))
                    .child(div().text_xs().text_color(t.muted_foreground).child(row.why))
                    .child(div().text_xs().text_color(t.muted_foreground).opacity(0.8).child(row.path)),
            )
            .child(
                Button::new(row.id)
                    .outline()
                    .small()
                    .label("Open System Settings")
                    .on_click(move |_, _, cx| cx.open_url(url)),
            )
    }
}

impl Render for PermissionsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows = vec![self.row(&MICROPHONE, true, cx).into_any_element(), self.row(&SYSTEM_AUDIO, false, cx).into_any_element()];
        if self.show_screen {
            rows.push(self.row(&SCREEN, false, cx).into_any_element());
        }
        let t = cx.theme();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .px_5()
            .pt_4()
            .pb_5()
            .bg(t.background)
            .text_color(t.foreground)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child("Tmee records only what you allow"))
                    .child(div().text_sm().text_color(t.muted_foreground).child(
                        "macOS asks the first time you record. If you declined, or a track stays silent, turn Tmee on in System Settings.",
                    )),
            )
            .child(div().flex().flex_col().rounded_lg().border_1().border_color(t.border).children(rows))
            .child(
                div().flex().justify_end().child(
                    Button::new("done").primary().small().label("Done").on_click(|_, window, _| window.remove_window()),
                ),
            )
    }
}

/// Opens the permissions window (or re-opens it with the screen row when asked). Follows the
/// system light/dark appearance.
pub fn open(show_screen: bool, cx: &mut App) {
    // Set the guard before opening, so a second request meanwhile does not open a second window.
    match WINDOW.with(|w| w.replace(Slot::Opening)) {
        Slot::Opening => return,
        Slot::Open(old) => {
            let _ = old.update(cx, |_, window, _| window.remove_window());
        }
        Slot::Closed => {}
    }
    let height = if show_screen { 384.0 } else { 300.0 };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(500.0), px(height)), cx))),
        titlebar: Some(TitlebarOptions { title: Some("Tmee Permissions".into()), ..Default::default() }),
        is_resizable: false,
        is_minimizable: false,
        focus: true,
        ..Default::default()
    };
    cx.activate(true);
    let task = gpui_kit::open_window(options, cx, move |window, cx| {
        Theme::sync_system_appearance(Some(window), cx);
        let appearance = window.observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx));
        cx.new(|_| PermissionsView { show_screen, _appearance: appearance })
    });
    cx.spawn(async move |_| {
        let slot = match task.await {
            Ok((handle, _)) => Slot::Open(handle),
            Err(_) => Slot::Closed,
        };
        WINDOW.with(|w| *w.borrow_mut() = slot);
    })
    .detach();
}
