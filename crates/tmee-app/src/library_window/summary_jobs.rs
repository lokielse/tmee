//! Summarizing meetings in the background.
//!
//! Like `meeting_jobs`, the jobs belong to the app, not to a page: they go on when the page is
//! left, and views observe `SummaryJobs`. Each runs on a thread of its own, because a model may
//! take minutes; at most `MAX_RUNNING` run at once and the others wait in line.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::*;
use tmee_ai::{AiError, Cancel, SummaryOptions, summarize};
use tmee_model::{MeetingId, TemplateId};
use tmee_store::{Library, Summary};

use super::meeting_jobs::Services;

const MAX_RUNNING: usize = 2;
/// How often written text reaches the page.
const POLL: Duration = Duration::from_millis(100);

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
}

#[derive(Default)]
pub(super) struct SummaryJobs {
    jobs: HashMap<MeetingId, Job>,
    line: VecDeque<MeetingId>,
    /// Threads, also those of stopped jobs until they end.
    running: usize,
    last_seq: u64,
}

impl Global for SummaryJobs {}

pub(super) fn state(id: &MeetingId, cx: &App) -> Option<SummaryState> {
    Some(cx.try_global::<SummaryJobs>()?.jobs.get(id)?.state.clone())
}

/// Summarizes the meeting's transcript with the chosen provider. `template`: see
/// `SummaryOptions::template`. Does nothing while a summary of this meeting is being written.
pub(super) fn start(lib: &Library, id: &MeetingId, template: Option<TemplateId>, cx: &mut App) {
    if matches!(state(id, cx), Some(SummaryState::Waiting | SummaryState::Writing(_))) {
        return;
    }
    let all = cx.default_global::<SummaryJobs>();
    all.last_seq += 1;
    let job = Job { seq: all.last_seq, lib: lib.clone(), template, cancel: Cancel::default(), state: SummaryState::Waiting };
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

/// Stops every job; does not wait for them.
pub(super) fn cancel_all(cx: &mut App) {
    let all = cx.default_global::<SummaryJobs>();
    all.line.clear();
    for (_, job) in all.jobs.drain() {
        job.cancel.cancel();
    }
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
        job.state = SummaryState::Failed(AiError::NotConfigured("Choose what writes summaries in Settings.".into()));
        return;
    };
    job.state = SummaryState::Writing(SharedString::default());
    let options = SummaryOptions {
        language: services.settings.user_language.clone().unwrap_or_else(|| services.live.preferred_language()),
        user_name: services.settings.ai.user_name.clone(),
        template: job.template.clone(),
    };
    let (seq, lib, cancel) = (job.seq, job.lib.clone(), job.cancel.clone());
    let text = Arc::new(Mutex::new(String::new()));
    let worker = std::thread::spawn({
        let (id, text) = (id.clone(), text.clone());
        move || {
            let model = services.ai.model(&provider)?;
            summarize(&lib, &id, &*model, &options, &cancel, &mut |t| text.lock().unwrap().push_str(t))
        }
    });
    all.running += 1;
    cx.spawn(async move |cx| {
        let mut shown = 0;
        while !worker.is_finished() {
            cx.background_executor().timer(POLL).await;
            let now = {
                let text = text.lock().unwrap();
                (text.len() > shown).then(|| text.clone())
            };
            if let Some(now) = now {
                shown = now.len();
                cx.update(|cx| set_text(&id, seq, now, cx));
            }
        }
        let result = worker.join().unwrap_or_else(|_| Err(AiError::Failed("Something went wrong while summarizing.".into())));
        cx.update(|cx| finish(&id, seq, result, cx));
    })
    .detach();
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
    let all = cx.global_mut::<SummaryJobs>();
    all.running -= 1;
    if let Some(job) = all.jobs.get_mut(id).filter(|j| j.seq == seq) {
        match result {
            Ok(_) | Err(AiError::Cancelled) => {
                all.jobs.remove(id);
            }
            Err(e) => job.state = SummaryState::Failed(e),
        }
    }
    run_next(cx);
}
