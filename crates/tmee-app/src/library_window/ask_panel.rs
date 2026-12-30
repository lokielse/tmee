//! Questions about one meeting and their answers, beside its transcript: what was asked, what is
//! being answered, and where the next question is typed. The asking itself is `ask_jobs`'.
//!
//! The same panel, beside a folder's meetings, asks about all of them; there a citation opens the
//! meeting it is in.
//!
//! Answers are drawn like summaries (`cited_text`): only their citations are links.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tmee_ai::{AiError, ProviderConfig};
use tmee_model::AnswerId;
use tmee_store::{Answer, FolderAnswer, Library};

use super::ask_jobs::{self, AskJobs, AskState, Asked, Subject};
use super::cited_text::{Cited, OpenCited, PlayFrom, cited_text};
use super::meeting_jobs::Services;
use super::meeting_view::{ShowSide, Side, side_title};
use super::started_at_label;
use super::summary_panel::{centered, no_transcript, open_settings};
use super::transcript_list::SpeakerColors;
use crate::ai::destination;
use crate::l10n::tr;

/// Offered while nothing was asked yet about a meeting,
const SUGGESTIONS: [&str; 3] = [t!("What were the main points?"), t!("What do I have to do?"), t!("What was left open?")];
/// and about the meetings of a folder.
const FOLDER_SUGGESTIONS: [&str; 3] = [t!("What was decided in these meetings?"), t!("What do I have to do?"), t!("What is still open?")];
/// Scrolled back this close to the end, the end is followed again.
const FOLLOW: Pixels = px(32.0);

/// A stored answer, as the panel shows it.
struct Exchange {
    id: AnswerId,
    question: SharedString,
    /// Markdown.
    body: SharedString,
    /// Who wrote it and when, and how much of a folder it read when that was not all.
    made: SharedString,
    /// By the number in their links.
    citations: Vec<(u32, Cited)>,
}

impl Exchange {
    fn made(provider: &str, model: &str, created_at: i64) -> Vec<String> {
        [provider.to_owned(), model.to_owned(), started_at_label(created_at)].into_iter().filter(|p| !p.is_empty()).collect()
    }
}

impl From<Answer> for Exchange {
    fn from(a: Answer) -> Self {
        Exchange {
            made: Self::made(&a.provider, &a.model, a.created_at).join(" · ").into(),
            citations: a.citations.iter().map(|c| (c.n, c.into())).collect(),
            id: a.id,
            question: a.question.into(),
            body: a.body.into(),
        }
    }
}

impl From<FolderAnswer> for Exchange {
    fn from(a: FolderAnswer) -> Self {
        let mut made = Self::made(&a.provider, &a.model, a.created_at);
        if a.meetings_read < a.meetings_total {
            made.push(match a.meetings_read {
                1 => trf!("read only the newest of {total} meetings", total = a.meetings_total),
                read => trf!("read the {read} newest of {total} meetings", read = read, total = a.meetings_total),
            });
        }
        Exchange {
            made: made.join(" · ").into(),
            citations: a.citations.iter().map(|c| (c.n, c.into())).collect(),
            id: a.id,
            question: a.question.into(),
            body: a.body.into(),
        }
    }
}

pub(super) struct AskPanel {
    about: Subject,
    lib: Library,
    /// Oldest first.
    answers: Vec<Exchange>,
    /// Made when the panel is first drawn: it needs the window.
    input: Option<(Entity<InputState>, Subscription)>,
    scroll: ScrollHandle,
    /// The end stays in view, also when more is written; off while the user has scrolled up to
    /// read.
    following: bool,
    error: Option<String>,
    /// The meeting has a transcript, or one of the folder's meetings has.
    has_transcript: bool,
    /// Still recording or being encoded.
    saving: bool,
    /// The speakers' colors on the page of the meeting that is asked about.
    pub(super) colors: SpeakerColors,
    _jobs: Subscription,
}

impl EventEmitter<PlayFrom> for AskPanel {}
impl EventEmitter<OpenCited> for AskPanel {}
impl EventEmitter<ShowSide> for AskPanel {}

impl AskPanel {
    pub fn new(about: Subject, lib: Library, cx: &mut Context<Self>) -> Self {
        let _jobs = cx.observe_global::<AskJobs>(|p, cx| {
            if ask_jobs::asked(&p.about, cx).is_none() {
                p.load();
            }
            cx.notify();
        });
        AskPanel { about, lib, answers: Vec::new(), input: None, scroll: ScrollHandle::new(), following: true, error: None, has_transcript: false, saving: false, colors: SpeakerColors::default(), _jobs }
    }

