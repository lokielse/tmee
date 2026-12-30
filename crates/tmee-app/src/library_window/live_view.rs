//! The main window's live view (mode 2): the current recording's header (status, elapsed time,
//! Assistant / Captions / Pause or Resume / Stop) above its whole transcript, which follows the
//! newest line unless the user scrolled up ("Jump to latest" brings it back). The assistant
//! (`assist_panel`) is beside the transcript while it is shown; in a narrow window it takes the
//! transcript's place.

use crossbeam_channel::Sender;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, Theme, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tmee_model::MeetingId;
use tmee_store::Library;

use super::assist_panel::AssistPanel;
use super::meeting_view::is_narrow;
use super::transcript_list::{LineStyle, ListSync, line_body, speaker_rgb, speaker_text_color};
use crate::app_state::{RecorderStatus, format_elapsed};
use crate::l10n::{tr, tr_text};
use crate::menu_action::MenuAction;
use crate::settings_window;
use crate::transcript::{Line, LiveStatus, TranscriptModel, TranslationHint};

/// The recording red (`systemRed`, dark variant), used for the dot in the sidebar and header.
const RECORDING_RED: u32 = 0xFF453A;
/// Width of the time gutter left of each line.
const GUTTER: Pixels = px(62.0);

/// What the main window needs to show the current recording.
#[derive(Clone)]
pub struct LiveHandle {
    /// The meeting being recorded: its row in the library opens the live view, and the window
    /// switches to its page when the recording ends.
    pub meeting: MeetingId,
    /// The live transcript; its owner calls `cx.notify()` on it after each change.
    pub model: Entity<TranscriptModel>,
    /// The buttons send the same actions as the status item menu (Pause, Resume, Stop,
    /// ToggleCaptions).
    pub actions: Sender<MenuAction>,
}

/// "Recording" or "Paused", and the elapsed time.
pub fn status_text(status: RecorderStatus) -> (&'static str, String) {
    match status {
        RecorderStatus::Paused { elapsed } => (tr("Paused"), format_elapsed(elapsed)),
        RecorderStatus::Recording { elapsed } => (tr("Recording"), format_elapsed(elapsed)),
        RecorderStatus::Idle => (tr("Recording"), format_elapsed(Default::default())),
    }
}

/// The 8 px red recording dot with a faint 3 px ring; a muted pause glyph while paused.
pub fn status_glyph(status: RecorderStatus, t: &Theme) -> AnyElement {
    if matches!(status, RecorderStatus::Paused { .. }) {
        return Icon::new(IconName::Pause).xsmall().text_color(t.muted_foreground).into_any_element();
    }
    let red: Hsla = rgb(RECORDING_RED).into();
    div()
        .flex_none()
        .size(px(14.0))
        .rounded_full()
        .bg(red.alpha(0.2))
        .flex()
        .items_center()
        .justify_center()
        .child(div().size(px(8.0)).rounded_full().bg(red))
        .into_any_element()
}

/// The assistant is shown beside live transcripts: as the user left it, for as long as Tmee runs.
#[derive(Default)]
struct AssistShown(bool);

impl Global for AssistShown {}

pub struct LiveView {
    handle: LiveHandle,
    status: RecorderStatus,
    list: ListSync,
    lib: Library,
    /// The assistant, while it is shown.
    assist: Option<Entity<AssistPanel>>,
    _model_sub: Subscription,
}

impl LiveView {
    pub fn new(handle: LiveHandle, status: RecorderStatus, lib: Library, cx: &mut Context<Self>) -> Self {
        let mut list = ListSync::new(ListState::new(0, ListAlignment::Top, px(400.0)));
        list.reset(handle.model.read(cx));
        list.list.set_follow_mode(FollowMode::Tail);
        let shown = cx.try_global::<AssistShown>().is_some_and(|shown| shown.0);
        LiveView {
            _model_sub: cx.observe(&handle.model, |v, _, cx| v.model_changed(cx)),
            assist: shown.then(|| Self::assistant(&handle, &lib, cx)),
            handle,
            status,
            list,
            lib,
        }
    }

    fn assistant(handle: &LiveHandle, lib: &Library, cx: &mut Context<Self>) -> Entity<AssistPanel> {
        cx.new(|cx| AssistPanel::new(handle.meeting.clone(), lib.clone(), &handle.model, cx))
    }

