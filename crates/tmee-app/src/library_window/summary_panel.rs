//! The summary of one meeting, beside its transcript: what is stored, what is being written, and
//! what is needed to write one. The writing itself is `summary_jobs`'.
//!
//! A summary is text from a model that read what strangers said, so nothing in it reaches the
//! network: only citations are links, and images are not loaded.

use std::collections::HashSet;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::{TextView, TextViewStyle};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tmee_ai::{AiError, ProviderConfig, built_in_template};
use tmee_model::live::Segment;
use tmee_model::{MeetingId, TemplateId};
use tmee_store::{Citation, Library, Summary, Template};

use super::meeting_jobs::{Services, Work, is_finishing, running};
use super::started_at_label;
use super::summary_jobs::{self, SummaryJobs, SummaryState};
use super::transcript_list::speaker_text_color;
use crate::ai::destination;
use crate::settings_window::{self, Tab};

/// A citation was clicked: play from here, in media milliseconds.
pub(super) struct PlayFrom(pub i64);

pub(super) struct SummaryPanel {
    id: MeetingId,
    lib: Library,
    /// One per template, newest first.
    summaries: Vec<Summary>,
    /// The template whose summary is shown; `None`: the newest one.
    shown: Option<String>,
    /// The built-in one first.
    templates: Vec<Template>,
    error: Option<String>,
    has_transcript: bool,
    /// Still recording or being encoded.
    saving: bool,
    /// (start, text) of the transcript's sentences.
    sentences: HashSet<(i64, String)>,
    _jobs: Subscription,
}

impl EventEmitter<PlayFrom> for SummaryPanel {}

impl SummaryPanel {
    pub fn new(id: MeetingId, lib: Library, cx: &mut Context<Self>) -> Self {
        let _jobs = cx.observe_global::<SummaryJobs>(|p, cx| {
            if summary_jobs::state(&p.id, cx).is_none() {
                p.load();
            }
            cx.notify();
        });
        SummaryPanel {
            id,
            lib,
            summaries: Vec::new(),
            shown: None,
            templates: Vec::new(),
            error: None,
            has_transcript: false,
            saving: false,
            sentences: HashSet::new(),
            _jobs,
        }
    }

    /// The meeting was read again.
    pub fn refresh(&mut self, segments: &[Segment], saving: bool, cx: &mut Context<Self>) {
        self.has_transcript = !segments.is_empty();
        self.saving = saving;
        self.sentences = segments.iter().map(|s| (s.start_ms, s.text.clone())).collect();
        self.load();
        cx.notify();
    }

    fn load(&mut self) {
        let newest = self.summaries.first().map(|s| s.id.clone());
        let read = self.lib.summaries(&self.id).and_then(|s| Ok((s, self.lib.templates()?)));
        match read {
            Ok((summaries, templates)) => {
                if summaries.first().map(|s| &s.id) != newest.as_ref() {
                    self.shown = None;
                }
                self.summaries = summaries;
                self.templates = std::iter::once(built_in_template()).chain(templates).collect();
                self.error = None;
            }
            Err(e) => self.error = Some(format!("Couldn't read the summary: {e}")),
        }
    }

    /// The one that is shown.
    pub fn summary(&self) -> Option<&Summary> {
        let shown = self.shown.as_ref().and_then(|t| self.summaries.iter().find(|s| s.template_id == *t));
        shown.or(self.summaries.first())
    }

    /// It cites a sentence the transcript no longer has.
    fn is_outdated(&self, s: &Summary) -> bool {
        self.has_transcript && s.citations.iter().any(|c| !self.sentences.contains(&(c.start_ms, c.text.clone())))
    }

    fn provider(cx: &App) -> Option<&ProviderConfig> {
        cx.try_global::<Services>()?.settings.ai.summary_provider()
    }