    pub(super) fn about(&self) -> &Subject {
        &self.about
    }

    /// The meeting, or the folder, was read again.
    pub fn refresh(&mut self, has_transcript: bool, saving: bool, cx: &mut Context<Self>) {
        self.has_transcript = has_transcript;
        self.saving = saving;
        self.load();
        cx.notify();
    }

    fn load(&mut self) {
        let answers = match &self.about {
            Subject::Meeting(id) => self.lib.answers(id).map(|all| all.into_iter().map(Into::into).collect()),
            Subject::Folder(id) => self.lib.folder_answers(id).map(|all| all.into_iter().map(Into::into).collect()),
        };
        match answers {
            Ok(answers) => {
                self.answers = answers;
                self.error = None;
            }
            Err(e) => self.error = Some(trf!("Couldn't read the answers: {e}", e = e)),
        }
    }

    /// The user scrolled the answers: the end is followed again once they are back at it.
    fn scrolled(&mut self, ev: &ScrollEvent, window: &Window) {
        let moved = ev.delta.pixel_delta(window.line_height()).y;
        self.following = moved <= px(0.0) && self.scroll.offset().y + moved <= FOLLOW - self.scroll.max_offset().y;
    }

    fn provider(cx: &App) -> Option<&ProviderConfig> {
        cx.try_global::<Services>()?.settings.ai.ask_provider()
    }

