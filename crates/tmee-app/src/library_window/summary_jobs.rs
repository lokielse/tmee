//! Summarizing meetings in the background.
//!
//! Like `meeting_jobs`, the jobs belong to the app, not to a page: they go on when the page is
//! left, and views observe `SummaryJobs`. Each runs on a thread of its own, because a model may
//! take minutes; at most `MAX_RUNNING` run at once and the others wait in line.

use std::collections::{HashMap, VecDeque};

use gpui_kit::*;
use tmee_ai::{AiError, Cancel, SummaryOptions, summarize};
use tmee_model::{MeetingId, TemplateId};
use tmee_store::{Library, Summary};

use super::meeting_jobs::Services;
use super::model_stream::stream;
use super::view::is_shown;

use crate::l10n::tr;

const MAX_RUNNING: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SummaryState {
    /// Others are being written first.
    Waiting,
    /// The text so far; empty until the model starts to answer.
    Writing(SharedString),
    Failed(AiError),
}

struct Job {
    /// Tells it from an earlier, stopped job of the same meeting whose thread has not ended yet.
    seq: u64,
    lib: Library,
    template: Option<TemplateId>,
    cancel: Cancel,
    state: SummaryState,
    /// Nobody asked for it on the page, so its end is announced.
    automatic: bool,
}

/// What to tell the user about an automatic summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryNotice {
    pub meeting: MeetingId,
    pub title: &'static str,
    pub body: String,
}

#[derive(Default)]
pub(super) struct SummaryJobs {
    jobs: HashMap<MeetingId, Job>,
    line: VecDeque<MeetingId>,
    /// Threads, also those of stopped jobs until they end.
    running: usize,
    last_seq: u64,
    notices: Vec<SummaryNotice>,
    /// The app is quitting: nothing starts any more.
    stopped: bool,
}

impl Global for SummaryJobs {}

pub(super) fn state(id: &MeetingId, cx: &App) -> Option<SummaryState> {
    Some(cx.try_global::<SummaryJobs>()?.jobs.get(id)?.state.clone())
}

/// A summary is being written; also one that was stopped, until its thread has ended. One that
/// waits for its turn waits for one of these.
pub(super) fn any_running(cx: &App) -> bool {
    cx.try_global::<SummaryJobs>().is_some_and(|all| all.running > 0)
}

/// Summarizes the meeting's transcript with the chosen provider. `template`: see
/// `SummaryOptions::template`. Does nothing while a summary of this meeting is being written.
pub(super) fn start(lib: &Library, id: &MeetingId, template: Option<TemplateId>, cx: &mut App) {
    add(lib, id, template, false, cx);
}

/// A meeting was recorded and saved, with everything said in it: summarizes it when the user
/// wants that for every meeting and it has a transcript but no summary.
pub(super) fn saved(lib: &Library, id: &MeetingId, cx: &mut App) {
    let wanted = cx.try_global::<Services>().is_some_and(|s| s.settings.ai.auto_summarize && s.settings.ai.summary_provider().is_some());
    if wanted && lib.segments(id).is_ok_and(|s| !s.is_empty()) && lib.summaries(id).is_ok_and(|s| s.is_empty()) {
        add(lib, id, None, true, cx);
    }
}

fn add(lib: &Library, id: &MeetingId, template: Option<TemplateId>, automatic: bool, cx: &mut App) {
    if matches!(state(id, cx), Some(SummaryState::Waiting | SummaryState::Writing(_))) {
        return;
    }
    let all = cx.default_global::<SummaryJobs>();
    if all.stopped {
        return;
    }
    all.last_seq += 1;
    let job = Job { seq: all.last_seq, lib: lib.clone(), template, cancel: Cancel::default(), state: SummaryState::Waiting, automatic };
    all.jobs.insert(id.clone(), job);
    all.line.push_back(id.clone());
    run_next(cx);
}

