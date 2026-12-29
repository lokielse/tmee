//! Help while a meeting is going on (`tmee_ai::assist`), written in the background.
//!
//! Like answers (`ask_jobs`), the jobs belong to the app and not to a view: help goes on being
//! written while the window shows something else, and views observe `AssistJobs`. Unlike answers,
//! nothing is stored: what each helper wrote last is kept here, for the meeting that is being
//! recorded, and forgotten when the recording ends.

use std::collections::HashMap;

use gpui_kit::*;
use tmee_ai::{AiError, AssistOptions, Cancel, Help, Helper, assist};
use tmee_model::MeetingId;
use tmee_store::Library;

use super::meeting_jobs::Services;
use super::model_stream::stream;
use crate::l10n::tr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AssistState {
    /// The help so far; empty until the model starts to write.
    Writing(SharedString),
    Failed(AiError),
    Done(Help),
}

struct Job {
    /// Tells it from an earlier, stopped job of the same helper whose thread has not ended yet.
    /// 0: nothing runs for it.
    seq: u64,
    cancel: Cancel,
    state: AssistState,
    /// What the helper wrote before this: shown again when this is stopped.
    before: Option<Help>,
}

#[derive(Default)]
pub(super) struct AssistJobs {
    /// The meeting the help is about.
    meeting: Option<MeetingId>,
    jobs: HashMap<Helper, Job>,
    last_seq: u64,
    /// The app is quitting: nothing starts any more.
    stopped: bool,
}

impl Global for AssistJobs {}

/// What `helper` is writing about the meeting, or wrote last; `None`: it was not asked yet.
pub(super) fn state(meeting: &MeetingId, helper: Helper, cx: &App) -> Option<AssistState> {
    let all = cx.try_global::<AssistJobs>()?;
    if all.meeting.as_ref() != Some(meeting) {
        return None;
    }
    Some(all.jobs.get(&helper)?.state.clone())
}

/// What `helper` wrote before it failed: still worth reading beside the failure.
pub(super) fn earlier(meeting: &MeetingId, helper: Helper, cx: &App) -> Option<Help> {
    let all = cx.try_global::<AssistJobs>()?;
    let job = all.jobs.get(&helper).filter(|_| all.meeting.as_ref() == Some(meeting))?;
    job.before.clone().filter(|_| matches!(job.state, AssistState::Failed(_)))
}

/// Asks the chosen provider for `helper`'s help with the meeting as far as it was transcribed.
/// Does nothing while the same helper is still writing; what it wrote before, or failed with, is
/// replaced. The helpers do not wait for each other.
pub(super) fn start(lib: &Library, meeting: &MeetingId, helper: Helper, cx: &mut App) {
    if matches!(state(meeting, helper, cx), Some(AssistState::Writing(_))) {
        return;
    }
    let services = cx.try_global::<Services>().cloned();
    let all = cx.default_global::<AssistJobs>();
    if all.stopped {
        return;
    }
    if all.meeting.as_ref() != Some(meeting) {
        // Another recording: what was written about the last one helps nobody now.
        for (_, job) in all.jobs.drain() {
            job.cancel.cancel();
        }
        all.meeting = Some(meeting.clone());
    }
    all.last_seq += 1;
    let (seq, cancel) = (all.last_seq, Cancel::default());
    let before = all.jobs.remove(&helper).and_then(|job| match job.state {
        AssistState::Done(help) => Some(help),
        _ => job.before,
    });
    let job = |state| Job { seq, cancel: cancel.clone(), state, before: before.clone() };
    let provider = services.as_ref().and_then(|s| s.settings.ai.assist_provider().cloned());
    let (Some(services), Some(provider)) = (services, provider) else {
        all.jobs.insert(helper, job(AssistState::Failed(AiError::NotConfigured(tr("Choose what the assistant uses in Settings.").into()))));
        return;
    };
    all.jobs.insert(helper, job(AssistState::Writing(SharedString::default())));
    let options = AssistOptions {
        language: services.settings.user_language.clone().unwrap_or_else(|| services.live.preferred_language()),
        user_name: services.settings.ai.user_name.clone(),
    };
    let work = {
        let (lib, meeting) = (lib.clone(), meeting.clone());
        move |on_text: &mut dyn FnMut(&str)| {
            let model = services.ai.model(&provider)?;
            assist(&lib, &meeting, helper, &*model, &options, &cancel, on_text)
        }
    };
    stream(
        work,
        tr("Something went wrong while writing the help."),
        move |text, cx| set_text(helper, seq, text, cx),
        move |result, cx| finish(helper, seq, result, cx),
        cx,
    );
}