    /// Why there is nothing to ask about (yet).
    fn blocked(&self, cx: &App) -> Option<&'static str> {
        match &self.about {
            Subject::Meeting(id) => no_transcript(id, self.has_transcript, self.saving, cx),
            Subject::Folder(_) => (!self.has_transcript).then(|| tr("No meeting in this folder has a transcript yet.")),
        }
    }

    fn can_ask(&self, cx: &App) -> bool {
        self.blocked(cx).is_none() && Self::provider(cx).is_some()
    }

    /// Asks, unless there is nothing to ask about or an answer is still being written.
    pub(super) fn ask(&mut self, question: &str, cx: &mut Context<Self>) -> bool {
        let writing = ask_jobs::asked(&self.about, cx).is_some_and(|a| a.is_writing());
        if question.trim().is_empty() || writing || !self.can_ask(cx) {
            return false;
        }
        ask_jobs::start(&self.lib, &self.about, question.trim(), cx);
        self.following = true;
        true
    }

    /// Asks what is typed, and makes room for the next question.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.input.as_ref().map(|(input, _)| input.clone()) else { return };
        let question = input.read(cx).value();
        if self.ask(&question, cx) {
            input.update(cx, |i, cx| i.set_value("", window, cx));
        }
    }

    /// Forgets what was asked here, also what is being answered.
    fn clear(&mut self, cx: &mut Context<Self>) {
        ask_jobs::cancel(&self.about, cx);
        let cleared = match &self.about {
            Subject::Meeting(id) => self.lib.clear_answers(id),
            Subject::Folder(id) => self.lib.clear_folder_answers(id),
        };
        self.error = cleared.err().map(|e| trf!("Couldn't clear the answers: {e}", e = e));
        if self.error.is_none() {
            self.answers.clear();
        }
        cx.notify();
    }

    /// Everything asked and answered, as plain text.
    fn copy(&self, cx: &mut Context<Self>) {
        let text: Vec<String> = self.answers.iter().map(|a| format!("{}\n\n{}", a.question, tmee_core::export::plain_citations(a.body.trim()))).collect();
        cx.write_to_clipboard(ClipboardItem::new_string(text.join("\n\n")));
    }

    fn input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some((input, _)) = &self.input {
            return input.clone();
        }
        let placeholder = match self.about {
            Subject::Meeting(_) => tr("Ask about this meeting"),
            Subject::Folder(_) => tr("Ask about this folder"),
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let entered = cx.subscribe_in(&input, window, |p, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                p.submit(window, cx);
            }
        });
        self.input = Some((input.clone(), entered));
        input
    }

    /// The user asked for the panel: the next thing they do is type, if there is anything to ask.
    pub(super) fn focus_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_ask(cx) {
            self.input(window, cx).focus_handle(cx).focus(window, cx);
        }
    }

    // ---- rendering ----

    fn render_header(&self, asked: Option<&Asked>, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let writing = asked.is_some_and(Asked::is_writing);
        let has_menu = !self.answers.is_empty() || asked.is_some();
        let (has_answers, this) = (!self.answers.is_empty(), cx.weak_entity());
        let title = match self.about {
            Subject::Meeting(_) => side_title(Side::Ask, window, cx.listener(|_, side: &Side, _, cx| cx.emit(ShowSide(*side)))),
            // Nothing else is beside a folder's meetings.
            Subject::Folder(_) => div().text_sm().font_weight(FontWeight::SEMIBOLD).child(tr("Ask")).into_any_element(),
        };
        h_flex()
            .flex_none()
            .h(px(40.0))
            .justify_between()
            .pl_4()
            .pr_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(title)
            .when(writing, |d| {
                d.child(
                    div()
                        .debug_selector(|| "stop-answer".into())
                        .child(Button::new("stop-answer").outline().xsmall().label(tr("Stop")).on_click(cx.listener(|p, _, _, cx| ask_jobs::cancel(&p.about, cx)))),
                )
            })
            .when(!writing && has_menu, |d| {
                d.child(Button::new("ask-menu").ghost().xsmall().icon(IconName::Ellipsis).tooltip(tr("Question actions")).dropdown_menu(move |menu, _, _| {
                    let (copy, clear) = (this.clone(), this.clone());
                    menu.item(PopupMenuItem::new(tr("Copy")).disabled(!has_answers).on_click(move |_, _, cx| {
                        let _ = copy.update(cx, |p, cx| p.copy(cx));
                    }))
                    .item(PopupMenuItem::new(tr("Clear")).on_click(move |_, _, cx| {
                        let _ = clear.update(cx, |p, cx| p.clear(cx));
                    }))
                }))
            })
    }

    /// Nothing was asked yet.
    fn render_start(&self, cx: &mut Context<Self>) -> Div {
        let page = centered().text_color(cx.theme().muted_foreground);
        let Some(provider) = Self::provider(cx) else {
            return page.child(tr("Connect an AI service or an agent on this Mac to ask about meetings.")).child(
                div().debug_selector(|| "set-up-ai-to-ask".into()).child(
                    Button::new("set-up-ai-to-ask").primary().small().label(tr("Set up AI")).on_click(|_, _, cx| open_settings(cx)),
                ),
            );
        };
        let blocked = self.blocked(cx);
        let hint: SharedString = blocked.map_or_else(|| destination(provider).into(), Into::into);
        let (invitation, questions) = match self.about {
            Subject::Meeting(_) => (tr("Ask anything about this meeting."), &SUGGESTIONS),
            Subject::Folder(_) => (tr("Ask anything about the meetings in this folder."), &FOLDER_SUGGESTIONS),
        };
        let suggestions = questions.iter().enumerate().map(|(ix, question)| {
            let question = tr(question);
            div().debug_selector(move || format!("suggestion-{ix}")).child(
                Button::new(("suggestion", ix)).outline().small().label(question).disabled(blocked.is_some()).on_click(cx.listener(|p, _, _, cx| {
                    p.ask(question, cx);
                })),
            )
        });
        page.child(invitation).child(v_flex().gap_1p5().items_center().children(suggestions)).child(div().text_xs().child(hint))
    }

    fn render_question(&self, question: SharedString, cx: &App) -> Div {
        div().px_3().py_1p5().rounded_lg().bg(cx.theme().muted).text_sm().font_weight(FontWeight::MEDIUM).child(question)
    }

    fn render_answer(&self, a: &Exchange, cx: &mut Context<Self>) -> Div {
        let (id, shown, clicked) = (a.id.clone(), cx.weak_entity(), cx.weak_entity());
        let text = cited_text(
            format!("answer-{}", a.id.0).into(),
            a.body.clone(),
            move |n, cx| {
                let panel = shown.upgrade()?;
                let panel = panel.read(cx);
                let (_, cited) = panel.answers.iter().find(|a| a.id == id)?.citations.iter().find(|(number, _)| *number == n)?;
                Some(cited.clone().colored(&panel.colors))
            },
            move |cited, cx| {
                let _ = clicked.update(cx, |_, cx| match &cited.meeting {
                    Some((meeting, _)) => cx.emit(OpenCited { meeting: meeting.clone(), start_ms: cited.start_ms }),
                    None => cx.emit(PlayFrom(cited.start_ms)),
                });
            },
        );
        v_flex()
            .gap_2()
            .child(self.render_question(a.question.clone(), cx))
            .child(div().px_1().child(text))
            .child(div().px_1().text_xs().text_color(cx.theme().muted_foreground).child(a.made.clone()))
    }

    /// The question that has no stored answer (yet).
    fn render_asked(&self, asked: &Asked, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let page = v_flex().gap_2().child(self.render_question(asked.question.clone(), cx));
        match &asked.state {
            AskState::Writing(text) if text.is_empty() => {
                let name = Self::provider(cx).map_or(tr("The model").into(), |p| p.name.clone());
                let reading = match self.about {
                    Subject::Meeting(_) => trf!("{name} is reading the transcript…", name = name),
                    Subject::Folder(_) => trf!("{name} is reading the transcripts…", name = name),
                };
                page.child(h_flex().px_1().gap_2().text_sm().text_color(muted).child(Spinner::new().xsmall()).child(reading))
            }
            // Its citations are still line numbers: nothing to look up or to play.
            AskState::Writing(text) => page.child(div().px_1().child(cited_text("answer-draft".into(), text.clone(), |_, _| None, |_, _| {}).stream_fade(true))),
            AskState::Failed(e) => page.child(self.render_failure(e, cx)),
        }
    }

    fn render_failure(&self, e: &AiError, cx: &mut Context<Self>) -> Div {
        let settings = matches!(e, AiError::Auth(_) | AiError::NotConfigured(_) | AiError::UnknownModel(_));
        v_flex().px_1().gap_2().text_sm().child(div().text_color(cx.theme().danger).child(e.to_string())).child(
            h_flex()
                .gap_2()
                .when(settings, |d| d.child(Button::new("open-settings-to-ask").outline().xsmall().label(tr("Open Settings")).on_click(|_, _, cx| open_settings(cx))))
                .child(
                    div().debug_selector(|| "retry-answer".into()).child(
                        Button::new("retry-answer")
                            .outline()
                            .xsmall()
                            .label(tr("Try again"))
                            .disabled(!self.can_ask(cx))
                            .on_click(cx.listener(|p, _, _, cx| ask_jobs::retry(&p.about, cx))),
                    ),
                ),
        )
    }

    /// Where the next question is typed.
    fn render_composer(&self, input: &Entity<InputState>, writing: bool, cx: &mut Context<Self>) -> Div {
        let can_ask = self.can_ask(cx);
        h_flex()
            .flex_none()
            .gap_2()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(div().flex_1().min_w_0().debug_selector(|| "question".into()).child(Input::new(input).small().disabled(!can_ask)))
            .child(
                div().debug_selector(|| "ask".into()).child(
                    Button::new("ask")
                        .primary()
                        .small()
                        .icon(IconName::ArrowUp)
                        .tooltip(tr("Ask"))
                        .disabled(!can_ask || writing)
                        .on_click(cx.listener(|p, _, window, cx| p.submit(window, cx))),
                ),
            )
    }
}

