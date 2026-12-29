//! Help while a meeting is going on, beside its live transcript: three helpers, each with what it
//! wrote last. The writing itself is `assist_jobs`'.
//!
//! Nothing is written unasked: a helper reads the transcript when its button is clicked, and
//! again when "Update" is. What it wrote is drawn like summaries (`cited_text`), so nothing in it
//! reaches the network.

use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tab::TabBar;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tmee_ai::{AiError, Help, Helper, ProviderConfig};
use tmee_model::MeetingId;
use tmee_store::Library;

use super::assist_jobs::{self, AssistJobs, AssistState};
use super::cited_text::cited_text;
use super::meeting_jobs::Services;
use super::summary_panel::{centered, open_settings};
use crate::ai::destination;
use crate::app_state::format_elapsed;
use crate::l10n::tr;
use crate::transcript::TranscriptModel;

/// What a helper is called, what it is for, and what its button says.
pub(super) fn words(helper: Helper) -> (&'static str, &'static str, &'static str) {
    match helper {
        Helper::CatchUp => (tr("Catch up"), tr("What is being talked about right now, and what led to it."), tr("Catch me up")),
        Helper::Terms => (tr("Terms"), tr("The terms of the last few minutes, and what they mean here."), tr("Explain the terms")),
        Helper::Questions => (tr("Questions"), tr("Questions you could ask now, worded in the language of the meeting."), tr("Suggest questions")),
    }
}

/// Who wrote the help, and how far into the meeting it had read.
pub(super) fn made(help: &Help) -> String {
    let until = trf!("up to {time}", time = format_elapsed(Duration::from_millis(help.until_ms.max(0) as u64)));
    [help.provider.clone(), help.model.clone(), until].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ")
}

/// Something was said and transcribed for good: there is something to help with.
fn heard(model: &TranscriptModel) -> bool {
    model.lines().first().is_some_and(|line| !line.partial)
}

pub(super) struct AssistPanel {
    meeting: MeetingId,
    lib: Library,
    shown: Helper,
    has_lines: bool,
    scroll: ScrollHandle,
    _subs: [Subscription; 2],
}

impl AssistPanel {
    pub fn new(meeting: MeetingId, lib: Library, model: &Entity<TranscriptModel>, cx: &mut Context<Self>) -> Self {
        let jobs = cx.observe_global::<AssistJobs>(|_, cx| cx.notify());
        // The transcript changes with every word; the panel only with its first sentence.
        let lines = cx.observe(model, |p, model, cx| {
            let has_lines = heard(model.read(cx));
            if has_lines != p.has_lines {
                p.has_lines = has_lines;
                cx.notify();
            }
        });
        AssistPanel { meeting, lib, shown: Helper::CatchUp, has_lines: heard(model.read(cx)), scroll: ScrollHandle::new(), _subs: [jobs, lines] }
    }

    fn provider(cx: &App) -> Option<&ProviderConfig> {
        cx.try_global::<Services>()?.settings.ai.assist_provider()
    }

    fn can_start(&self, cx: &App) -> bool {
        self.has_lines && Self::provider(cx).is_some()
    }

    pub(super) fn show(&mut self, helper: Helper, cx: &mut Context<Self>) {
        if helper != self.shown {
            self.shown = helper;
            self.scroll = ScrollHandle::new();
            cx.notify();
        }
    }

