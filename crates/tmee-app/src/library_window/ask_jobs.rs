//! Answering questions about meetings in the background.
//!
//! Like summaries (`summary_jobs`), the jobs belong to the app, not to a page: an answer goes on
//! being written when the page is left, and views observe `AskJobs`. One question per meeting at a
//! time, each on a thread of its own; nobody asks so many at once that they would have to wait.

use std::collections::HashMap;

use gpui_kit::*;
use tmee_ai::{AiError, AskOptions, Cancel, ask};
use tmee_model::MeetingId;
use tmee_store::{Answer, Library};

use super::meeting_jobs::Services;
use super::model_stream::stream;

use crate::l10n::tr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AskState {
    /// The answer so far; empty until the model starts to answer.
    Writing(SharedString),
    Failed(AiError),
}

/// A question without a stored answer: it is being answered, or that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Asked {
    pub question: SharedString,
    pub state: AskState,
}

impl Asked {
    pub fn is_writing(&self) -> bool {
        matches!(self.state, AskState::Writing(_))
    }
}

struct Job {
    /// Tells it from an earlier, stopped job of the same meeting whose thread has not ended yet.
    seq: u64,
    lib: Library,
    cancel: Cancel,
    asked: Asked,
}

#[derive(Default)]
pub(super) struct AskJobs {
    jobs: HashMap<MeetingId, Job>,
    last_seq: u64,
    /// The app is quitting: nothing starts any more.
    stopped: bool,
}

impl Global for AskJobs {}

pub(super) fn asked(id: &MeetingId, cx: &App) -> Option<Asked> {
    Some(cx.try_global::<AskJobs>()?.jobs.get(id)?.asked.clone())
}

/// Asks the chosen provider about the meeting's transcript. Does nothing while an earlier question
/// about this meeting is being answered; a failed one is forgotten.
pub(super) fn start(lib: &Library, id: &MeetingId, question: &str, cx: &mut App) {
    if asked(id, cx).is_some_and(|a| a.is_writing()) {
        return;
    }
    let services = cx.try_global::<Services>().cloned();
    let all = cx.default_global::<AskJobs>();
    if all.stopped {
        return;
    }
    all.last_seq += 1;
    let (seq, cancel) = (all.last_seq, Cancel::default());
    let job = |state| Job { seq, lib: lib.clone(), cancel: cancel.clone(), asked: Asked { question: question.into(), state } };
    let provider = services.as_ref().and_then(|s| s.settings.ai.ask_provider().cloned());
    let (Some(services), Some(provider)) = (services, provider) else {
        all.jobs.insert(id.clone(), job(AskState::Failed(AiError::NotConfigured(tr("Choose what answers questions in Settings.").into()))));
        return;
    };
    all.jobs.insert(id.clone(), job(AskState::Writing(SharedString::default())));
    let options = AskOptions {
        language: services.settings.user_language.clone().unwrap_or_else(|| services.live.preferred_language()),
        user_name: services.settings.ai.user_name.clone(),
    };
    let work = {
        let (lib, id, question) = (lib.clone(), id.clone(), question.to_owned());
        move |on_text: &mut dyn FnMut(&str)| {
            let model = services.ai.model(&provider)?;
            ask(&lib, &id, &question, &*model, &options, &cancel, on_text)
        }
    };
    let (written, id) = (id.clone(), id.clone());
    stream(
        work,
        tr("Something went wrong while answering."),
        move |text, cx| set_text(&written, seq, text, cx),
        move |result, cx| finish(&id, seq, result, cx),
        cx,
    );
}

/// Asks a failed question again.
pub(super) fn retry(id: &MeetingId, cx: &mut App) {
    let Some(job) = cx.default_global::<AskJobs>().jobs.get(id) else { return };
    let (lib, question) = (job.lib.clone(), job.asked.question.clone());
    start(&lib, id, &question, cx);
}

/// Stops the meeting's question and forgets it. Stored answers stay.
pub(super) fn cancel(id: &MeetingId, cx: &mut App) {
    if asked(id, cx).is_none() {
        return;
    }
    if let Some(job) = cx.default_global::<AskJobs>().jobs.remove(id) {
        job.cancel.cancel();
    }
}

/// Quitting: stops every question without waiting for it, and starts no more.
pub fn stop_all(cx: &mut App) {
    let all = cx.default_global::<AskJobs>();
    all.stopped = true;
    for (_, job) in all.jobs.drain() {
        job.cancel.cancel();
    }
}

fn set_text(id: &MeetingId, seq: u64, text: String, cx: &mut App) {
    // A stopped job's last words must not wake the views.
    if cx.global::<AskJobs>().jobs.get(id).is_none_or(|j| j.seq != seq) {
        return;
    }
    if let Some(job) = cx.global_mut::<AskJobs>().jobs.get_mut(id) {
        job.asked.state = AskState::Writing(text.into());
    }
}