/// Stops `helper` if it is writing about the meeting. What it wrote before is shown again; a
/// failure stays until it is asked again.
pub(super) fn cancel(meeting: &MeetingId, helper: Helper, cx: &mut App) {
    if !matches!(state(meeting, helper, cx), Some(AssistState::Writing(_))) {
        return;
    }
    let all = cx.global_mut::<AssistJobs>();
    if let Some(job) = all.jobs.remove(&helper) {
        job.cancel.cancel();
        if let Some(help) = job.before {
            // No job's number: the stopped thread's end changes nothing.
            all.jobs.insert(helper, Job { seq: 0, cancel: Cancel::default(), state: AssistState::Done(help), before: None });
        }
    }
}

/// The recording ended: stops the helpers and forgets what they wrote.
pub(super) fn forget(cx: &mut App) {
    if cx.try_global::<AssistJobs>().is_none_or(|all| all.meeting.is_none()) {
        return;
    }
    let all = cx.global_mut::<AssistJobs>();
    all.meeting = None;
    for (_, job) in all.jobs.drain() {
        job.cancel.cancel();
    }
}

/// Quitting: stops every helper without waiting for it, and starts no more.
pub fn stop_all(cx: &mut App) {
    let all = cx.default_global::<AssistJobs>();
    all.stopped = true;
    all.meeting = None;
    for (_, job) in all.jobs.drain() {
        job.cancel.cancel();
    }
}

/// The job of `helper` that has this number, if it is still the one.
fn job_mut(helper: Helper, seq: u64, cx: &mut App) -> Option<&mut Job> {
    // Looked at before it is borrowed to change: a stopped job's last words must not wake the views.
    if cx.try_global::<AssistJobs>()?.jobs.get(&helper).is_none_or(|j| j.seq != seq) {
        return None;
    }
    cx.global_mut::<AssistJobs>().jobs.get_mut(&helper)
}

fn set_text(helper: Helper, seq: u64, text: String, cx: &mut App) {
    if let Some(job) = job_mut(helper, seq, cx) {
        job.state = AssistState::Writing(text.into());
    }
}