    /// Shows the assistant beside the transcript, or hides it. What its helpers wrote stays.
    pub(super) fn toggle_assistant(&mut self, cx: &mut Context<Self>) {
        self.assist = match self.assist {
            Some(_) => None,
            None => Some(Self::assistant(&self.handle, &self.lib, cx)),
        };
        cx.set_global(AssistShown(self.assist.is_some()));
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn assistant_panel(&self) -> Option<&Entity<AssistPanel>> {
        self.assist.as_ref()
    }

    pub fn handle(&self) -> &LiveHandle {
        &self.handle
    }

    pub fn status(&self) -> RecorderStatus {
        self.status
    }

    /// Takes a new handle for the same recording (e.g. new action sender); the list is kept.
    pub fn set_handle(&mut self, handle: LiveHandle, cx: &mut Context<Self>) {
        if handle.model != self.handle.model {
            self._model_sub = cx.observe(&handle.model, |v, _, cx| v.model_changed(cx));
            self.list.reset(handle.model.read(cx));
            self.list.list.set_follow_mode(FollowMode::Tail);
            // It watches the transcript for its first sentence.
            if self.assist.is_some() {
                self.assist = Some(Self::assistant(&handle, &self.lib, cx));
            }
        }
        self.handle = handle;
        cx.notify();
    }

    /// `true` when what the header shows changed (state or whole seconds).
    pub fn set_status(&mut self, status: RecorderStatus, cx: &mut Context<Self>) -> bool {
        if status_text(status) == status_text(self.status) {
            self.status = status;
            return false;
        }
        self.status = status;
        cx.notify();
        true
    }

    fn model_changed(&mut self, cx: &mut Context<Self>) {
        if self.list.update(self.handle.model.read(cx)) {
            self.list.list.set_follow_mode(FollowMode::Tail);
        }
        cx.notify();
    }

    fn send(&self, action: MenuAction) {
        let _ = self.handle.actions.send(action);
    }

    fn jump_to_latest(&mut self, cx: &mut Context<Self>) {
        self.list.list.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    /// The user scrolled up: the list stays put and offers to jump back. Never when every line
    /// fits, or at the end (`is_scrolled_to_end` is `None` while rows are unmeasured; following
    /// then decides).
    fn scrolled_away(&self) -> bool {
        let list = &self.list.list;
        !list.is_following_tail() && list.max_offset_for_scrollbar().y > px(0.0) && list.is_scrolled_to_end() != Some(true)
    }

    // ---- rendering ----

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme();
        let (label, elapsed) = status_text(self.status);
        let paused = matches!(self.status, RecorderStatus::Paused { .. });
        let captions_open = crate::captions::is_open(cx);
        let assisting = self.assist.is_some();
        h_flex()
            .flex_none()
            .gap(px(10.0))
            .px(px(18.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(t.border)
            .child(status_glyph(self.status, t))
            .child(div().text_size(px(14.0)).font_weight(FontWeight::SEMIBOLD).child(label))
            .child(div().text_sm().text_color(t.muted_foreground).child(elapsed))
            .child(div().flex_1())
            .child(
                div().debug_selector(|| "live-assistant".into()).child(
                    Button::new("live-assistant")
                        .outline()
                        .small()
                        .label(tr("Assistant"))
                        .selected(assisting)
                        .toggled(assisting)
                        .tooltip(tr("Show or hide help with what is being said"))
                        .on_click(cx.listener(|v, _, _, cx| v.toggle_assistant(cx))),
                ),
            )
            .child(
                Button::new("live-captions")
                    .outline()
                    .small()
                    .label(tr("Captions"))
                    .selected(captions_open)
                    .toggled(captions_open)
                    .tooltip(tr("Show or hide the floating captions"))
                    .on_click(cx.listener(|v, _, _, _| v.send(MenuAction::ToggleCaptions))),
            )
            .child(
                Button::new("live-pause")
                    .outline()
                    .small()
                    .label(if paused { tr("Resume") } else { tr("Pause") })
                    .on_click(cx.listener(move |v, _, _, _| v.send(if paused { MenuAction::Resume } else { MenuAction::Pause }))),
            )
            .child(
                Button::new("live-stop")
                    .outline()
                    .small()
                    .label(tr("Stop"))
                    .text_color(t.danger)
                    .on_click(cx.listener(|v, _, _, _| v.send(MenuAction::Stop))),
            )
    }

    /// Shown instead of lines: preparing, listening, failed or not started.
    fn render_status(status: &LiveStatus, t: &Theme) -> Div {
        let row = h_flex().gap_2().text_sm().text_color(t.muted_foreground);
        row.when(*status == LiveStatus::Preparing, |d| d.child(Spinner::new().xsmall())).child(status_copy(status))
    }

    /// Notes under the header once lines exist: live transcript failed, translation hint.
    pub(super) fn render_notes(failed: Option<String>, hint: Option<TranslationHint>, t: &Theme) -> Option<Div> {
        if failed.is_none() && hint.is_none() {
            return None;
        }
        Some(
            v_flex()
                .flex_none()
                .gap_1()
                .px(px(18.0))
                .py_2()
                .border_b_1()
                .border_color(t.border)
                .text_xs()
                .text_color(t.muted_foreground)
                .when_some(failed, |d, f| d.child(f))
                .when_some(hint, |d, h| {
                    d.child(
                        h_flex().gap_2().child(div().min_w_0().child(tr_text(&h.text))).child(
                            Button::new("translation-settings")
                                .link()
                                .xsmall()
                                .label(tr("Open Settings"))
                                .on_click(move |_, _, cx| settings_window::fix_translation(h.by_provider, cx)),
                        ),
                    )
                }),
        )
    }

    /// Every line, virtualized so a two-hour meeting stays cheap.
    fn render_list(&self) -> impl IntoElement + use<> {
        let model = self.handle.model.downgrade();
        list(self.list.list.clone(), move |ix, _, cx| {
            let Some(model) = model.upgrade() else { return div().into_any_element() };
            match model.read(cx).lines().get(ix) {
                Some(l) => line_row(l, speaker_rgb(&l.speaker), cx.theme()).debug_selector(|| format!("live-line-{ix}")).into_any_element(),
                None => div().into_any_element(),
            }
        })
        .size_full()
        .py(px(6.0))
    }

    fn render_pill(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme();
        div().absolute().bottom(px(12.0)).left_0().right_0().flex().justify_center().child(
            div()
                .id("jump-to-latest")
                .flex()
                .items_center()
                .gap_1()
                .px(px(12.0))
                .py(px(5.0))
                .rounded_full()
                .bg(t.primary)
                .text_color(t.primary_foreground)
                .text_xs()
                .shadow_md()
                .cursor_pointer()
                .child(Icon::new(IconName::ArrowDown).xsmall())
                .child(tr("Jump to latest"))
                .on_click(cx.listener(|v, _, _, cx| v.jump_to_latest(cx))),
        )
    }
}

/// Window lines: 15 px primary, 13 px secondary in `muted_foreground`, partials at 60% of that.
fn line_style(t: &Theme) -> LineStyle {
    LineStyle {
        primary_size: px(15.0),
        primary_weight: FontWeight::NORMAL,
        primary_color: t.foreground,
        secondary_size: px(13.0),
        secondary_color: t.muted_foreground,
        partial_color: t.muted_foreground.opacity(0.6),
        dark: t.is_dark(),
    }
}

/// One transcript row: `mm:ss` gutter, then the speaker (12 px semibold, speaker color) above the
/// text. `speaker`: the speaker's color.
pub(super) fn line_row(line: &Line, speaker: u32, t: &Theme) -> Div {
    let style = line_style(t);
    let at = std::time::Duration::from_millis(line.start_ms.max(0) as u64);
    h_flex()
        // As wide as the list: a list gives its rows no width, and a long line would not wrap.
        .w_full()
        .items_start()
        .py(px(7.0))
        .pr(px(18.0))
        .child(
            div()
                .flex_none()
                .w(GUTTER)
                .pr(px(12.0))
                .pt(px(2.0))
                .text_right()
                .text_size(px(11.0))
                .text_color(t.muted_foreground)
                .child(format_elapsed(at)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .mb(px(1.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(speaker_text_color(speaker, style.dark))
                        .child(tr_text(&line.speaker)),
                )
                .child(line_body(line, &style)),
        )
}

fn status_copy(status: &LiveStatus) -> String {
    match status {
        LiveStatus::Idle => tr("Starting live transcript…").into(),
        LiveStatus::Preparing => tr("Downloading speech model…").into(),
        LiveStatus::Listening => tr("Listening…").into(),
        LiveStatus::Failed(reason) => unavailable_copy(reason),
    }
}

fn unavailable_copy(reason: &str) -> String {
    trf!("Live transcript unavailable: {reason}. Recording continues.", reason = tr_text(reason))
}

impl Render for LiveView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scrolled_away = self.scrolled_away();
        if scrolled_away {
            // The list notices that it is back at the end only while laying out this frame.
            cx.on_next_frame(window, |v, _, cx| {
                if !v.scrolled_away() {
                    cx.notify();
                }
            });
        }
        let model = self.handle.model.read(cx);
        let empty = model.lines().is_empty();
        let status = model.status();
        let hint = model.translation_hint();
        let failed = match &status {
            LiveStatus::Failed(reason) if !empty => Some(unavailable_copy(reason)),
            _ => None,
        };
        let notes = Self::render_notes(failed, hint, cx.theme());
        let body = if empty {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .px_8()
                .child(Self::render_status(&status, cx.theme()))
                .into_any_element()
        } else {
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .debug_selector(|| "live-transcript".into())
                .child(self.render_list())
                .when(scrolled_away, |d| d.child(self.render_pill(cx)))
                .into_any_element()
        };
        let page = v_flex().size_full().min_w_0().child(self.render_header(cx)).children(notes);
        let Some(assist) = self.assist.clone() else { return page.child(body).into_any_element() };
        if is_narrow(window) {
            return page.child(div().flex_1().min_h_0().w_full().child(assist)).into_any_element();
        }
        // The header stays above both: its buttons are the recording's.
        let transcript = v_flex().size_full().min_w_0().child(body);
        let beside = h_resizable("live-page")
            .child(resizable_panel().child(transcript))
            .child(resizable_panel().size(px(340.0)).size_range(px(280.0)..px(520.0)).fixed().child(assist));
        page.child(div().flex_1().min_h_0().child(beside)).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::component::Root;
    use gpui_kit::gpui::{AppContext, TestAppContext, px, size};
    use tmee_core::live::LiveEvent;
    use tmee_model::live::{Segment, SegmentId};
    use tmee_model::{AudioPreset, MeetingStatus, TrackKind};

    use super::super::meeting_view::test_support::{library, meeting, services};
    use super::{LiveHandle, LiveStatus, LiveView, RecorderStatus, status_copy, status_text};
    use crate::transcript::TranscriptModel;

    #[gpui_kit::test]
    fn a_long_line_wraps_in_the_window(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_global(services(&Default::default())));
        let id = meeting(&lib, MeetingStatus::Recording);
        let model = cx.new(|_| TranscriptModel::new(AudioPreset::SystemAndMic));
        let handle = LiveHandle { meeting: id.clone(), model: model.clone(), actions: crossbeam_channel::unbounded().0 };
        let (_, cx) = cx.add_window_view(|window, cx| {
            let v = cx.new(|cx| LiveView::new(handle, RecorderStatus::Recording { elapsed: Duration::from_secs(5) }, lib.clone(), cx));
            Root::new(v, window, cx)
        });
        cx.simulate_resize(size(px(700.0), px(500.0)));
        for text in ["Short.", &"We still need a rollback plan before we go live. ".repeat(8)] {
            let line = Segment {
                speaker: None,
                id: SegmentId::new(),
                meeting: id.clone(),
                track: TrackKind::System,
                start_ms: 0,
                end_ms: 1000,
                text: text.to_owned(),
                translation: None,
            };
            cx.update(|_, cx| model.update(cx, |m, cx| {
                m.apply(&LiveEvent::Final(line));
                cx.notify();
            }));
        }
        cx.run_until_parked();
        let (short, long) = (cx.debug_bounds("live-line-0").unwrap(), cx.debug_bounds("live-line-1").unwrap());
        assert_eq!((short.size.width, long.size.width), (px(700.0), px(700.0)));
        assert!(long.size.height > short.size.height * 2.0, "{short:?} {long:?}");
    }

    #[test]
    fn every_status_has_its_own_text() {
        assert_eq!(status_copy(&LiveStatus::Idle), "Starting live transcript…");
        assert_eq!(status_copy(&LiveStatus::Preparing), "Downloading speech model…");
        assert_eq!(status_copy(&LiveStatus::Listening), "Listening…");
        assert_eq!(status_copy(&LiveStatus::Failed("no model".into())), "Live transcript unavailable: no model. Recording continues.");
    }

    #[test]
    fn status_text_shows_state_and_elapsed() {
        assert_eq!(status_text(RecorderStatus::Recording { elapsed: Duration::from_secs(1421) }), ("Recording", "23:41".to_owned()));
        assert_eq!(status_text(RecorderStatus::Paused { elapsed: Duration::from_secs(3725) }), ("Paused", "1:02:05".to_owned()));
    }
}