fn finish(id: &MeetingId, seq: u64, result: Result<Answer, AiError>, cx: &mut App) {
    if cx.global::<AskJobs>().jobs.get(id).is_none_or(|j| j.seq != seq) {
        return;
    }
    let all = cx.global_mut::<AskJobs>();
    match result {
        // Stored: the views read it from the library.
        Ok(_) | Err(AiError::Cancelled) => {
            all.jobs.remove(id);
        }
        Err(e) => {
            if let Some(job) = all.jobs.get_mut(id) {
                job.asked.state = AskState::Failed(e);
            }
        }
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
    use super::super::meeting_view::test_support::{Engines, add_lines, library, meeting, page, services};
    use super::super::summary_jobs::test_support::{answers, wait, with_ai};
    use super::{AskState, Asked, asked, cancel, retry, start, stop_all};

    /// A meeting of two lines, and a window to run in.
    fn transcribed<'a>(cx: &'a mut TestAppContext, lib: &Library, s: Services) -> (MeetingId, &'a mut VisualTestContext) {
        let id = meeting(lib, MeetingStatus::Ready);
        add_lines(lib, &id, 2);
        cx.update(|cx| cx.set_global(s));
        let (_, cx) = page(cx, lib, &id, &Arc::default());
        (id, cx)
    }

    fn asked_of(id: &MeetingId, cx: &mut VisualTestContext) -> Option<Asked> {
        cx.update(|_, cx| asked(id, cx))
    }

    fn bodies(lib: &Library, id: &MeetingId) -> Vec<(String, String)> {
        lib.answers(id).unwrap().into_iter().map(|a| (a.question, a.body)).collect()
    }

    fn writing(question: &str, text: &str) -> Option<Asked> {
        Some(Asked { question: question.into(), state: AskState::Writing(text.into()) })
    }

    #[gpui_kit::test]
    fn an_answer_is_stored_and_the_question_is_done(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, cx) = transcribed(cx, &lib, with_ai(vec![answers("On Monday [2].")]));
        cx.update(|_, cx| start(&lib, &id, "When?", cx));
        assert_eq!(asked_of(&id, cx), writing("When?", ""));
        wait(cx, "the answer", |cx| asked_of(&id, cx).is_none());
        assert_eq!(bodies(&lib, &id), [("When?".into(), "On Monday [0:02](tmee://cite/2).".into())]);
    }

    #[gpui_kit::test]
    fn one_question_at_a_time(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, cx) = transcribed(cx, &lib, with_ai(vec![Ok(FakeModel::answering(&["half"]).hanging()), answers("second")]));
        cx.update(|_, cx| start(&lib, &id, "First?", cx));
        wait(cx, "some text", |cx| asked_of(&id, cx) == writing("First?", "half"));
        cx.update(|_, cx| start(&lib, &id, "Second?", cx));
        assert_eq!(asked_of(&id, cx), writing("First?", "half"));
        cx.update(|_, cx| stop_all(cx));
    }

    #[gpui_kit::test]
    fn a_failed_question_can_be_asked_again(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let no_credit = AiError::Quota("No credit.".into());
        let s = with_ai(vec![Ok(FakeModel::answering(&["half"]).failing(no_credit.clone())), answers("whole")]);
        let (id, cx) = transcribed(cx, &lib, s);
        cx.update(|_, cx| start(&lib, &id, "Why?", cx));
        let failed = Some(Asked { question: "Why?".into(), state: AskState::Failed(no_credit) });
        wait(cx, "the failure", |cx| asked_of(&id, cx) == failed);
        assert!(bodies(&lib, &id).is_empty());
        cx.update(|_, cx| retry(&id, cx));
        wait(cx, "the answer", |cx| asked_of(&id, cx).is_none());
        assert_eq!(bodies(&lib, &id), [("Why?".into(), "whole".into())]);
    }

    #[gpui_kit::test]
    fn stopping_stores_nothing_and_the_next_question_is_its_own(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let s = with_ai(vec![Ok(FakeModel::answering(&["half"]).hanging()), Ok(FakeModel::answering(&["more"]).hanging())]);
        let (id, cx) = transcribed(cx, &lib, s);
        cx.update(|_, cx| start(&lib, &id, "First?", cx));
        wait(cx, "some text", |cx| asked_of(&id, cx) == writing("First?", "half"));
        cx.update(|_, cx| cancel(&id, cx));
        assert_eq!(asked_of(&id, cx), None);
        // At once again: the end of the stopped thread is not the end of the new question.
        cx.update(|_, cx| start(&lib, &id, "Second?", cx));
        let mut polls = 0;
        wait(cx, "the stopped thread's end", |cx| {
            polls += 1;
            assert!(asked_of(&id, cx).is_some_and(|a| a.is_writing()));
            polls > 20
        });
        assert_eq!(asked_of(&id, cx), writing("Second?", "more"));
        cx.update(|_, cx| stop_all(cx));
        assert!(bodies(&lib, &id).is_empty());
    }

    #[gpui_kit::test]
    fn quitting_stops_questions(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, cx) = transcribed(cx, &lib, with_ai(vec![Ok(FakeModel::answering(&["half"]).hanging())]));
        cx.update(|_, cx| start(&lib, &id, "First?", cx));
        cx.update(|_, cx| stop_all(cx));
        assert_eq!(asked_of(&id, cx), None);
        cx.update(|_, cx| start(&lib, &id, "Second?", cx));
        assert_eq!(asked_of(&id, cx), None);
    }

    #[gpui_kit::test]
    fn without_a_provider_it_says_what_to_choose(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, cx) = transcribed(cx, &lib, services(&Arc::<Engines>::default()));
        cx.update(|_, cx| start(&lib, &id, "Why?", cx));
        let state = asked_of(&id, cx).map(|a| a.state);
        assert!(matches!(state, Some(AskState::Failed(AiError::NotConfigured(m))) if m.contains("Settings")));
    }
}
