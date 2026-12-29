//! Transcribing, translating and reviewing a saved meeting in the background, for its page.
//!
//! The jobs belong to the app, not to the page: they go on when the page is left, at most one runs
//! per meeting, and pages observe `Jobs` to reload when one changes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::*;
use tmee_ai::Cancel;
use tmee_core::live::translate_missing;
use tmee_core::transcribe::transcribe_meeting;
use tmee_model::MeetingId;
use tmee_model::live::Translator;
use tmee_store::{Library, Meeting};

use super::review_models::{Progress, Whisper};
use crate::app_state::{LiveFactory, translation_target};
use crate::ai::Ai;
use crate::l10n::tr;
use crate::settings::Settings;
use crate::translation;

/// How often the page hears how far a download is.
const POLL: Duration = Duration::from_millis(100);

/// What transcribing and translating need. `library_window::set_services` replaces it; it is read
/// each time a job starts.
#[derive(Clone)]
pub struct Services {
    pub live: Arc<dyn LiveFactory>,
    /// The current settings: meeting language, user language, translation on or off, AI provider.
    pub settings: Settings,
    /// What summaries are written with.
    pub ai: Ai,
}

impl Global for Services {}

/// The language to transcribe the meeting in (its own, else the current setting) and the one to
/// translate it to: its own target, so one transcript never mixes two, else the current one.
/// `None`: translation is off or not needed.
pub(super) fn languages(m: &Meeting, s: &Services) -> (String, Option<String>) {
    let from = m.language.clone().unwrap_or_else(|| s.settings.meeting_language.clone());
    let to = translation_target(&s.settings, m.translate_to.as_deref(), &*s.live, &from);
    (from, to)
}

/// What a running job is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Work {
    /// Installing the speech model if it is missing.
    Preparing,
    Separating,
    /// Writing the transcript again with this Whisper.
    Refining(Whisper),
    Restoring,
    Transcribing,
    Translating,
}

/// What a note is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum About {
    Transcription,
    Translation,
    /// A translation language to download: System Settings can fix it.
    TranslationLanguage,
    /// The provider chosen for translation cannot translate: Tmee's settings can fix it.
    TranslationProvider,
}

/// What the last job left to tell the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Note {
    pub text: String,
    pub about: About,
}

enum Job {
    /// With what stops it, when it can be stopped.
    Running(Work, Option<Cancel>),
    Done(Note),
}

/// The jobs running for meetings, and the notes of finished ones.
#[derive(Default)]
pub(super) struct Jobs(HashMap<MeetingId, Job>);

impl Global for Jobs {}

pub(super) fn running(id: &MeetingId, cx: &App) -> Option<Work> {
    match cx.try_global::<Jobs>()?.0.get(id)? {
        Job::Running(w, _) => Some(*w),
        Job::Done(_) => None,
    }
}

/// Whether the job running for the meeting can be stopped.
pub(super) fn can_cancel(id: &MeetingId, cx: &App) -> bool {
    matches!(cx.try_global::<Jobs>().and_then(|j| j.0.get(id)), Some(Job::Running(_, Some(_))))
}

/// Stops the job running for the meeting, if it can be stopped. The job ends by itself a moment
/// later and leaves no note.
pub(super) fn cancel(id: &MeetingId, cx: &App) {
    if let Some(Job::Running(_, Some(cancel))) = cx.try_global::<Jobs>().and_then(|j| j.0.get(id)) {
        cancel.cancel();
    }
}

/// Quitting: stops what can be stopped without waiting for it, so that no program of a review
/// goes on by itself.
pub fn stop_all(cx: &App) {
    for job in cx.try_global::<Jobs>().iter().flat_map(|j| j.0.values()) {
        if let Job::Running(_, Some(cancel)) = job {
            cancel.cancel();
        }
    }
}

/// How far the downloads of running jobs are. Apart from `Jobs`, because a page reads its meeting
/// again when that changes, and this changes ten times a second.
#[derive(Default)]
pub(super) struct Downloads(HashMap<MeetingId, Progress>);

impl Global for Downloads {}

/// How far the download is that the meeting's job waits for, if it waits for one.
pub(super) fn downloading(id: &MeetingId, cx: &App) -> Option<Progress> {
    cx.try_global::<Downloads>()?.0.get(id).copied()
}

fn set_downloading(id: &MeetingId, progress: Option<Progress>, cx: &mut App) {
    if downloading(id, cx) == progress {
        return;
    }
    let all = &mut cx.default_global::<Downloads>().0;
    match progress {
        Some(p) => all.insert(id.clone(), p),
        None => all.remove(id),
    };
}