    /// Asks the helper that is shown, unless there is nothing to read or it is writing already.
    pub(super) fn start(&mut self, cx: &mut Context<Self>) {
        if self.can_start(cx) {
            assist_jobs::start(&self.lib, &self.meeting, self.shown, cx);
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        assist_jobs::cancel(&self.meeting, self.shown, cx);
    }

    // ---- rendering ----

    fn render_header(&self, state: Option<&AssistState>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tabs = TabBar::new("assist-tabs")
            .segmented()
            .small()
            .selected_index(Helper::ALL.iter().position(|h| *h == self.shown).unwrap_or_default())
            .on_click(cx.listener(|p, ix: &usize, _, cx| p.show(Helper::ALL[*ix], cx)))
            .children(Helper::ALL.map(|h| words(h).0));
        h_flex()
            .flex_none()
            .h(px(40.0))
            .justify_between()
            .gap_2()
            .pl_4()
            .pr_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().debug_selector(|| "assist-tabs".into()).child(tabs))
            .when(matches!(state, Some(AssistState::Writing(_))), |d| {
                d.child(div().debug_selector(|| "assist-stop".into()).child(Button::new("assist-stop").outline().xsmall().label(tr("Stop")).on_click(cx.listener(|p, _, _, cx| p.stop(cx)))))
            })
            .when(matches!(state, Some(AssistState::Done(_))), |d| {
                d.child(
                    div().debug_selector(|| "assist-update".into()).child(
                        Button::new("assist-update")
                            .outline()
                            .xsmall()
                            .label(tr("Update"))
                            .tooltip(tr("Read the transcript again, up to now"))
                            .disabled(!self.can_start(cx))
                            .on_click(cx.listener(|p, _, _, cx| p.start(cx))),
                    ),
                )
            })
    }

    /// The helper was not asked yet.
    fn render_start(&self, cx: &mut Context<Self>) -> Div {
        let page = centered().text_color(cx.theme().muted_foreground);
        let Some(provider) = Self::provider(cx) else {
            return page.child(tr("Connect an AI service or an agent on this Mac to get help during meetings.")).child(
                div().debug_selector(|| "set-up-ai-to-assist".into()).child(
                    Button::new("set-up-ai-to-assist").primary().small().label(tr("Set up AI")).on_click(|_, _, cx| open_settings(cx)),
                ),
            );
        };
        let (_, purpose, button) = words(self.shown);
        let hint: SharedString = if self.has_lines { destination(provider).into() } else { tr("Nothing was said yet.").into() };
        page.child(purpose)
            .child(
                div().debug_selector(|| "assist-start".into()).child(
                    Button::new("assist-start").primary().small().label(button).disabled(!self.has_lines).on_click(cx.listener(|p, _, _, cx| p.start(cx))),
                ),
            )
            .child(div().text_xs().child(hint))
    }

    fn render_failure(&self, e: &AiError, cx: &mut Context<Self>) -> Div {
        let settings = matches!(e, AiError::Auth(_) | AiError::NotConfigured(_) | AiError::UnknownModel(_));
        v_flex().flex_none().px_4().py_3().gap_2().text_sm().child(div().text_color(cx.theme().danger).child(e.to_string())).child(
            h_flex()
                .gap_2()
                .when(settings, |d| {
                    let open = Button::new("open-settings-to-assist").outline().xsmall().label(tr("Open Settings")).on_click(|_, _, cx| open_settings(cx));
                    d.child(div().debug_selector(|| "open-settings-to-assist".into()).child(open))
                })
                .child(
                    div().debug_selector(|| "assist-retry".into()).child(
                        Button::new("assist-retry").outline().xsmall().label(tr("Try again")).disabled(!self.can_start(cx)).on_click(cx.listener(|p, _, _, cx| p.start(cx))),
                    ),
                ),
        )
    }

    /// What the helper wrote, or is writing.
    fn render_text(&self, text: SharedString, writing: bool) -> Div {
        // Each helper's text keeps its own place and selection.
        let id = format!("assist-text-{}", Helper::ALL.iter().position(|h| *h == self.shown).unwrap_or_default());
        let text = cited_text(id.into(), text, |_, _| None, |_, _| {}).stream_fade(writing);
        div().flex_1().min_h_0().debug_selector(|| "assist-text".into()).child(div().id("assist-scroll").size_full().overflow_y_scroll().track_scroll(&self.scroll).px_4().py_3().child(text))
    }
}