fn finish(helper: Helper, seq: u64, result: Result<Help, AiError>, cx: &mut App) {
    let Some(job) = job_mut(helper, seq, cx) else { return };
    job.seq = 0;
    match (result, job.before.take()) {
        (Ok(help), _) => job.state = AssistState::Done(help),
        // Stopped by something else than `cancel`, which would have taken the job away.
        (Err(AiError::Cancelled), Some(before)) => job.state = AssistState::Done(before),
        (Err(AiError::Cancelled), None) => {
            cx.global_mut::<AssistJobs>().jobs.remove(&helper);
        }
        (Err(e), before) => {
            job.state = AssistState::Failed(e);
            job.before = before;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use gpui_kit::{AppContext as _, TestAppContext, VisualTestContext};
    use tmee_ai::fake::FakeModel;
    use tmee_ai::{AiError, Help, Helper};
    use tmee_model::{AudioPreset, MeetingId, MeetingStatus};
    use tmee_store::Library;

    use super::super::live_view::LiveHandle;
    use super::super::meeting_jobs::Services;
    use super::super::view::set_live;
    use crate::transcript::TranscriptModel;
    use super::super::meeting_view::test_support::{Engines, add_lines, library, meeting, page, services};
    use super::super::summary_jobs::test_support::{answers, wait, with_ai};
    use super::{AssistState, cancel, earlier, forget, start, state, stop_all};

    /// A meeting that is being recorded, two lines into it, and a window to run in.
    fn recording<'a>(cx: &'a mut TestAppContext, lib: &Library, s: Services) -> (MeetingId, &'a mut VisualTestContext) {
        let id = meeting(lib, MeetingStatus::Recording);
        add_lines(lib, &id, 2);
        cx.update(|cx| cx.set_global(s));
        let (_, cx) = page(cx, lib, &id, &Arc::default());
        (id, cx)
    }

    /// Services whose provider answers with these models, one after the other; the test keeps
    /// them to see what they were asked.
    fn with_models(models: &[Arc<FakeModel>]) -> Services {
        let backend = Arc::new(crate::ai::test_support::FakeAi::default());
        *backend.next.lock().unwrap() = models.iter().cloned().map(Ok).collect();
        let mut s = with_ai(Vec::new());
        s.ai = crate::ai::test_support::ai(&backend);
        s
    }

    fn state_of(id: &MeetingId, helper: Helper, cx: &mut VisualTestContext) -> Option<AssistState> {
        cx.update(|_, cx| state(id, helper, cx))
    }

    fn writing(text: &str) -> Option<AssistState> {
        Some(AssistState::Writing(text.into()))
    }

    /// What a helper wrote, as far as these tests tell one help from another.
    fn written(id: &MeetingId, helper: Helper, cx: &mut VisualTestContext) -> Option<String> {
        match state_of(id, helper, cx) {
            Some(AssistState::Done(Help { body, .. })) => Some(body),
            _ => None,
        }
    }

    #[gpui_kit::test]
    fn help_is_kept_until_it_is_asked_for_again_and_nothing_is_stored(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, cx) = recording(cx, &lib, with_ai(vec![answers("They talk about the release."), answers("Now about the budget.")]));
        assert_eq!(state_of(&id, Helper::CatchUp, cx), None);
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        assert_eq!(state_of(&id, Helper::CatchUp, cx), writing(""));
        wait(cx, "the help", |cx| written(&id, Helper::CatchUp, cx).is_some());
        let last = lib.segments(&id).unwrap().last().unwrap().end_ms;
        let help = Help { body: "They talk about the release.".into(), provider: "Fake".into(), model: "fake-1".into(), until_ms: last };
        assert_eq!(state_of(&id, Helper::CatchUp, cx), Some(AssistState::Done(help)));
        assert_eq!(state_of(&id, Helper::Terms, cx), None, "each helper has its own");
        assert!(lib.answers(&id).unwrap().is_empty() && lib.summaries(&id).unwrap().is_empty());

        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        assert_eq!(state_of(&id, Helper::CatchUp, cx), writing(""));
        wait(cx, "the next help", |cx| written(&id, Helper::CatchUp, cx).is_some());
        assert_eq!(written(&id, Helper::CatchUp, cx).as_deref(), Some("Now about the budget."));
    }

    #[gpui_kit::test]
    fn a_helper_writes_one_help_at_a_time_and_the_helpers_do_not_wait_for_each_other(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, cx) = recording(cx, &lib, with_ai(vec![Ok(FakeModel::answering(&["half"]).hanging()), answers("**SLA**: what is promised.")]));
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        wait(cx, "some text", |cx| state_of(&id, Helper::CatchUp, cx) == writing("half"));
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        assert_eq!(state_of(&id, Helper::CatchUp, cx), writing("half"), "the second click starts nothing");
        cx.update(|_, cx| start(&lib, &id, Helper::Terms, cx));
        wait(cx, "the terms", |cx| written(&id, Helper::Terms, cx).is_some());
        assert_eq!(state_of(&id, Helper::CatchUp, cx), writing("half"));
        cx.update(|_, cx| stop_all(cx));
    }

    #[gpui_kit::test]
    fn a_failure_stays_until_the_helper_is_asked_again(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let no_credit = AiError::Quota("No credit.".into());
        let (id, cx) = recording(cx, &lib, with_ai(vec![Ok(FakeModel::answering(&["half"]).failing(no_credit.clone())), answers("whole")]));
        cx.update(|_, cx| start(&lib, &id, Helper::Questions, cx));
        wait(cx, "the failure", |cx| state_of(&id, Helper::Questions, cx) == Some(AssistState::Failed(no_credit.clone())));
        // Stopping is for what is being written.
        cx.update(|_, cx| cancel(&id, Helper::Questions, cx));
        assert_eq!(state_of(&id, Helper::Questions, cx), Some(AssistState::Failed(no_credit)));
        cx.update(|_, cx| start(&lib, &id, Helper::Questions, cx));
        wait(cx, "the help", |cx| written(&id, Helper::Questions, cx).is_some());
        assert_eq!(written(&id, Helper::Questions, cx).as_deref(), Some("whole"));
    }

    #[gpui_kit::test]
    fn stopping_shows_what_was_written_before(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let s = with_ai(vec![Ok(FakeModel::answering(&["half"]).hanging()), answers("first"), Ok(FakeModel::answering(&["more"]).hanging()), Ok(FakeModel::answering(&["again"]).hanging())]);
        let (id, cx) = recording(cx, &lib, s);
        // Nothing was written before: stopping leaves nothing.
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        wait(cx, "some text", |cx| state_of(&id, Helper::CatchUp, cx) == writing("half"));
        cx.update(|_, cx| cancel(&id, Helper::CatchUp, cx));
        assert_eq!(state_of(&id, Helper::CatchUp, cx), None);

        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        wait(cx, "the help", |cx| written(&id, Helper::CatchUp, cx).is_some());
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        wait(cx, "more text", |cx| state_of(&id, Helper::CatchUp, cx) == writing("more"));
        cx.update(|_, cx| cancel(&id, Helper::CatchUp, cx));
        assert_eq!(written(&id, Helper::CatchUp, cx).as_deref(), Some("first"));
        // At once again: the end of the stopped thread is not the end of the new help.
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        let mut polls = 0;
        wait(cx, "the stopped thread's end", |cx| {
            polls += 1;
            assert!(matches!(state_of(&id, Helper::CatchUp, cx), Some(AssistState::Writing(_))));
            polls > 20
        });
        assert_eq!(state_of(&id, Helper::CatchUp, cx), writing("again"));
        // And once more, what was written before that is still the first help,
        cx.update(|_, cx| cancel(&id, Helper::CatchUp, cx));
        assert_eq!(written(&id, Helper::CatchUp, cx).as_deref(), Some("first"));
        // also when the stopped thread has ended.
        let mut polls = 0;
        wait(cx, "the stopped thread's end", |cx| {
            polls += 1;
            assert_eq!(written(&id, Helper::CatchUp, cx).as_deref(), Some("first"));
            polls > 20
        });
    }

    #[gpui_kit::test]
    fn a_helper_that_something_else_stopped_is_as_it_was_before(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let stopped = || Ok(FakeModel::answering(&["half"]).failing(AiError::Cancelled));
        let (id, cx) = recording(cx, &lib, with_ai(vec![stopped(), answers("first"), stopped()]));
        // Nothing was written before: it is as if it was never asked, and no failure.
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        assert_eq!(state_of(&id, Helper::CatchUp, cx), writing(""));
        wait(cx, "its end", |cx| state_of(&id, Helper::CatchUp, cx).is_none());
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        wait(cx, "the help", |cx| written(&id, Helper::CatchUp, cx).is_some());
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        assert_eq!(state_of(&id, Helper::CatchUp, cx), writing(""));
        wait(cx, "its end", |cx| written(&id, Helper::CatchUp, cx).as_deref() == Some("first"));
        assert_eq!(cx.update(|_, cx| earlier(&id, Helper::CatchUp, cx)), None);
    }

    #[gpui_kit::test]
    fn the_window_forgets_the_help_when_it_is_told_that_the_recording_ended(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, cx) = recording(cx, &lib, with_ai(vec![answers("first")]));
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        wait(cx, "the help", |cx| written(&id, Helper::CatchUp, cx).is_some());
        // The recording goes on, e.g. with another way to send it actions.
        let model = cx.new(|_| TranscriptModel::new(AudioPreset::SystemAndMic));
        let handle = LiveHandle { meeting: id.clone(), model, actions: crossbeam_channel::unbounded().0 };
        cx.update(|_, cx| set_live(Some(handle), cx));
        assert_eq!(written(&id, Helper::CatchUp, cx).as_deref(), Some("first"));
        cx.update(|_, cx| set_live(None, cx));
        assert_eq!(state_of(&id, Helper::CatchUp, cx), None);
    }

    #[gpui_kit::test]
    fn a_failure_keeps_what_was_written_before_for_a_stop_later(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let down = AiError::Network("Down.".into());
        let s = with_ai(vec![answers("first"), Err(down.clone()), Ok(FakeModel::answering(&["more"]).hanging())]);
        let (id, cx) = recording(cx, &lib, s);
        cx.update(|_, cx| start(&lib, &id, Helper::Terms, cx));
        wait(cx, "the help", |cx| written(&id, Helper::Terms, cx).is_some());
        assert_eq!(cx.update(|_, cx| earlier(&id, Helper::Terms, cx)), None, "it is what is shown");
        cx.update(|_, cx| start(&lib, &id, Helper::Terms, cx));
        wait(cx, "the failure", |cx| state_of(&id, Helper::Terms, cx) == Some(AssistState::Failed(down.clone())));
        // The help of before can still be read beside the failure, by this helper of this meeting.
        assert_eq!(cx.update(|_, cx| earlier(&id, Helper::Terms, cx)).map(|h| h.body).as_deref(), Some("first"));
        assert_eq!(cx.update(|_, cx| (earlier(&id, Helper::CatchUp, cx), earlier(&MeetingId::new(), Helper::Terms, cx))), (None, None));
        cx.update(|_, cx| start(&lib, &id, Helper::Terms, cx));
        wait(cx, "more text", |cx| state_of(&id, Helper::Terms, cx) == writing("more"));
        assert_eq!(cx.update(|_, cx| earlier(&id, Helper::Terms, cx)), None, "what is being written takes its place");
        cx.update(|_, cx| cancel(&id, Helper::Terms, cx));
        assert_eq!(written(&id, Helper::Terms, cx).as_deref(), Some("first"));
    }

    #[gpui_kit::test]
    fn the_end_of_the_recording_and_another_recording_forget_the_help(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let s = with_ai(vec![answers("first"), Ok(FakeModel::answering(&["half"]).hanging()), answers("second"), answers("third")]);
        let (id, cx) = recording(cx, &lib, s);
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        wait(cx, "the help", |cx| written(&id, Helper::CatchUp, cx).is_some());
        cx.update(|_, cx| start(&lib, &id, Helper::Terms, cx));
        wait(cx, "some text", |cx| state_of(&id, Helper::Terms, cx) == writing("half"));
        cx.update(|_, cx| forget(cx));
        assert_eq!((state_of(&id, Helper::CatchUp, cx), state_of(&id, Helper::Terms, cx)), (None, None));
        cx.update(|_, cx| forget(cx));

        // The next recording starts with nothing, and its help is not the earlier meeting's.
        let next = meeting(&lib, MeetingStatus::Recording);
        add_lines(&lib, &next, 1);
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        wait(cx, "the help", |cx| written(&id, Helper::CatchUp, cx).is_some());
        assert_eq!(state_of(&next, Helper::CatchUp, cx), None);
        cx.update(|_, cx| start(&lib, &next, Helper::Terms, cx));
        wait(cx, "the help", |cx| written(&next, Helper::Terms, cx).is_some());
        assert_eq!((state_of(&id, Helper::CatchUp, cx), state_of(&next, Helper::CatchUp, cx)), (None, None));
        assert_eq!(written(&next, Helper::Terms, cx).as_deref(), Some("third"));
    }

    #[gpui_kit::test]
    fn quitting_stops_the_helpers(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, cx) = recording(cx, &lib, with_ai(vec![Ok(FakeModel::answering(&["half"]).hanging())]));
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        cx.update(|_, cx| stop_all(cx));
        assert_eq!(state_of(&id, Helper::CatchUp, cx), None);
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        assert_eq!(state_of(&id, Helper::CatchUp, cx), None);
    }

    #[gpui_kit::test]
    fn without_a_provider_it_says_what_to_choose(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let (id, cx) = recording(cx, &lib, services(&Arc::<Engines>::default()));
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        assert!(matches!(state_of(&id, Helper::CatchUp, cx), Some(AssistState::Failed(AiError::NotConfigured(m))) if m.contains("Settings")));
    }

    #[gpui_kit::test]
    fn the_provider_chosen_for_the_assistant_writes_the_help_for_this_user(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let backend = Arc::new(crate::ai::test_support::FakeAi::default());
        let model = Arc::new(FakeModel::answering(&["ok"]));
        backend.next.lock().unwrap().push(Ok(model.clone()));
        let mut s = with_ai(Vec::new());
        s.ai = crate::ai::test_support::ai(&backend);
        let mut other = s.settings.ai.providers[0].clone();
        other.id = "other".into();
        s.settings.ai.providers.push(other);
        s.settings.ai.assist_provider = Some("other".into());
        s.settings.user_language = Some("de".into());
        s.settings.ai.user_name = Some("Alex".into());
        let (id, cx) = recording(cx, &lib, s);
        cx.update(|_, cx| start(&lib, &id, Helper::Questions, cx));
        wait(cx, "the help", |cx| written(&id, Helper::Questions, cx).is_some());
        let built: Vec<String> = backend.built.lock().unwrap().iter().map(|(p, _)| p.id.clone()).collect();
        assert_eq!(built, ["other"]);
        let system = model.requests.lock().unwrap()[0].system.clone();
        assert!(system.contains("(BCP 47 tag): de.") && system.contains("The reader is Alex") && system.contains("suggest at most three questions"), "{system}");
    }

    #[gpui_kit::test]
    fn without_a_language_of_their_own_the_user_reads_the_one_of_their_mac(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let model = Arc::new(FakeModel::answering(&["ok"]));
        let s = with_models(std::slice::from_ref(&model));
        assert_eq!((s.settings.user_language.as_deref(), s.live.preferred_language().as_str()), (None, "zh-Hans"));
        let (id, cx) = recording(cx, &lib, s);
        cx.update(|_, cx| start(&lib, &id, Helper::CatchUp, cx));
        wait(cx, "the help", |cx| written(&id, Helper::CatchUp, cx).is_some());
        let system = model.requests.lock().unwrap()[0].system.clone();
        assert!(system.contains("(BCP 47 tag): zh-Hans."), "{system}");
    }

    #[gpui_kit::test]
    fn a_helper_that_nobody_waits_for_stops_asking_its_model(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let models: Vec<_> = (0..5).map(|_| Arc::new(FakeModel::answering(&["half"]).hanging())).collect();
        let (id, cx) = recording(cx, &lib, with_models(&models));
        let mut asked = 0;
        let mut ask = |meeting: &MeetingId, helper, cx: &mut VisualTestContext| {
            cx.update(|_, cx| start(&lib, meeting, helper, cx));
            wait(cx, "some text", |cx| state_of(meeting, helper, cx) == writing("half"));
            asked += 1;
            models[asked - 1].clone()
        };
        let let_go = |model: &FakeModel, cx: &mut VisualTestContext| wait(cx, "the model to be let go", |_| model.cancelled.load(Ordering::SeqCst));
        // Stop,
        let model = ask(&id, Helper::CatchUp, cx);
        assert!(!model.cancelled.load(Ordering::SeqCst));
        cx.update(|_, cx| cancel(&id, Helper::CatchUp, cx));
        let_go(&model, cx);
        // the end of the recording,
        let model = ask(&id, Helper::Terms, cx);
        cx.update(|_, cx| forget(cx));
        let_go(&model, cx);
        // another recording,
        let model = ask(&id, Helper::Terms, cx);
        let next = meeting(&lib, MeetingStatus::Recording);
        add_lines(&lib, &next, 1);
        let last = ask(&next, Helper::CatchUp, cx);
        let_go(&model, cx);
        assert!(!last.cancelled.load(Ordering::SeqCst));
        // and quitting.
        cx.update(|_, cx| stop_all(cx));
        let_go(&last, cx);
    }
}