pub(super) fn note(id: &MeetingId, cx: &App) -> Option<Note> {
    match cx.try_global::<Jobs>()?.0.get(id)? {
        Job::Running(..) => None,
        Job::Done(n) => Some(n.clone()),
    }
}

/// Forgets what the last translation reported, once nothing is left to translate.
pub(super) fn clear_translation_note(id: &MeetingId, cx: &mut App) {
    if note(id, cx).is_some_and(|n| n.about != About::Transcription) {
        finish_job(id, None, cx);
    }
}

/// Whether the meeting's transcript should be translated with the current settings.
pub(super) fn wants_translation(m: &Meeting, cx: &App) -> bool {
    cx.try_global::<Services>().is_some_and(|s| languages(m, s).1.is_some())
}

fn set_working(id: &MeetingId, work: Work, cx: &mut App) {
    cx.default_global::<Jobs>().0.insert(id.clone(), Job::Running(work, None));
}

fn finish_job(id: &MeetingId, note: Option<Note>, cx: &mut App) {
    let jobs = &mut cx.default_global::<Jobs>().0;
    match note {
        Some(n) => jobs.insert(id.clone(), Job::Done(n)),
        None => jobs.remove(id),
    };
}

/// Transcribes a saved meeting in the background, then translates it if wanted. Does nothing while
/// another job runs for this meeting.
pub(super) fn start_transcription(lib: &Library, id: &MeetingId, cx: &mut App) {
    if running(id, cx).is_some() {
        return;
    }
    let Some(services) = cx.try_global::<Services>().cloned() else { return };
    let failed = |e: String| Note { text: trf!("Couldn't transcribe this recording: {error}", error = e), about: About::Transcription };
    let meeting = match lib.meeting(id) {
        Ok(m) => m,
        Err(e) => return finish_job(id, Some(failed(e.to_string())), cx),
    };
    let (locale, to) = languages(&meeting, &services);
    let stt = services.live.stt();
    set_working(id, Work::Preparing, cx);
    let (lib, id) = (lib.clone(), id.clone());
    cx.spawn(async move |cx| {
        let prepare = cx.background_spawn({
            let (stt, locale) = (stt.clone(), locale.clone());
            async move { stt.prepare(&locale, &mut |_| {}) }
        });
        let mut result = prepare.await.map(|()| 0);
        if result.is_ok() {
            cx.update(|cx| set_working(&id, Work::Transcribing, cx));
            // Translated by the next job, so the transcript shows as soon as it exists.
            let transcribe = cx.background_spawn({
                let (lib, id) = (lib.clone(), id.clone());
                async move {
                    if meeting.language.is_none() {
                        // `transcribe_meeting` keeps the target language it finds.
                        lib.set_meeting_languages(&id, &locale, to.as_deref()).map_err(|e| e.to_string())?;
                    }
                    transcribe_meeting(&lib, &id, &*stt, &locale, None)
                }
            });
            result = transcribe.await;
        }
        cx.update(|cx| {
            let note = match result {
                Ok(0) => {
                    let kept = lib.segments(&id).is_ok_and(|s| !s.is_empty());
                    let text = if kept { tr("No speech was found, so the current transcript was kept.") } else { tr("No speech was found in this recording.") };
                    Some(Note { text: text.into(), about: About::Transcription })
                }
                Ok(_) => None,
                Err(e) => Some(failed(e)),
            };
            let transcribed = note.is_none();
            finish_job(&id, note, cx);
            if transcribed {
                start_translation(&lib, &id, cx);
            }
        });
    })
    .detach();
}

/// Translates the meeting's untranslated lines in the background when translation is on and
/// needed. Does nothing while another job runs for this meeting.
pub(super) fn start_translation(lib: &Library, id: &MeetingId, cx: &mut App) {
    if running(id, cx).is_some() {
        return;
    }
    let Some(services) = cx.try_global::<Services>().cloned() else { return };
    let Ok(meeting) = lib.meeting(id) else { return };
    let (from, Some(to)) = languages(&meeting, &services) else { return };
    set_working(id, Work::Translating, cx);
    let (lib, id) = (lib.clone(), id.clone());
    cx.spawn(async move |cx| {
        let translate = cx.background_spawn({
            let id = id.clone();
            async move { translate(&lib, &meeting, &id, &services, &from, &to) }
        });
        let result = translate.await;
        cx.update(|cx| finish_job(&id, result.err(), cx));
    })
    .detach();
}

/// A translator that remembers why its first sentence failed.
struct Watched {
    translator: Arc<dyn Translator>,
    first_error: Mutex<Option<String>>,
}

impl Translator for Watched {
    fn translate(&self, text: &str) -> Result<String, String> {
        self.translator.translate(text).inspect_err(|e| {
            self.first_error.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(|| e.clone());
        })
    }

    fn is_unavailable(&self) -> bool {
        self.translator.is_unavailable()
    }
}

