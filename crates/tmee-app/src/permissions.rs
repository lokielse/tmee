//! Permissions: the one-time explanation window, Screen Recording preflight, and the System
//! Settings deep links used by the window and by health-warning notifications.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder as _;
use tmee_app::l10n::tr;
use tmee_app::library_window::sync_theme;
use tmee_capture::macos::mic::{self, MicPermission};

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

#[derive(Debug, PartialEq, Eq)]
enum Action {
    RequestMic,
    Settings(&'static str),
    Status(&'static str),
}

fn microphone_action(permission: MicPermission, pending: bool) -> Action {
    match permission {
        MicPermission::NotDetermined if pending => Action::Status(tr("Waiting for macOS…")),
        MicPermission::NotDetermined => Action::RequestMic,
        MicPermission::Authorized => Action::Status(tr("Allowed")),
        MicPermission::Denied => Action::Settings(MICROPHONE_URL),
        MicPermission::Restricted => Action::Status(tr("Restricted")),
    }
}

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
    requesting: bool,
    _appearance: Subscription,
    _activation: Subscription,
}

impl PermissionsView {
    fn request_mic(&mut self, cx: &mut Context<Self>) {
        if self.requesting {
            return;
        }
        self.requesting = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            mic::request_permission().await;
            let _ = this.update(cx, |view, cx| {
                view.requesting = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn row(title: &'static str, detail: &'static str, action: Action, first: bool, cx: &Context<Self>) -> Div {
        let t = cx.theme();
        let control = match action {
            Action::RequestMic => Button::new(title)
                .primary()
                .small()
                .label(tr("Allow Microphone"))
                .on_click(cx.listener(|view, _, _, cx| view.request_mic(cx)))
                .into_any_element(),
            Action::Settings(url) => Button::new(title)
                .outline()
                .small()
                .label(tr("Open Settings…"))
                .on_click(move |_, _, cx| cx.open_url(url))
                .into_any_element(),
            Action::Status(label) => div().text_sm().text_color(t.muted_foreground).child(label).into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .px_4()
            .py_3()
            .when(!first, |d| d.border_t_1().border_color(t.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                    .child(control),
            )
            .child(div().text_xs().text_color(t.muted_foreground).child(detail))
    }
}

impl Render for PermissionsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let permission = mic::permission();
        let detail = match permission {
            MicPermission::Denied => tr("Turn on Tmee in Privacy & Security → Microphone to record your voice."),
            MicPermission::Restricted => tr("Your Mac restricts microphone access. Contact your administrator."),
            _ => tr("Include your voice in the recording and transcript."),
        };
        let t = cx.theme();
        let rows = div()
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(t.border)
            .child(Self::row(tr("Microphone"), detail, microphone_action(permission, self.requesting), true, cx))
            .child(Self::row(
                tr("System audio"),
                tr("macOS asks the first time you record sound from other apps. If you declined, enable Tmee in Screen & System Audio Recording."),
                Action::Settings(AUDIO_CAPTURE_URL),
                false,
                cx,
            ))
            .when(self.show_screen, |d| {
                d.child(Self::row(
                    tr("Screen recording"),
                    tr("Allow Tmee to record the display or window selected under Video."),
                    Action::Settings(SCREEN_CAPTURE_URL),
                    false,
                    cx,
                ))
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .bg(t.background)
            .text_color(t.foreground)
            .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(tr("Recording permissions")))
            .child(div().id("permission-rows").flex_1().min_h_0().overflow_y_scroll().child(rows))
            .child(
                div().flex().flex_shrink_0().justify_end().child(
                    Button::new("done").outline().small().label(tr("Done")).on_click(|_, window, _| window.remove_window()),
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
    let height = if show_screen { 380.0 } else { 304.0 };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(500.0), px(height)), cx))),
        titlebar: Some(TitlebarOptions { title: Some(tr("Tmee Permissions").into()), ..Default::default() }),
        is_resizable: false,
        is_minimizable: false,
        focus: true,
        ..Default::default()
    };
    cx.activate(true);
    let task = gpui_kit::open_window(options, cx, move |window, cx| {
        sync_theme(window, cx);
        let appearance = window.observe_window_appearance(sync_theme);
        cx.new(|cx| PermissionsView {
            show_screen,
            requesting: false,
            _appearance: appearance,
            _activation: cx.observe_window_activation(window, |_, window, cx| {
                if window.is_window_active() {
                    cx.notify();
                }
            }),
        })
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

#[cfg(test)]
mod tests {
    use super::{Action, MICROPHONE_URL, MicPermission, microphone_action};

    #[test]
    fn first_use_requests_access_and_waits_for_the_system_prompt() {
        assert_eq!(microphone_action(MicPermission::NotDetermined, false), Action::RequestMic);
        assert_eq!(microphone_action(MicPermission::NotDetermined, true), Action::Status("Waiting for macOS…"));
    }

    #[test]
    fn only_denied_microphone_access_links_to_settings() {
        for pending in [true, false] {
            assert_eq!(microphone_action(MicPermission::Denied, pending), Action::Settings(MICROPHONE_URL));
            assert_eq!(microphone_action(MicPermission::Authorized, pending), Action::Status("Allowed"));
            assert_eq!(microphone_action(MicPermission::Restricted, pending), Action::Status("Restricted"));
        }
    }
}