/// Tries a failed summary again, with the same template.
pub(super) fn retry(id: &MeetingId, cx: &mut App) {
    let Some(job) = cx.default_global::<SummaryJobs>().jobs.get(id) else { return };
    let (lib, template) = (job.lib.clone(), job.template.clone());
    start(&lib, id, template, cx);
}

/// Stops the meeting's job and forgets it. A stored summary stays.
pub(super) fn cancel(id: &MeetingId, cx: &mut App) {
    if state(id, cx).is_none() {
        return;
    }
    let all = cx.default_global::<SummaryJobs>();
    all.line.retain(|m| m != id);
    if let Some(job) = all.jobs.remove(id) {
        job.cancel.cancel();
    }
}

/// Quitting: stops every job without waiting for it, and starts no more.
pub fn stop_all(cx: &mut App) {
    let all = cx.default_global::<SummaryJobs>();
    all.stopped = true;
    all.line.clear();
    for (_, job) in all.jobs.drain() {
        job.cancel.cancel();
    }
}

/// What automatic summaries have to tell the user since the last call. Cheap when there is nothing.
pub fn take_notices(cx: &mut App) -> Vec<SummaryNotice> {
    // Only touched when needed: views observe it.
    if cx.try_global::<SummaryJobs>().is_none_or(|all| all.notices.is_empty()) {
        return Vec::new();
    }
    std::mem::take(&mut cx.global_mut::<SummaryJobs>().notices)
}

fn run_next(cx: &mut App) {
    loop {
        let all = cx.default_global::<SummaryJobs>();
        if all.running >= MAX_RUNNING {
            return;
        }
        let Some(id) = all.line.pop_front() else { return };
        run(id, cx);
    }
}

fn run(id: MeetingId, cx: &mut App) {
    let services = cx.try_global::<Services>().cloned();
    let all = cx.default_global::<SummaryJobs>();
    let Some(job) = all.jobs.get_mut(&id) else { return };
    let provider = services.as_ref().and_then(|s| s.settings.ai.summary_provider().cloned());
    let (Some(services), Some(provider)) = (services, provider) else {
        job.state = SummaryState::Failed(AiError::NotConfigured(tr("Choose what writes summaries in Settings.").into()));
        return;
    };
    job.state = SummaryState::Writing(SharedString::default());
    let options = SummaryOptions {
        language: services.settings.user_language.clone().unwrap_or_else(|| services.live.preferred_language()),
        user_name: services.settings.ai.user_name.clone(),
        template: job.template.clone(),
    };
    let (seq, lib, cancel) = (job.seq, job.lib.clone(), job.cancel.clone());
    all.running += 1;
    let work = {
        let id = id.clone();
        move |on_text: &mut dyn FnMut(&str)| {
            let model = services.ai.model(&provider)?;
            summarize(&lib, &id, &*model, &options, &cancel, on_text)
        }
    };
    let written = id.clone();
    stream(
        work,
        tr("Something went wrong while summarizing."),
        move |text, cx| set_text(&written, seq, text, cx),
        move |result, cx| finish(&id, seq, result, cx),
        cx,
    );
}

fn set_text(id: &MeetingId, seq: u64, text: String, cx: &mut App) {
    // A stopped job's last words must not wake the views.
    if cx.global::<SummaryJobs>().jobs.get(id).is_none_or(|j| j.seq != seq) {
        return;
    }
    if let Some(job) = cx.global_mut::<SummaryJobs>().jobs.get_mut(id) {
        job.state = SummaryState::Writing(text.into());
    }
}

fn finish(id: &MeetingId, seq: u64, result: Result<Summary, AiError>, cx: &mut App) {
    let shown = is_shown(id, cx);
    let all = cx.global_mut::<SummaryJobs>();
    all.running -= 1;
    if let Some(job) = all.jobs.get_mut(id).filter(|j| j.seq == seq) {
        if job.automatic && !shown {
            let name = job.lib.meeting(id).map_or_else(|_| tr("Meeting").into(), |m| m.title);
            let (title, body) = match &result {
                Ok(_) => (tr("Summary ready"), name),
                Err(e) => (tr("Couldn't write a summary"), trf!("{problem}: {error}", problem = name, error = e)),
            };
            all.notices.push(SummaryNotice { meeting: id.clone(), title, body });
        }
        match result {
            Ok(_) | Err(AiError::Cancelled) => {
                all.jobs.remove(id);
            }
            Err(e) => job.state = SummaryState::Failed(e),
        }
    }
    run_next(cx);
}