impl Render for AssistPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = assist_jobs::state(&self.meeting, self.shown, cx);
        let (border, muted) = (cx.theme().border, cx.theme().muted_foreground);
        let page = v_flex().size_full().min_w_0().child(self.render_header(state.as_ref(), cx));
        let footer = |made: String| div().flex_none().px_4().py_2().border_t_1().border_color(border).text_xs().text_color(muted).child(made);
        match state {
            None => page.child(self.render_start(cx)),
            Some(AssistState::Writing(text)) if text.is_empty() => {
                let name = Self::provider(cx).map_or(tr("The model").into(), |p| p.name.clone());
                let reading = trf!("{name} is reading the transcript…", name = name);
                page.child(centered().text_color(muted).child(h_flex().debug_selector(|| "assist-reading".into()).gap_2().child(Spinner::new().xsmall()).child(reading)))
            }
            Some(AssistState::Writing(text)) => page.child(self.render_text(text, true)),
            Some(AssistState::Done(help)) => page.child(self.render_text(help.body.clone().into(), false)).child(footer(made(&help))),
            Some(AssistState::Failed(e)) => {
                let page = page.child(self.render_failure(&e, cx));
                // An update that failed does not take away what was written before.
                match assist_jobs::earlier(&self.meeting, self.shown, cx) {
                    Some(help) => page.child(div().flex_none().border_t_1().border_color(border)).child(self.render_text(help.body.clone().into(), false)).child(footer(made(&help))),
                    None => page,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::component::Root;
    use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext, px, size};
    use tmee_ai::fake::FakeModel;
    use tmee_ai::{AiError, Help, Helper};
    use tmee_core::live::LiveEvent;
    use tmee_model::{AudioPreset, MeetingId, MeetingStatus};
    use tmee_store::Library;

    use super::super::assist_jobs::{self, AssistState};
    use super::super::live_view::{LiveHandle, LiveView};
    use super::super::meeting_jobs::Services;
    use super::super::meeting_view::test_support::{Engines, add_lines, library, meeting, services};
    use super::super::summary_jobs::test_support::{answers, wait, with_ai};
    use super::{AssistPanel, made, words};
    use crate::app_state::RecorderStatus;
    use crate::transcript::TranscriptModel;

    /// The live view of a meeting that is being recorded, `lines` sentences into it, in a window
    /// wide enough for the assistant beside the transcript.
    fn live<'a>(cx: &'a mut TestAppContext, lib: &Library, lines: i64, s: Services) -> (MeetingId, Entity<LiveView>, Entity<TranscriptModel>, &'a mut VisualTestContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_global(s));
        let id = meeting(lib, MeetingStatus::Recording);
        add_lines(lib, &id, lines);
        let model = cx.new(|_| TranscriptModel::from_segments(&lib.segments(&id).unwrap(), AudioPreset::SystemAndMic));
        let handle = LiveHandle { meeting: id.clone(), model: model.clone(), actions: crossbeam_channel::unbounded().0 };
        let mut view = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let v = cx.new(|cx| LiveView::new(handle, RecorderStatus::Recording { elapsed: Duration::from_secs(5) }, lib.clone(), cx));
            view = Some(v.clone());
            Root::new(v, window, cx)
        });
        cx.simulate_resize(size(px(1080.0), px(680.0)));
        cx.run_until_parked();
        (id, view.unwrap(), model, cx)
    }

    fn click(cx: &mut VisualTestContext, what: &'static str) {
        let at = cx.debug_bounds(what).unwrap_or_else(|| panic!("{what} is not shown"));
        cx.simulate_click(at.center(), Default::default());
        cx.run_until_parked();
    }

    fn panel(view: &Entity<LiveView>, cx: &mut VisualTestContext) -> Entity<AssistPanel> {
        cx.update(|_, cx| view.read(cx).assistant_panel().cloned()).expect("the assistant")
    }

    fn state_of(id: &MeetingId, helper: Helper, cx: &mut VisualTestContext) -> Option<AssistState> {
        cx.update(|_, cx| assist_jobs::state(id, helper, cx))
    }

    fn written(id: &MeetingId, helper: Helper, cx: &mut VisualTestContext) -> Option<String> {
        match state_of(id, helper, cx) {
            Some(AssistState::Done(help)) => Some(help.body),
            _ => None,
        }
    }

    #[test]
    fn help_says_who_wrote_it_and_how_far_it_read() {
        let mut help = Help { body: "x".into(), provider: "Ollama".into(), model: "llama".into(), until_ms: 754_900 };
        assert_eq!(made(&help), "Ollama · llama · up to 12:34");
        help.model = String::new();
        help.until_ms = 3_725_000;
        assert_eq!(made(&help), "Ollama · up to 1:02:05");
    }

    #[test]
    fn each_helper_has_its_own_words() {
        let all: Vec<_> = Helper::ALL.into_iter().map(words).collect();
        assert_eq!(all.iter().map(|w| w.0).collect::<Vec<_>>(), ["Catch up", "Terms", "Questions"]);
        assert_eq!(all.iter().map(|w| w.2).collect::<Vec<_>>(), ["Catch me up", "Explain the terms", "Suggest questions"]);
        assert!(all[0].1.contains("right now") && all[1].1.contains("terms") && all[2].1.contains("ask"));
    }

    #[gpui_kit::test]
    fn the_assistant_is_beside_the_transcript_until_it_is_hidden(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (_, view, _, cx) = live(cx, &lib, 2, with_ai(Vec::new()));
        assert!(cx.debug_bounds("assist-tabs").is_none() && cx.debug_bounds("live-transcript").is_some());
        click(cx, "live-assistant");
        let (tabs, transcript) = (cx.debug_bounds("assist-tabs").expect("the assistant"), cx.debug_bounds("live-transcript").expect("the transcript"));
        assert!(transcript.right() <= tabs.left(), "the transcript is left of it");
        assert!(cx.debug_bounds("assist-start").is_some());

        // In a narrow window there is room for one of them.
        cx.simulate_resize(size(px(780.0), px(520.0)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("assist-tabs").is_some() && cx.debug_bounds("live-transcript").is_none());
        click(cx, "live-assistant");
        assert!(cx.debug_bounds("assist-tabs").is_none() && cx.debug_bounds("live-transcript").is_some());
        cx.update(|_, cx| assert!(view.read(cx).assistant_panel().is_none()));
    }

    #[gpui_kit::test]
    fn the_assistant_stays_as_it_was_left_for_the_next_recording(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (_, _, _, cx) = live(cx, &lib, 1, with_ai(Vec::new()));
        click(cx, "live-assistant");
        // The next recording's view, as the window makes it.
        let next = meeting(&lib, MeetingStatus::Recording);
        let shown = cx.update(|_, cx| {
            let model = cx.new(|_| TranscriptModel::new(AudioPreset::SystemAndMic));
            let handle = LiveHandle { meeting: next.clone(), model, actions: crossbeam_channel::unbounded().0 };
            let view = cx.new(|cx| LiveView::new(handle, RecorderStatus::Recording { elapsed: Duration::ZERO }, lib.clone(), cx));
            view.read(cx).assistant_panel().map(|p| p.read(cx).meeting.clone())
        });
        assert_eq!(shown, Some(next));
        click(cx, "live-assistant");
        let hidden = cx.update(|_, cx| {
            let model = cx.new(|_| TranscriptModel::new(AudioPreset::SystemAndMic));
            let handle = LiveHandle { meeting: MeetingId::new(), model, actions: crossbeam_channel::unbounded().0 };
            let view = cx.new(|cx| LiveView::new(handle, RecorderStatus::Recording { elapsed: Duration::ZERO }, lib.clone(), cx));
            view.read(cx).assistant_panel().is_none()
        });
        assert!(hidden);
    }

    #[gpui_kit::test]
    fn a_helper_writes_when_its_button_is_clicked_and_again_on_update(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, _, _, cx) = live(cx, &lib, 2, with_ai(vec![answers("They talk about the release."), answers("Now about the budget.")]));
        click(cx, "live-assistant");
        assert!(cx.debug_bounds("assist-update").is_none() && cx.debug_bounds("assist-text").is_none());
        click(cx, "assist-start");
        wait(cx, "the help", |cx| written(&id, Helper::CatchUp, cx).is_some());
        assert_eq!(written(&id, Helper::CatchUp, cx).as_deref(), Some("They talk about the release."));
        assert!(cx.debug_bounds("assist-text").is_some() && cx.debug_bounds("assist-stop").is_none());
        click(cx, "assist-update");
        wait(cx, "the next help", |cx| written(&id, Helper::CatchUp, cx).as_deref() == Some("Now about the budget."));
    }

    #[gpui_kit::test]
    fn each_helper_has_its_own_page(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, view, _, cx) = live(cx, &lib, 2, with_ai(vec![answers("**SLA**: what is promised.")]));
        click(cx, "live-assistant");
        let panel = panel(&view, cx);
        panel.update(cx, |p, cx| p.show(Helper::Terms, cx));
        cx.run_until_parked();
        click(cx, "assist-start");
        wait(cx, "the terms", |cx| written(&id, Helper::Terms, cx).is_some());
        assert_eq!(state_of(&id, Helper::CatchUp, cx), None);
        assert!(cx.debug_bounds("assist-text").is_some());
        // The other helpers were not asked: their pages still offer to.
        panel.update(cx, |p, cx| p.show(Helper::Questions, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("assist-text").is_none() && cx.debug_bounds("assist-start").is_some());
        panel.update(cx, |p, cx| p.show(Helper::Terms, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("assist-text").is_some() && cx.debug_bounds("assist-start").is_none());
        // Hidden and shown again, what was written is still there.
        click(cx, "live-assistant");
        click(cx, "live-assistant");
        assert_eq!(written(&id, Helper::Terms, cx).as_deref(), Some("**SLA**: what is promised."));
    }

    #[gpui_kit::test]
    fn before_anything_was_said_there_is_nothing_to_help_with(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, view, model, cx) = live(cx, &lib, 0, with_ai(vec![answers("They said hello.")]));
        click(cx, "live-assistant");
        click(cx, "assist-start");
        assert_eq!(state_of(&id, Helper::CatchUp, cx), None, "the button does nothing yet");
        // Nor does anything else that asks the panel.
        panel(&view, cx).update(cx, |p, cx| p.start(cx));
        assert_eq!(state_of(&id, Helper::CatchUp, cx), None);
        // Words that may still change are not a sentence yet.
        model.update(cx, |m, cx| {
            m.apply(&LiveEvent::Partial { track: tmee_model::TrackKind::System, text: "Hel".into(), start_ms: 0 });
            cx.notify();
        });
        cx.run_until_parked();
        click(cx, "assist-start");
        assert_eq!(state_of(&id, Helper::CatchUp, cx), None);
        // The first sentence, as the recorder stores it and tells the transcript.
        add_lines(&lib, &id, 1);
        let said = lib.segments(&id).unwrap().remove(0);
        model.update(cx, |m, cx| {
            m.apply(&LiveEvent::Final(said));
            cx.notify();
        });
        cx.run_until_parked();
        click(cx, "assist-start");
        wait(cx, "the help", |cx| written(&id, Helper::CatchUp, cx).is_some());
    }

    #[gpui_kit::test]
    fn without_a_provider_the_assistant_leads_to_settings(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, view, _, cx) = live(cx, &lib, 2, services(&std::sync::Arc::<Engines>::default()));
        click(cx, "live-assistant");
        assert!(cx.debug_bounds("set-up-ai-to-assist").is_some() && cx.debug_bounds("assist-start").is_none());
        let panel = panel(&view, cx);
        panel.update(cx, |p, cx| p.start(cx));
        assert_eq!(state_of(&id, Helper::CatchUp, cx), None);
    }

    #[gpui_kit::test]
    fn an_update_that_fails_leaves_the_earlier_help_to_read(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let refused = AiError::Auth("The key was refused.".into());
        let (id, _, _, cx) = live(cx, &lib, 2, with_ai(vec![answers("They talk about the release."), Err(refused.clone())]));
        click(cx, "live-assistant");
        click(cx, "assist-start");
        wait(cx, "the help", |cx| written(&id, Helper::CatchUp, cx).is_some());
        click(cx, "assist-update");
        wait(cx, "the failure", |cx| state_of(&id, Helper::CatchUp, cx) == Some(AssistState::Failed(refused.clone())));
        let (retry, text) = (cx.debug_bounds("assist-retry").expect("to try again"), cx.debug_bounds("assist-text").expect("the earlier help"));
        assert!(retry.bottom() <= text.top(), "the failure is said above it");
        assert!(cx.debug_bounds("open-settings-to-assist").is_some(), "a key is changed in Settings");
    }

    #[gpui_kit::test]
    fn a_helper_that_reads_says_so_until_it_writes(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, _, _, cx) = live(cx, &lib, 2, with_ai(vec![Ok(FakeModel::answering(&[]).hanging())]));
        click(cx, "live-assistant");
        assert!(cx.debug_bounds("assist-reading").is_none());
        click(cx, "assist-start");
        assert_eq!(state_of(&id, Helper::CatchUp, cx), Some(AssistState::Writing("".into())));
        assert!(cx.debug_bounds("assist-reading").is_some() && cx.debug_bounds("assist-text").is_none());
        click(cx, "assist-stop");
        assert!(cx.debug_bounds("assist-reading").is_none() && cx.debug_bounds("assist-start").is_some());
    }

    #[gpui_kit::test]
    fn the_assistant_goes_with_the_view_to_another_transcript(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (first, view, _, cx) = live(cx, &lib, 0, with_ai(vec![answers("They said hello.")]));
        click(cx, "live-assistant");
        let next = meeting(&lib, MeetingStatus::Recording);
        add_lines(&lib, &next, 1);
        let model = cx.new(|_| TranscriptModel::from_segments(&lib.segments(&next).unwrap(), AudioPreset::SystemAndMic));
        let handle = LiveHandle { meeting: next.clone(), model, actions: crossbeam_channel::unbounded().0 };
        view.update(cx, |v, cx| v.set_handle(handle, cx));
        cx.run_until_parked();
        // Something was said there, and that is what the helper reads.
        click(cx, "assist-start");
        wait(cx, "the help", |cx| written(&next, Helper::CatchUp, cx).is_some());
        assert_eq!(state_of(&first, Helper::CatchUp, cx), None);
    }

    #[gpui_kit::test]
    fn a_helper_that_failed_can_be_asked_again_and_one_that_writes_can_be_stopped(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let down = AiError::Network("Down.".into());
        let (id, _, _, cx) = live(cx, &lib, 2, with_ai(vec![Err(down.clone()), Ok(FakeModel::answering(&["half"]).hanging()), answers("whole")]));
        click(cx, "live-assistant");
        click(cx, "assist-start");
        wait(cx, "the failure", |cx| state_of(&id, Helper::CatchUp, cx) == Some(AssistState::Failed(down.clone())));
        assert!(cx.debug_bounds("assist-text").is_none(), "nothing was written before");
        assert!(cx.debug_bounds("open-settings-to-assist").is_none(), "nothing in Settings brings the network back");
        click(cx, "assist-retry");
        wait(cx, "some text", |cx| state_of(&id, Helper::CatchUp, cx) == Some(AssistState::Writing("half".into())));
        assert!(cx.debug_bounds("assist-text").is_some(), "what is being written is shown");
        assert!(cx.debug_bounds("assist-start").is_none() && cx.debug_bounds("assist-update").is_none());
        click(cx, "assist-stop");
        assert_eq!(state_of(&id, Helper::CatchUp, cx), None);
        click(cx, "assist-start");
        wait(cx, "the help", |cx| written(&id, Helper::CatchUp, cx).as_deref() == Some("whole"));
    }
}