impl Render for AskPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let asked = ask_jobs::asked(&self.about, cx);
        let input = self.input(window, cx);
        let page = v_flex().size_full().min_w_0().child(self.render_header(asked.as_ref(), window, cx));
        let error = self.error.clone().map(|e| div().flex_none().px_4().py_2().text_sm().text_color(cx.theme().danger).child(e));
        let body = if self.answers.is_empty() && asked.is_none() {
            self.render_start(cx)
        } else {
            let answers: Vec<Div> = self.answers.iter().map(|a| self.render_answer(a, cx)).collect();
            let list = v_flex().gap_5().children(answers).when_some(asked.as_ref(), |d, a| d.child(self.render_asked(a, cx)));
            if self.following {
                // In every frame: text is laid out a frame after it arrived.
                self.scroll.scroll_to_bottom();
            }
            let scrolled = cx.listener(|p, ev: &ScrollEvent, window, _| p.scrolled(ev, window));
            let list = div().id("answers").size_full().overflow_y_scroll().track_scroll(&self.scroll).on_scroll(scrolled).px_3().py_3().child(list);
            div().flex_1().min_h_0().debug_selector(|| "answers".into()).child(list)
        };
        page.children(error).child(body).child(self.render_composer(&input, asked.is_some_and(|a| a.is_writing()), cx))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use gpui_kit::component::Root;
    use gpui_kit::{AppContext as _, Entity, Modifiers, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, point, px, size};
    use tmee_ai::AiError;
    use tmee_ai::fake::FakeModel;
    use tmee_model::{AnswerId, MeetingId, MeetingStatus};
    use tmee_store::{FolderAnswer, Library};

    use super::super::ask_jobs::{self, AskState, Subject};
    use super::{AskPanel, Exchange};
    use super::super::meeting_jobs::Services;
    use super::super::meeting_view::test_support::{Players, add_lines, library, meeting, page, services};
    use super::super::meeting_view::{MeetingView, Side};
    use super::super::summary_jobs::test_support::{answers, wait, with_ai};

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let b = cx.debug_bounds(selector).unwrap_or_else(|| panic!("no {selector}"));
        cx.simulate_click(b.center(), Modifiers::default());
        cx.run_until_parked();
    }

    /// A meeting of three lines (at 0, 2 and 4 s) and its wide page with the questions beside it.
    fn open<'a>(cx: &'a mut TestAppContext, lib: &Library, lines: i64, s: Services, players: &Arc<Players>) -> (MeetingId, Entity<MeetingView>, &'a mut VisualTestContext) {
        let id = meeting(lib, MeetingStatus::Ready);
        if lines > 0 {
            add_lines(lib, &id, lines);
        }
        cx.update(|cx| cx.set_global(s));
        let (view, cx) = page(cx, lib, &id, players);
        cx.simulate_resize(size(px(1080.0), px(680.0)));
        view.update(cx, |v, cx| v.show_side(Side::Ask, cx));
        cx.run_until_parked();
        (id, view, cx)
    }

    /// Types a question and sends it with Return.
    fn type_question(question: &str, cx: &mut VisualTestContext) {
        click("question", cx);
        cx.simulate_input(question);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
    }

    fn answered(lib: &Library, id: &MeetingId) -> Vec<(String, String)> {
        lib.answers(id).unwrap().into_iter().map(|a| (a.question, a.body)).collect()
    }

    fn asked(id: &MeetingId, cx: &mut VisualTestContext) -> Option<ask_jobs::Asked> {
        cx.update(|_, cx| ask_jobs::asked(&Subject::Meeting(id.clone()), cx))
    }

    fn idle(id: &MeetingId, cx: &mut VisualTestContext) -> bool {
        asked(id, cx).is_none()
    }

    #[gpui_kit::test]
    fn a_typed_question_is_answered_and_its_citation_plays(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let players = Arc::<Players>::default();
        let (id, _view, cx) = open(cx, &lib, 3, with_ai(vec![answers("[3] moved to Monday")]), &players);
        assert!(cx.debug_bounds("suggestion-0").is_some() && cx.debug_bounds("answers").is_none());
        type_question("When do we ship?", cx);
        wait(cx, "the answer", |cx| idle(&id, cx));
        assert_eq!(answered(&lib, &id), [("When do we ship?".into(), "[0:04](tmee://cite/3) moved to Monday".into())]);
        assert!(cx.debug_bounds("suggestion-0").is_none(), "the answers take their place");

        // The question went out of the field, so the next one can be typed at once.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(idle(&id, cx));

        // The answer starts with its citation, below the question.
        assert!(!players.is_playing());
        let list = cx.debug_bounds("answers").expect("the answers");
        cx.simulate_click(list.origin + point(px(24.0), px(68.0)), Modifiers::default());
        cx.run_until_parked();
        assert!(players.is_playing());
        assert_eq!(players.position(), 4000);
        assert_eq!(cx.opened_url(), None);
    }

    #[gpui_kit::test]
    fn a_suggestion_is_asked_as_it_is(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, _view, cx) = open(cx, &lib, 3, with_ai(vec![answers("Two things.")]), &Arc::default());
        click("suggestion-1", cx);
        wait(cx, "the answer", |cx| idle(&id, cx));
        assert_eq!(answered(&lib, &id), [("What do I have to do?".into(), "Two things.".into())]);
    }

    #[gpui_kit::test]
    fn a_failure_shows_the_question_with_another_try(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let wrong_key = AiError::Auth("Ollama didn't accept the API key.".into());
        let s = with_ai(vec![Ok(FakeModel::answering(&["half"]).failing(wrong_key.clone())), answers("whole")]);
        let (id, _view, cx) = open(cx, &lib, 3, s, &Arc::default());
        type_question("Why?", cx);
        wait(cx, "the failure", |cx| asked(&id, cx).is_some_and(|a| a.state == AskState::Failed(wrong_key.clone())));
        assert!(answered(&lib, &id).is_empty());
        click("retry-answer", cx);
        wait(cx, "the answer", |cx| idle(&id, cx));
        assert_eq!(answered(&lib, &id), [("Why?".into(), "whole".into())]);
    }

    #[gpui_kit::test]
    fn stop_ends_the_answer_and_keeps_the_earlier_ones(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let s = with_ai(vec![answers("first"), Ok(FakeModel::answering(&["half"]).hanging())]);
        let (id, _view, cx) = open(cx, &lib, 3, s, &Arc::default());
        type_question("One?", cx);
        wait(cx, "the first answer", |cx| idle(&id, cx));
        type_question("Two?", cx);
        wait(cx, "some text", |cx| asked(&id, cx).is_some_and(|a| a.state == AskState::Writing("half".into())));
        // While it is written, Return asks nothing else.
        cx.simulate_input("Three?");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(asked(&id, cx).map(|a| a.question), Some("Two?".into()));
        click("stop-answer", cx);
        assert!(idle(&id, cx));
        assert_eq!(answered(&lib, &id), [("One?".into(), "first".into())]);
    }

    #[gpui_kit::test]
    fn a_long_answer_stays_in_view_until_the_reader_scrolls_up(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        // It arrives in parts, each of them several lines high.
        let part = "A line of the answer.\n\n".repeat(3);
        let parts = vec![part.as_str(); 20];
        let model = FakeModel::answering(&parts).paced(Duration::from_millis(5)).hanging();
        let (id, view, cx) = open(cx, &lib, 3, with_ai(vec![Ok(model)]), &Arc::default());
        type_question("And then?", cx);
        // How far the end is below what is shown, and how far one can scroll.
        let below = |cx: &mut VisualTestContext| {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            view.read_with(cx, |v, cx| v.ask.read_with(cx, |p, _| (p.scroll.max_offset().y + p.scroll.offset().y, p.scroll.max_offset().y)))
        };
        let whole = part.repeat(20);
        wait(cx, "the text", |cx| {
            let (left, height) = below(cx);
            assert_eq!(left, px(0.0), "the end is shown while it is written, {height:?} down");
            asked(&id, cx).is_some_and(|a| a.state == AskState::Writing(whole.clone().into()))
        });
        let (left, height) = below(cx);
        assert!(height > px(500.0), "the answer is longer than the panel: {height:?}");
        assert_eq!(left, px(0.0), "its end is shown");

        let list = cx.debug_bounds("answers").expect("the answers");
        cx.simulate_mouse_move(list.center(), None, Modifiers::default());
        cx.simulate_event(ScrollEvent { position: list.center(), delta: ScrollDelta::Pixels(point(px(0.0), px(200.0))), ..Default::default() });
        cx.run_until_parked();
        assert_eq!(below(cx).0, px(200.0), "left where the reader scrolled to");
        cx.update(|_, cx| ask_jobs::stop_all(cx));
    }

    #[gpui_kit::test]
    fn clearing_forgets_the_questions(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, view, cx) = open(cx, &lib, 3, with_ai(vec![answers("first")]), &Arc::default());
        type_question("One?", cx);
        wait(cx, "the answer", |cx| idle(&id, cx));
        view.update(cx, |v, cx| v.ask.update(cx, |p, cx| p.clear(cx)));
        cx.run_until_parked();
        assert!(answered(&lib, &id).is_empty());
        assert!(cx.debug_bounds("suggestion-0").is_some());
    }

    /// The questions about the Inbox, in a window of their own.
    fn folder_panel<'a>(cx: &'a mut TestAppContext, lib: &Library, s: Services) -> (Entity<AskPanel>, &'a mut VisualTestContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_global(s));
        let mut panel = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let p = cx.new(|cx| {
                let mut p = AskPanel::new(Subject::Folder(lib.inbox()), lib.clone(), cx);
                p.refresh(true, false, cx);
                p
            });
            panel = Some(p.clone());
            Root::new(p, window, cx)
        });
        cx.run_until_parked();
        (panel.unwrap(), cx)
    }

    #[gpui_kit::test]
    fn clearing_forgets_the_questions_about_a_folder_and_not_those_about_its_meetings(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 3);
        let (panel, cx) = folder_panel(cx, &lib, with_ai(vec![answers("first"), answers("second")]));
        let about = Subject::Folder(lib.inbox());
        cx.update(|_, cx| ask_jobs::start(&lib, &Subject::Meeting(id.clone()), "One?", cx));
        wait(cx, "the answer about the meeting", |cx| idle(&id, cx));
        type_question("Two?", cx);
        wait(cx, "the answer about the folder", |cx| cx.update(|_, cx| ask_jobs::asked(&about, cx)).is_none());
        assert_eq!(lib.folder_answers(&lib.inbox()).unwrap().len(), 1);
        assert!(cx.debug_bounds("answers").is_some());

        panel.update(cx, |p, cx| p.clear(cx));
        cx.run_until_parked();
        assert!(lib.folder_answers(&lib.inbox()).unwrap().is_empty());
        assert_eq!(answered(&lib, &id).len(), 1, "the meeting keeps its own");
        assert!(cx.debug_bounds("suggestion-0").is_some());
    }

    #[test]
    fn an_answer_about_a_folder_says_when_it_read_only_some_of_the_meetings() {
        let made = |read, total| {
            let a = FolderAnswer {
                id: AnswerId::new(),
                folder: Default::default(),
                created_at: 0,
                question: "When?".into(),
                provider: "Ollama".into(),
                model: "m1".into(),
                prompt_version: 1,
                body: "On Monday.".into(),
                citations: Vec::new(),
                meetings_read: read,
                meetings_total: total,
            };
            Exchange::from(a).made.to_string()
        };
        assert!(made(5, 5).starts_with("Ollama · m1 · ") && !made(5, 5).contains("newest"), "{}", made(5, 5));
        assert!(made(3, 5).ends_with(" · read the 3 newest of 5 meetings"), "{}", made(3, 5));
        assert!(made(1, 5).ends_with(" · read only the newest of 5 meetings"), "{}", made(1, 5));
    }

    #[gpui_kit::test]
    fn nothing_can_be_asked_without_a_transcript_or_a_provider(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, _view, cx) = open(cx, &lib, 0, with_ai(vec![]), &Arc::default());
        click("suggestion-0", cx);
        type_question("Why?", cx);
        assert!(idle(&id, cx));

        let other = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &other, 1);
        cx.update(|_, cx| cx.set_global(services(&Arc::default())));
        let (view, cx) = page(cx, &lib, &other, &Arc::default());
        cx.simulate_resize(size(px(1080.0), px(680.0)));
        view.update(cx, |v, cx| v.show_side(Side::Ask, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("set-up-ai-to-ask").is_some() && cx.debug_bounds("suggestion-0").is_none());
        type_question("Why?", cx);
        assert!(idle(&other, cx));
    }

    #[gpui_kit::test]
    fn the_side_switches_between_summary_and_questions(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (_, view, cx) = open(cx, &lib, 3, with_ai(vec![]), &Arc::default());
        assert!(cx.debug_bounds("question").is_some() && cx.debug_bounds("summarize").is_none());
        // The switch is in the panel's header: its first half is the summary.
        let switch = cx.debug_bounds("side-switch").expect("the switch");
        cx.simulate_click(point(switch.left() + px(16.0), switch.center().y), Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("question").is_none() && cx.debug_bounds("summarize").is_some());
        assert_eq!(view.read_with(cx, |v, _| v.side()), Side::Summary);
        let switch = cx.debug_bounds("side-switch").expect("the switch");
        cx.simulate_click(point(switch.right() - px(16.0), switch.center().y), Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("question").is_some() && cx.debug_bounds("transcript").is_some());
    }

    #[gpui_kit::test]
    fn a_narrow_page_has_a_tab_for_questions(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (_, _view, cx) = open(cx, &lib, 3, with_ai(vec![]), &Arc::default());
        cx.simulate_resize(size(px(780.0), px(520.0)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("transcript").is_some() && cx.debug_bounds("question").is_none());
        assert!(cx.debug_bounds("side-switch").is_none(), "the tabs above do that");
        let tabs = cx.debug_bounds("page-tabs").unwrap();
        cx.simulate_click(point(tabs.right() - px(20.0), tabs.center().y), Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("question").is_some() && cx.debug_bounds("transcript").is_none());
        cx.simulate_click(tabs.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("summarize").is_some() && cx.debug_bounds("question").is_none());
    }
}