/// Meetings with scripted models, shared with the panel's tests.
#[cfg(test)]
pub(super) mod test_support {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui_kit::VisualTestContext;
    use tmee_ai::fake::FakeModel;
    use tmee_ai::{AiError, ProviderConfig, ProviderKind};
    use tmee_model::MeetingId;
    use tmee_store::Library;

    use super::super::meeting_jobs::Services;
    use super::super::meeting_view::test_support::{Engines, services};
    use super::{SummaryState, state};
    use crate::ai::test_support::{FakeAi, ai};

    pub fn with_ai(models: Vec<Result<FakeModel, AiError>>) -> Services {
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

    pub fn answers(text: &str) -> Result<FakeModel, AiError> {
        Ok(FakeModel::answering(&[text]))
    }

    /// The models answer on threads of their own.
    pub fn wait(cx: &mut VisualTestContext, what: &str, mut done: impl FnMut(&mut VisualTestContext) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done(cx) {
            assert!(Instant::now() < end, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(2));
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
        }
    }

    pub fn state_of(id: &MeetingId, cx: &mut VisualTestContext) -> Option<SummaryState> {
        cx.update(|_, cx| state(id, cx))
    }

    pub fn body(lib: &Library, id: &MeetingId) -> Option<String> {
        lib.summaries(id).unwrap().first().map(|s| s.body.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{TestAppContext, VisualTestContext};
    use tmee_ai::AiError;
    use tmee_ai::fake::FakeModel;
    use tmee_model::{MeetingId, MeetingStatus};
    use tmee_store::Library;

    use super::super::meeting_jobs::Services;
    use super::super::meeting_view::test_support::{add_lines, library, meeting, page};
    use super::super::set_finishing;
    use super::test_support::{answers, body, state_of, wait, with_ai};
    use super::{SummaryState, start, stop_all, take_notices};

    fn automatic(models: Vec<Result<FakeModel, AiError>>) -> Services {
        let mut s = with_ai(models);
        s.settings.ai.auto_summarize = true;
        s
    }

    /// A meeting that was just recorded, and a window to run in.
    fn recorded<'a>(cx: &'a mut TestAppContext, lib: &Library, lines: i64, s: Services) -> (MeetingId, &'a mut VisualTestContext) {
        let id = meeting(lib, MeetingStatus::Ready);
        if lines > 0 {
            add_lines(lib, &id, lines);
        }
        cx.update(|cx| cx.set_global(s));
        let (_, cx) = page(cx, lib, &id, &Arc::default());
        (id, cx)
    }

    fn save(lib: &Library, id: &MeetingId, cx: &mut VisualTestContext) {
        cx.update(|_, cx| {
            set_finishing(vec![id.clone()], lib, cx);
            set_finishing(Vec::new(), lib, cx);
        });
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn auto_summary_runs_once_after_saving(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, cx) = recorded(cx, &lib, 2, automatic(vec![answers("first"), answers("second")]));
        cx.update(|_, cx| set_finishing(vec![id.clone()], &lib, cx));
        assert_eq!(state_of(&id, cx), None, "still being saved");
        cx.update(|_, cx| set_finishing(Vec::new(), &lib, cx));
        assert!(state_of(&id, cx).is_some());
        wait(cx, "the summary", |cx| state_of(&id, cx).is_none());
        assert_eq!(body(&lib, &id).as_deref(), Some("first"));
        let notices = cx.update(|_, cx| take_notices(cx));
        assert_eq!(notices.len(), 1);
        assert_eq!((&notices[0].meeting, notices[0].title), (&id, "Summary ready"));
        assert_eq!(notices[0].body, "Sync");

        save(&lib, &id, cx);
        assert_eq!(state_of(&id, cx), None, "it has one");
        // One the user asked for is not announced.
        cx.update(|_, cx| start(&lib, &id, None, cx));
        wait(cx, "the second", |cx| state_of(&id, cx).is_none());
        assert!(cx.update(|_, cx| take_notices(cx)).is_empty());
    }

    #[gpui_kit::test]
    fn a_failed_auto_summary_says_why_once(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, cx) = recorded(cx, &lib, 2, automatic(vec![Err(AiError::Network("No connection.".into()))]));
        save(&lib, &id, cx);
        wait(cx, "the failure", |cx| matches!(state_of(&id, cx), Some(SummaryState::Failed(_))));
        let notices = cx.update(|_, cx| take_notices(cx));
        assert_eq!(notices.iter().map(|n| (n.title, n.body.as_str())).collect::<Vec<_>>(), [("Couldn't write a summary", "Sync: No connection.")]);
        assert!(cx.update(|_, cx| take_notices(cx)).is_empty());
    }

    #[gpui_kit::test]
    fn auto_summary_is_off_by_default(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, cx) = recorded(cx, &lib, 2, with_ai(vec![]));
        save(&lib, &id, cx);
        assert_eq!(state_of(&id, cx), None);
    }