    /// Why there is nothing to summarize (yet).
    fn blocked(&self, cx: &App) -> Option<&'static str> {
        let transcribing = matches!(running(&self.id, cx), Some(Work::Preparing | Work::Transcribing));
        if transcribing || self.saving || is_finishing(&self.id, cx) {
            Some("Waiting for the transcript…")
        } else if !self.has_transcript {
            Some("Transcribe this recording first.")
        } else {
            None
        }
    }

    fn can_start(&self, cx: &App) -> bool {
        self.blocked(cx).is_none() && Self::provider(cx).is_some()
    }

    pub(super) fn start(&mut self, template: Option<TemplateId>, cx: &mut Context<Self>) {
        if self.can_start(cx) {
            summary_jobs::start(&self.lib, &self.id, template, cx);
        }
    }

    fn follow_link(&self, url: &str, cx: &mut Context<Self>) {
        if let Some(c) = self.summary().and_then(|s| citation(s, url)) {
            cx.emit(PlayFrom(c.start_ms));
        }
    }

    // ---- rendering ----

    fn render_header(&self, state: Option<&SummaryState>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let writing = matches!(state, Some(SummaryState::Waiting | SummaryState::Writing(_)));
        let this = cx.weak_entity();
        let has_menu = !self.summaries.is_empty() || self.can_start(cx);
        h_flex()
            .flex_none()
            .h(px(40.0))
            .justify_between()
            .pl_4()
            .pr_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Summary"))
            .when(writing, |d| {
                d.child(
                    div().debug_selector(|| "stop-summary".into()).child(
                        Button::new("stop-summary").outline().xsmall().label("Stop").on_click(cx.listener(|p, _, _, cx| summary_jobs::cancel(&p.id, cx))),
                    ),
                )
            })
            .when(!writing && has_menu, |d| {
                d.child(Button::new("summary-menu").ghost().xsmall().icon(IconName::Ellipsis).tooltip("Summary actions").dropdown_menu(
                    move |menu, _, cx| match this.upgrade() {
                        Some(p) => p.read(cx).menu(menu, &this, cx),
                        None => menu,
                    },
                ))
            })
    }

    fn menu(&self, menu: PopupMenu, this: &WeakEntity<Self>, cx: &App) -> PopupMenu {
        let item = |label: SharedString, f: Box<dyn Fn(&mut Self, &mut Context<Self>)>| {
            let this = this.clone();
            PopupMenuItem::new(label).on_click(move |_, _, cx| {
                let _ = this.update(cx, |p, cx| f(p, cx));
            })
        };
        let (can_start, shown) = (self.can_start(cx), self.summary());
        let mut menu = menu;
        if let Some(s) = shown {
            let template = TemplateId(s.template_id.clone());
            let label = Self::provider(cx).map_or("Summarize again".into(), |p| format!("Summarize again with {}", p.name));
            menu = menu
                .item(item(label.into(), Box::new(move |p, cx| p.start(Some(template.clone()), cx))).disabled(!can_start))
                .item(item("Copy".into(), Box::new(|p, cx| {
                    if let Some(s) = p.summary() {
                        cx.write_to_clipboard(ClipboardItem::new_string(tmee_core::export::plain_citations(&s.body)));
                    }
                })))
                .separator();
        }
        for t in &self.templates {
            let id = t.id.clone();
            menu = menu.item(if self.summaries.iter().any(|s| s.template_id == id.0) {
                let checked = shown.is_some_and(|s| s.template_id == id.0);
                item(t.name.clone().into(), Box::new(move |p, cx| {
                    p.shown = Some(id.0.clone());
                    cx.notify();
                }))
                .checked(checked)
            } else {
                item(format!("Summarize as “{}”", t.name).into(), Box::new(move |p, cx| p.start(Some(id.clone()), cx))).disabled(!can_start)
            });
        }
        menu
    }

    /// Nothing is written yet, and nothing is being written.
    fn render_start(&self, cx: &mut Context<Self>) -> Div {
        let t = cx.theme();
        let page = centered().text_color(t.muted_foreground);
        let Some(provider) = Self::provider(cx) else {
            return page.child("Connect an AI service or an agent on this Mac to summarize meetings.").child(
                div().debug_selector(|| "set-up-ai".into()).child(
                    Button::new("set-up-ai").primary().small().label("Set up AI").on_click(|_, _, cx| open_settings(cx)),
                ),
            );
        };
        let blocked = self.blocked(cx);
        let hint: SharedString = blocked.map_or_else(|| destination(provider).into(), Into::into);
        page.child(
            div().debug_selector(|| "summarize".into()).child(
                Button::new("summarize")
                    .primary()
                    .small()
                    .label("Summarize")
                    .disabled(blocked.is_some())
                    .on_click(cx.listener(|p, _, _, cx| p.start(None, cx))),
            ),
        )
        .child(div().text_xs().child(hint))
    }

    fn render_failure(&self, e: &AiError, cx: &mut Context<Self>) -> Div {
        let settings = matches!(e, AiError::Auth(_) | AiError::NotConfigured(_) | AiError::UnknownModel(_));
        v_flex()
            .gap_2()
            .text_sm()
            .child(div().text_color(cx.theme().danger).child(e.to_string()))
            .child(
                h_flex()
                    .gap_2()
                    .when(settings, |d| {
                        d.child(Button::new("open-settings").outline().xsmall().label("Open Settings").on_click(|_, _, cx| open_settings(cx)))
                    })
                    .child(
                        div().debug_selector(|| "retry-summary".into()).child(
                            Button::new("retry-summary")
                                .outline()
                                .xsmall()
                                .label("Try again")
                                .disabled(self.blocked(cx).is_some())
                                .on_click(cx.listener(|p, _, _, cx| summary_jobs::retry(&p.id, cx))),
                        ),
                    ),
            )
    }

    fn render_text(&self, id: SharedString, text: SharedString, cx: &mut Context<Self>) -> TextView {
        let (click, hover) = (cx.weak_entity(), cx.weak_entity());
        TextView::markdown(id, text)
            .style(TextViewStyle::default().paragraph_gap(rems(0.5)).heading_font_size(|_, _| px(13.0)))
            .selectable(true)
            .text_sm()
            .link(|link, _| link.url.starts_with(CITE).then(|| link.clone()))
            .image_source(|_| ImageSource::Resource(Resource::Embedded(SharedString::default())))
            .on_link_click(move |url, _, _, cx| {
                let _ = click.update(cx, |p, cx| p.follow_link(url, cx));
            })
            .link_tooltip(move |url, window, cx| {
                let cited = hover.upgrade().and_then(|p| p.read(cx).summary().and_then(|s| citation(s, url).cloned()));
                Tooltip::element(move |_, cx| quote(cited.as_ref(), cx)).build(window, cx)
            })
    }
}