/// Blocking, and the Translation framework hangs on the main thread.
fn translate(lib: &Library, m: &Meeting, id: &MeetingId, s: &Services, from: &str, to: &str) -> Result<(), Note> {
    let failed = |e: tmee_store::Error| Note { text: trf!("Couldn't translate this transcript: {error}", error = e), about: About::Translation };
    // What can be done about a translator that cannot be made, or that translates nothing.
    let about = if s.settings.ai.translation_provider().is_some() { About::TranslationProvider } else { About::TranslationLanguage };
    let context = lib.folder_context(&m.folder).map_err(failed)?;
    let translator = translation::translator(&*s.live, &s.ai, &s.settings.ai, &context, from, to).map_err(|text| Note { text, about })?;
    let translator = Watched { translator, first_error: Mutex::default() };
    if m.translate_to.as_deref() != Some(to) {
        lib.set_meeting_languages(id, from, Some(to)).map_err(failed)?;
    }
    let filled = translate_missing(lib, id, &translator).map_err(failed)?;
    if filled == 0 && lib.segments(id).map_err(failed)?.iter().any(|s| s.translation.is_none()) {
        // A provider says what to fix; what macOS says about a sentence helps nobody.
        let why = translator.first_error.into_inner().unwrap_or_else(|p| p.into_inner()).filter(|_| about == About::TranslationProvider);
        return Err(match why {
            Some(text) => Note { text, about },
            None => Note { text: tr("Couldn't translate this transcript.").into(), about: About::Translation },
        });
    }
    lib.write_transcript_json(id).map_err(failed)
}

/// Stopped meetings still being encoded or whose live transcript is still being written: no job may
/// touch their segments yet.
#[derive(Default)]
pub(super) struct Finishing(Vec<MeetingId>);

impl Global for Finishing {}

/// Returns the meetings that are finished now. Pages observe `Finishing`, so it is touched only
/// when it changes.
pub(super) fn set_finishing(meetings: Vec<MeetingId>, cx: &mut App) -> Vec<MeetingId> {
    let before = cx.try_global::<Finishing>().map_or(&[][..], |f| &f.0);
    if before == meetings {
        return Vec::new();
    }
    let finished = before.iter().filter(|m| !meetings.contains(m)).cloned().collect();
    cx.set_global(Finishing(meetings));
    finished
}

pub(crate) fn is_finishing(id: &MeetingId, cx: &App) -> bool {
    cx.try_global::<Finishing>().is_some_and(|f| f.0.contains(id))
}

/// The local second pass over a recording. The app's downloads programs and models and runs them;
/// tests have their own.
pub(crate) trait Reviewer: Send + Sync {
    /// Installs what is missing and returns where it is, as `review_models::prepare`.
    fn prepare(&self, whisper: Option<Whisper>, cancel: &Cancel, progress: &mut dyn FnMut(Progress)) -> Result<PathBuf, String>;
    /// Rewrites the transcript with `whisper`, or names its speakers, as `review::run`.
    fn run(&self, lib: &Library, id: &MeetingId, root: &Path, whisper: Option<Whisper>, locale: &str, cancel: &Cancel) -> Result<(), String>;
}

struct LocalReview;

impl Reviewer for LocalReview {
    fn prepare(&self, whisper: Option<Whisper>, cancel: &Cancel, progress: &mut dyn FnMut(Progress)) -> Result<PathBuf, String> {
        super::review_models::prepare(whisper, cancel, progress)
    }
    fn run(&self, lib: &Library, id: &MeetingId, root: &Path, whisper: Option<Whisper>, locale: &str, cancel: &Cancel) -> Result<(), String> {
        // Tmee itself listens to the speakers it told apart (`crate::voiceprints`).
        let helper = std::env::current_exe().ok();
        super::review::run(lib, id, root, whisper, locale, helper.as_deref(), cancel)
    }
}

/// What reviews instead of `LocalReview`.
struct ReviewWith(Arc<dyn Reviewer>);

impl Global for ReviewWith {}

#[cfg(test)]
pub(crate) fn set_reviewer(reviewer: Arc<dyn Reviewer>, cx: &mut App) {
    cx.set_global(ReviewWith(reviewer));
}