    #[gpui_kit::test]
    fn an_empty_transcript_is_not_summarized(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, cx) = recorded(cx, &lib, 0, automatic(vec![]));
        save(&lib, &id, cx);
        assert_eq!(state_of(&id, cx), None);
    }

    /// It is written to the folder the recordings are in now.
    #[gpui_kit::test]
    fn the_recordings_do_not_move_while_a_summary_is_written(cx: &mut TestAppContext) {
        use crate::library_location::{Stage, WORKING, test_support::mover_at};

        let (d, lib) = library();
        let (id, cx) = recorded(cx, &lib, 2, automatic(vec![Ok(FakeModel::answering(&["half"]).hanging())]));
        let (_state, mover) = mover_at(d.path(), lib.clone(), cx);
        let asked = |cx: &mut VisualTestContext| {
            mover.update(cx, |m, cx| m.choose(&d.path().join("disk"), cx));
            cx.run_until_parked();
            mover.update(cx, |m, cx| {
                let stage = m.stage().clone();
                m.stop(cx);
                m.dismiss(cx);
                stage
            })
        };
        assert!(!cx.update(|_, cx| super::super::working(cx)));
        assert!(matches!(asked(cx), Stage::Ready(_)));

        cx.update(|_, cx| start(&lib, &id, None, cx));
        wait(cx, "some text", |cx| state_of(&id, cx) == Some(SummaryState::Writing("half".into())));
        assert!(cx.update(|_, cx| super::super::working(cx)));
        assert!(matches!(asked(cx), Stage::Stopped(why) if why == WORKING));
        assert!(!d.path().join("disk").exists());

        // One that was stopped counts until its thread has ended.
        cx.update(|_, cx| stop_all(cx));
        wait(cx, "the thread to end", |cx| !cx.update(|_, cx| super::super::working(cx)));
        assert!(matches!(asked(cx), Stage::Ready(_)));
    }

    #[gpui_kit::test]
    fn quitting_cancels_jobs(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, cx) = recorded(cx, &lib, 2, automatic(vec![Ok(FakeModel::answering(&["half"]).hanging())]));
        cx.update(|_, cx| start(&lib, &id, None, cx));
        wait(cx, "some text", |cx| state_of(&id, cx) == Some(SummaryState::Writing("half".into())));
        cx.update(|_, cx| stop_all(cx));
        assert_eq!(state_of(&id, cx), None);
        // The recording that quitting stopped is saved, but not summarized any more.
        save(&lib, &id, cx);
        assert_eq!(state_of(&id, cx), None);
        assert_eq!(body(&lib, &id), None);
    }
}