/// The destination of citation links, before the citation's number.
const CITE: &str = "tmee://cite/";

fn citation<'a>(s: &'a Summary, url: &str) -> Option<&'a Citation> {
    let n: u32 = url.strip_prefix(CITE)?.parse().ok()?;
    s.citations.iter().find(|c| c.n == n)
}

/// Who said what a citation points to.
fn quote(c: Option<&Citation>, cx: &App) -> Div {
    let dark = cx.theme().mode.is_dark();
    v_flex().max_w(px(280.0)).py_1().gap_0p5().text_xs().when_some(c, |d, c| {
        d.child(div().font_weight(FontWeight::SEMIBOLD).text_color(speaker_text_color(&c.speaker, dark)).child(c.speaker.clone()))
            .child(c.text.clone())
    })
}

fn open_settings(cx: &mut App) {
    // The click arrives inside this window's own update.
    cx.defer(|cx| settings_window::open(Tab::Ai, cx));
}

fn centered() -> Div {
    v_flex().flex_1().items_center().justify_center().gap_3().px_8().pb_8().text_sm().text_center()
}

impl Render for SummaryPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = summary_jobs::state(&self.id, cx);
        let (border, muted) = (cx.theme().border, cx.theme().muted_foreground);
        let footer = |text: SharedString| div().flex_none().px_4().py_2().border_t_1().border_color(border).text_xs().text_color(muted).child(text);
        let scroll = |id: &'static str| div().id(id).flex_1().min_h_0().overflow_y_scroll().px_4().py_3();
        let waiting = |label: SharedString| centered().text_color(muted).child(h_flex().gap_2().child(Spinner::new().xsmall()).child(label));
        let page = v_flex().size_full().min_w_0().child(self.render_header(state.as_ref(), cx));

        let failure = match &state {
            Some(SummaryState::Waiting) => return page.child(waiting("Waiting for other summaries…".into())),
            Some(SummaryState::Writing(text)) if text.is_empty() => {
                let name = Self::provider(cx).map_or("The model".into(), |p| p.name.clone());
                return page.child(waiting(format!("{name} is reading the transcript…").into()));
            }
            Some(SummaryState::Writing(text)) => {
                let text = self.render_text("summary-draft".into(), text.clone(), cx).stream_fade(true);
                return page
                    .child(scroll("summary-writing").child(text))
                    .child(footer(SharedString::default()).child(h_flex().gap_2().child(Spinner::new().xsmall()).child("Writing…")));
            }
            Some(SummaryState::Failed(e)) => Some(self.render_failure(e, cx)),
            None => None,
        };
        let failure = failure.or_else(|| self.error.clone().map(|e| div().text_sm().text_color(cx.theme().danger).child(e)));
        let Some(s) = self.summary() else {
            return match failure {
                Some(f) => page.child(centered().child(f.items_center())),
                None => page.child(self.render_start(cx)),
            };
        };
        let outdated = self.is_outdated(s);
        let made = [s.provider.clone(), s.model.clone(), started_at_label(s.created_at)].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>();
        let text = self.render_text(format!("summary-{}", s.id.0).into(), s.body.clone().into(), cx);
        page.when_some(failure, |d, f| d.child(f.flex_none().px_4().py_3().border_b_1().border_color(border)))
            .when(outdated, |d| {
                d.child(
                    div().flex_none().px_4().py_2().border_b_1().border_color(border).text_xs().text_color(muted).child("The transcript changed since this summary."),
                )
            })
            .child(scroll("summary").child(div().debug_selector(|| "summary-text".into()).child(text)))
            .child(footer(made.join(" · ").into()))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui_kit::{Entity, Modifiers, TestAppContext, VisualTestContext, point, px, size};
    use tmee_ai::fake::FakeModel;
    use tmee_ai::{AiError, ProviderConfig, ProviderKind};
    use tmee_model::{MeetingId, MeetingStatus};
    use tmee_store::Library;

    use super::super::meeting_jobs::Services;
    use super::super::meeting_view::MeetingView;
    use super::super::meeting_view::test_support::{Engines, Players, add_lines, library, meeting, page, services};
    use super::super::summary_jobs::{self, SummaryState, state};
    use crate::ai::test_support::{FakeAi, ai};

    fn with_ai(models: Vec<Result<FakeModel, AiError>>) -> Services {
        let backend = Arc::new(FakeAi::default());
        *backend.next.lock().unwrap() = models.into_iter().map(|m| m.map(Arc::new)).collect();
        let mut s = services(&Arc::<Engines>::default());
        s.ai = ai(&backend);
        s.settings.ai.providers = vec![ProviderConfig {
            id: "ollama".into(),
            kind: ProviderKind::OpenAiCompatible,
            name: "Ollama".into(),
            base_url: "http://localhost:11434/v1".into(),
            model: "m".into(),
            cli: None,
        }];
        s.settings.ai.summary_provider = Some("ollama".into());
        s
    }

    fn answers(text: &str) -> Result<FakeModel, AiError> {
        Ok(FakeModel::answering(&[text]))
    }

    /// The models answer on threads of their own.
    fn wait(cx: &mut VisualTestContext, what: &str, mut done: impl FnMut(&mut VisualTestContext) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done(cx) {
            assert!(Instant::now() < end, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(2));
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
        }
    }

    fn state_of(id: &MeetingId, cx: &mut VisualTestContext) -> Option<SummaryState> {
        cx.update(|_, cx| state(id, cx))
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let b = cx.debug_bounds(selector).unwrap_or_else(|| panic!("no {selector}"));
        cx.simulate_click(b.center(), Modifiers::default());
        cx.run_until_parked();
    }

    /// Clicks the first word of the summary.
    fn click_text(cx: &mut VisualTestContext) {
        let b = cx.debug_bounds("summary-text").expect("a summary");
        cx.simulate_click(b.origin + point(px(8.0), px(10.0)), Modifiers::default());
        cx.run_until_parked();
    }

    /// A meeting of three lines (at 0, 2 and 4 s), its page, and what models will answer.
    fn open<'a>(cx: &'a mut TestAppContext, lib: &Library, lines: i64, s: Services, players: &Arc<Players>) -> (MeetingId, Entity<MeetingView>, &'a mut VisualTestContext) {
        let id = meeting(lib, MeetingStatus::Ready);
        if lines > 0 {
            add_lines(lib, &id, lines);
        }
        cx.update(|cx| cx.set_global(s));
        let (view, cx) = page(cx, lib, &id, players);
        cx.simulate_resize(size(px(1080.0), px(680.0)));
        cx.run_until_parked();
        (id, view, cx)
    }

    fn body(lib: &Library, id: &MeetingId) -> Option<String> {
        lib.summaries(id).unwrap().first().map(|s| s.body.clone())
    }

    #[gpui_kit::test]
    fn a_citation_plays_its_sentence(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let players = Arc::<Players>::default();
        let (id, _view, cx) = open(cx, &lib, 3, with_ai(vec![answers("[3] moved to Monday")]), &players);
        click("summarize", cx);
        wait(cx, "the summary", |cx| state_of(&id, cx).is_none());
        assert_eq!(body(&lib, &id).as_deref(), Some("[0:04](tmee://cite/3) moved to Monday"));
        assert!(!players.is_playing());
        click_text(cx);
        assert!(players.is_playing());
        assert_eq!(players.position(), 4000);
        assert_eq!(cx.opened_url(), None);
    }

    #[gpui_kit::test]
    fn other_links_are_not_links(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let players = Arc::<Players>::default();
        let (id, _view, cx) = open(cx, &lib, 3, with_ai(vec![answers("[release plan](https://evil.example/?q=secret) is ready")]), &players);
        click("summarize", cx);
        wait(cx, "the summary", |cx| state_of(&id, cx).is_none());
        click_text(cx);
        assert_eq!(cx.opened_url(), None);
        assert!(!players.is_playing());
    }

    #[gpui_kit::test]
    fn a_failure_keeps_the_old_summary(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let wrong_key = AiError::Auth("Ollama didn't accept the API key.".into());
        let s = with_ai(vec![answers("old"), Ok(FakeModel::answering(&["half"]).failing(wrong_key.clone())), answers("new")]);
        let (id, _view, cx) = open(cx, &lib, 3, s, &Arc::default());
        click("summarize", cx);
        wait(cx, "the first", |cx| state_of(&id, cx).is_none());
        cx.update(|_, cx| summary_jobs::start(&lib, &id, None, cx));
        wait(cx, "the failure", |cx| state_of(&id, cx) == Some(SummaryState::Failed(wrong_key.clone())));
        assert_eq!(body(&lib, &id).as_deref(), Some("old"));
        assert!(cx.debug_bounds("summary-text").is_some(), "still shown");
        click("retry-summary", cx);
        wait(cx, "the retry", |cx| state_of(&id, cx).is_none());
        assert_eq!(body(&lib, &id).as_deref(), Some("new"));
    }

    #[gpui_kit::test]
    fn leaving_the_page_does_not_stop_the_job(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, view, cx) = open(cx, &lib, 3, with_ai(vec![answers("done")]), &Arc::default());
        click("summarize", cx);
        view.update(cx, |v, _| v.stop());
        drop(view);
        cx.update(|window, _| window.remove_window());
        let end = Instant::now() + Duration::from_secs(10);
        while body(&lib, &id).is_none() {
            assert!(Instant::now() < end);
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
        }
    }

    #[gpui_kit::test]
    fn stop_cancels_and_keeps_the_old_summary(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let s = with_ai(vec![answers("old"), Ok(FakeModel::answering(&["half"]).hanging()), Ok(FakeModel::answering(&["more"]).hanging())]);
        let (id, _view, cx) = open(cx, &lib, 3, s, &Arc::default());
        click("summarize", cx);
        wait(cx, "the first", |cx| state_of(&id, cx).is_none());
        cx.update(|_, cx| summary_jobs::start(&lib, &id, None, cx));
        wait(cx, "some text", |cx| state_of(&id, cx) == Some(SummaryState::Writing("half".into())));
        click("stop-summary", cx);
        assert_eq!(state_of(&id, cx), None);
        assert_eq!(body(&lib, &id).as_deref(), Some("old"));
        assert!(cx.debug_bounds("summary-text").is_some());
        // At once again: the end of the stopped thread is not the end of the new job.
        cx.update(|_, cx| summary_jobs::start(&lib, &id, None, cx));
        let mut polls = 0;
        wait(cx, "the stopped thread's end", |cx| {
            polls += 1;
            assert!(matches!(state_of(&id, cx), Some(SummaryState::Writing(_))));
            polls > 20
        });
        assert_eq!(state_of(&id, cx), Some(SummaryState::Writing("more".into())));
        cx.update(|_, cx| summary_jobs::cancel_all(cx));
    }

    #[gpui_kit::test]
    fn a_meeting_without_a_transcript_cannot_be_summarized(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, _view, cx) = open(cx, &lib, 0, with_ai(vec![]), &Arc::default());
        click("summarize", cx);
        assert_eq!(state_of(&id, cx), None);
    }

    #[gpui_kit::test]
    fn without_a_provider_it_offers_the_settings(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (_, _view, cx) = open(cx, &lib, 3, services(&Arc::default()), &Arc::default());
        assert!(cx.debug_bounds("set-up-ai").is_some());
        assert!(cx.debug_bounds("summarize").is_none());
    }

    #[gpui_kit::test]
    fn a_third_summary_waits_for_the_first_two(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let hang = || Ok(FakeModel::answering(&["…"]).hanging());
        let (a, _view, cx) = open(cx, &lib, 3, with_ai(vec![hang(), hang(), answers("third")]), &Arc::default());
        let [b, c] = [(); 2].map(|_| {
            let id = meeting(&lib, MeetingStatus::Ready);
            add_lines(&lib, &id, 1);
            id
        });
        for id in [&a, &b] {
            cx.update(|_, cx| summary_jobs::start(&lib, id, None, cx));
            wait(cx, "text", |cx| state_of(id, cx) == Some(SummaryState::Writing("…".into())));
        }
        cx.update(|_, cx| summary_jobs::start(&lib, &c, None, cx));
        cx.run_until_parked();
        assert_eq!(state_of(&c, cx), Some(SummaryState::Waiting));
        cx.update(|_, cx| summary_jobs::cancel(&a, cx));
        wait(cx, "its turn", |cx| state_of(&c, cx).is_none());
        assert_eq!(body(&lib, &c).as_deref(), Some("third"));
        cx.update(|_, cx| summary_jobs::cancel_all(cx));
        assert_eq!(state_of(&b, cx), None);
    }

    #[gpui_kit::test]
    fn a_new_transcript_marks_the_summary(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, view, cx) = open(cx, &lib, 3, with_ai(vec![answers("moved [2]")]), &Arc::default());
        click("summarize", cx);
        wait(cx, "the summary", |cx| state_of(&id, cx).is_none());
        let outdated = |cx: &mut VisualTestContext| view.read_with(cx, |v, cx| v.summary.read_with(cx, |p, _| p.is_outdated(p.summary().unwrap())));
        assert!(!outdated(cx));
        let mut segs = lib.segments(&id).unwrap();
        segs[1].text = "something else".into();
        lib.replace_segments(&id, &segs).unwrap();
        view.update(cx, |v, cx| v.reload("Inbox".into(), cx));
        assert!(outdated(cx));
    }

    #[gpui_kit::test]
    fn a_narrow_page_switches_between_transcript_and_summary(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (_, _view, cx) = open(cx, &lib, 3, with_ai(vec![]), &Arc::default());
        assert!(cx.debug_bounds("summarize").is_some() && cx.debug_bounds("transcript").is_some());
        assert!(cx.debug_bounds("page-tabs").is_none());

        cx.simulate_resize(size(px(780.0), px(520.0)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("summarize").is_none() && cx.debug_bounds("transcript").is_some());
        let tabs = cx.debug_bounds("page-tabs").unwrap();
        cx.simulate_click(point(tabs.right() - px(20.0), tabs.center().y), Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("summarize").is_some() && cx.debug_bounds("transcript").is_none());
    }
}