/// Identifies the speakers of a saved meeting, refines its transcript with Whisper or puts the
/// transcript from before the last review back (`work`). The first two may download a lot first,
/// and can be stopped with `cancel`. `automatic`: the meeting was just recorded, so it is
/// summarized afterwards if the user wants that.
pub(super) fn start_review(lib: &Library, id: &MeetingId, work: Work, automatic: bool, cx: &mut App) {
    if running(id, cx).is_some() || is_finishing(id, cx) {
        return;
    }
    let Some(services) = cx.try_global::<Services>() else { return };
    let Ok(m) = lib.meeting(id) else { return };
    let (locale, _) = languages(&m, services);
    let (lib, id) = (lib.clone(), id.clone());
    let whisper = match work {
        Work::Refining(model) => Some(model),
        _ => None,
    };
    let done = {
        let (lib, id) = (lib.clone(), id.clone());
        move |result: Result<(), String>, cancelled: bool, cx: &mut App| {
            let translate = whisper.is_some() && result.is_ok();
            set_downloading(&id, None, cx);
            // Whoever cancelled it knows why it stopped.
            let note = result.err().filter(|_| !cancelled).map(|text| Note { text, about: About::Transcription });
            finish_job(&id, note, cx);
            if automatic {
                super::summary_jobs::saved(&lib, &id, cx);
            }
            if translate {
                start_translation(&lib, &id, cx);
            }
        }
    };
    if work == Work::Restoring {
        set_working(&id, work, cx);
        let (db, key) = (lib.clone(), id.clone());
        cx.spawn(async move |cx| {
            let result = cx.background_spawn(async move { db.restore_previous(&key).map_err(|e| e.to_string()) }).await;
            cx.update(|cx| done(result, false, cx));
        })
        .detach();
        return;
    }
    let reviewer = cx.try_global::<ReviewWith>().map_or_else(|| Arc::new(LocalReview) as Arc<dyn Reviewer>, |r| r.0.clone());
    let cancel = Cancel::default();
    cx.default_global::<Jobs>().0.insert(id.clone(), Job::Running(Work::Preparing, Some(cancel.clone())));
    // What the worker is at: the download, then (`None`) the review itself.
    let at = Arc::new(Mutex::new(Some(None::<Progress>)));
    // A thread of its own: a first run downloads for minutes and a review takes as long.
    let worker = std::thread::spawn({
        let (lib, id, cancel, at) = (lib.clone(), id.clone(), cancel.clone(), at.clone());
        move || {
            let tell = |now| *at.lock().unwrap_or_else(|p| p.into_inner()) = now;
            let root = reviewer.prepare(whisper, &cancel, &mut |p| tell(Some(Some(p))))?;
            tell(None);
            reviewer.run(&lib, &id, &root, whisper, &locale, &cancel)
        }
    });
    cx.spawn(async move |cx| {
        let mut preparing = true;
        while !worker.is_finished() {
            cx.background_executor().timer(POLL).await;
            let now = *at.lock().unwrap_or_else(|p| p.into_inner());
            cx.update(|cx| {
                set_downloading(&id, now.flatten(), cx);
                if now.is_none() && std::mem::take(&mut preparing) {
                    cx.default_global::<Jobs>().0.insert(id.clone(), Job::Running(work, Some(cancel.clone())));
                }
            });
        }
        let result = worker.join().unwrap_or_else(|_| Err(tr("The review stopped unexpectedly.").into()));
        cx.update(|cx| done(result, cancel.is_cancelled(), cx));
    })
    .detach();
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::atomic::{AtomicU8, Ordering};

    use super::super::review_models::CANCELLED;
    use super::*;

    /// A review that downloads and works only as far as a test lets it.
    #[derive(Default)]
    pub struct FakeReview {
        /// What the download reports before it waits.
        pub reports: Vec<Progress>,
        /// Why the download fails, when it does.
        pub broken: Option<String>,
        /// 1: the download may end. 2: the review itself may end, too.
        pub allowed: AtomicU8,
        /// How often a review ran to its end.
        pub reviewed: AtomicU8,
        /// What each download and each review was for: speakers (`None`) or a Whisper model.
        pub asked: Mutex<Vec<Option<Whisper>>>,
    }

    impl FakeReview {
        fn wait(&self, stage: u8, cancel: &Cancel) -> Result<(), String> {
            while self.allowed.load(Ordering::SeqCst) < stage {
                if cancel.is_cancelled() {
                    return Err(CANCELLED.into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(())
        }
    }

    impl Reviewer for FakeReview {
        fn prepare(&self, whisper: Option<Whisper>, cancel: &Cancel, progress: &mut dyn FnMut(Progress)) -> Result<PathBuf, String> {
            self.asked.lock().unwrap().push(whisper);
            self.reports.iter().for_each(|p| progress(*p));
            self.wait(1, cancel)?;
            self.broken.clone().map_or(Ok(PathBuf::new()), Err)
        }
        fn run(&self, _: &Library, _: &MeetingId, _: &Path, whisper: Option<Whisper>, _: &str, cancel: &Cancel) -> Result<(), String> {
            self.asked.lock().unwrap().push(whisper);
            self.wait(2, cancel)?;
            self.reviewed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }
}
