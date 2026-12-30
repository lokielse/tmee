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

use super::review::Watch;
use super::review_models::{NOT_INSTALLED, Progress, Whisper};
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

/// A job runs for some meeting.
pub(super) fn any_running(cx: &App) -> bool {
    cx.try_global::<Jobs>().is_some_and(|jobs| jobs.0.values().any(|job| matches!(job, Job::Running(..))))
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

/// Tmee is quitting: no review starts any more.
struct Quitting;

impl Global for Quitting {}

/// Quitting: stops what can be stopped without waiting for it and starts no more, so that no
/// program of a review goes on by itself.
pub fn stop_all(cx: &mut App) {
    cx.set_global(Quitting);
    for job in cx.try_global::<Jobs>().iter().flat_map(|j| j.0.values()) {
        if let Job::Running(_, Some(cancel)) = job {
            cancel.cancel();
        }
    }
}

/// How far a running job is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reached {
    /// It waits for a download.
    Download(Progress),
    /// So many percent of the work itself.
    Percent(u8),
}

/// How far the running jobs are that know it. Apart from `Jobs`, because a page reads its meeting
/// again when that changes, and this changes ten times a second.
#[derive(Default)]
pub(super) struct AllReached(HashMap<MeetingId, Reached>);

impl Global for AllReached {}

/// How far the meeting's job is, when it knows.
pub(super) fn reached(id: &MeetingId, cx: &App) -> Option<Reached> {
    cx.try_global::<AllReached>()?.0.get(id).copied()
}

fn set_reached(id: &MeetingId, now: Option<Reached>, cx: &mut App) {
    if reached(id, cx) == now {
        return;
    }
    let all = &mut cx.default_global::<AllReached>().0;
    match now {
        Some(p) => all.insert(id.clone(), p),
        None => all.remove(id),
    };
}

/// What a refinement could not do, until the transcript is written again. Apart from `Jobs`,
/// because the speakers and the translation follow a refinement, and would take it away.
#[derive(Default)]
struct Unrefined(HashMap<MeetingId, String>);

impl Global for Unrefined {}

fn set_unrefined(id: &MeetingId, text: Option<String>, cx: &mut App) {
    let all = &mut cx.default_global::<Unrefined>().0;
    match text {
        Some(text) => all.insert(id.clone(), text),
        None => all.remove(id),
    };
}

pub(super) fn note(id: &MeetingId, cx: &App) -> Option<Note> {
    match cx.try_global::<Jobs>().and_then(|jobs| jobs.0.get(id)) {
        Some(Job::Running(..)) => None,
        Some(Job::Done(n)) => Some(n.clone()),
        None => cx.try_global::<Unrefined>()?.0.get(id).map(|text| Note { text: text.clone(), about: About::Transcription }),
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
    set_unrefined(id, None, cx);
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
    translation(lib, id, None, cx);
}

/// `auto`: the meeting was just recorded, and this is how it goes on afterwards. Whether the
/// translation started.
fn translation(lib: &Library, id: &MeetingId, auto: Option<Auto>, cx: &mut App) -> bool {
    if running(id, cx).is_some() {
        return false;
    }
    let Some(services) = cx.try_global::<Services>().cloned() else { return false };
    let Ok(meeting) = lib.meeting(id) else { return false };
    let (from, Some(to)) = languages(&meeting, &services) else { return false };
    set_working(id, Work::Translating, cx);
    let (lib, id) = (lib.clone(), id.clone());
    cx.spawn(async move |cx| {
        let translate = cx.background_spawn({
            let (lib, id) = (lib.clone(), id.clone());
            async move { translate(&lib, &meeting, &id, &services, &from, &to) }
        });
        let note = translate.await.err();
        cx.update(|cx| {
            finish_job(&id, note.clone(), cx);
            if let Some(auto) = auto {
                go_on(&lib, &id, Auto { untranslated: note, ..auto }, cx);
            }
        });
    })
    .detach();
    true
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
    /// Installs what is missing, if it may `download`, and returns where it is, as
    /// `review_models::prepare`.
    fn prepare(&self, whisper: Option<Whisper>, download: bool, cancel: &Cancel, progress: &mut dyn FnMut(Progress)) -> Result<PathBuf, String>;
    /// Rewrites the transcript with `whisper`, or names its speakers, as `review::run`, which
    /// also says what is returned.
    fn run(&self, lib: &Library, id: &MeetingId, root: &Path, whisper: Option<Whisper>, locale: &str, watch: Watch<'_>) -> Result<Option<String>, String>;
}

struct LocalReview;

impl Reviewer for LocalReview {
    fn prepare(&self, whisper: Option<Whisper>, download: bool, cancel: &Cancel, progress: &mut dyn FnMut(Progress)) -> Result<PathBuf, String> {
        super::review_models::prepare(whisper, download, cancel, progress)
    }
    fn run(&self, lib: &Library, id: &MeetingId, root: &Path, whisper: Option<Whisper>, locale: &str, watch: Watch<'_>) -> Result<Option<String>, String> {
        // Tmee itself listens to the speakers it told apart (`crate::voiceprints`).
        let helper = std::env::current_exe().ok();
        super::review::run(lib, id, root, whisper, locale, helper.as_deref(), watch)
    }
}

/// What reviews instead of `LocalReview`.
struct ReviewWith(Arc<dyn Reviewer>);

impl Global for ReviewWith {}

#[cfg(test)]
pub(crate) fn set_reviewer(reviewer: Arc<dyn Reviewer>, cx: &mut App) {
    cx.set_global(ReviewWith(reviewer));
}

/// What a meeting that was just recorded gets by itself, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Step {
    Refine,
    Speakers,
    Summary,
}

/// Where a meeting that was just recorded is on that way.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Auto {
    next: Step,
    /// Its transcript was written again on the way: the translation of that is due.
    refined: bool,
    /// Why that translation failed. The speakers follow it, and would take its note away.
    untranslated: Option<Note>,
}

/// A meeting was recorded and saved. One after the other, as far as the settings want it: its
/// transcript is written again with Whisper, its speakers are identified, it is summarized. What
/// was written again is translated right away: telling the speakers apart may take many minutes,
/// and the translation there was before is gone.
pub(super) fn recorded(lib: &Library, id: &MeetingId, cx: &mut App) {
    go_on(lib, id, Auto { next: Step::Refine, refined: false, untranslated: None }, cx);
}

fn go_on(lib: &Library, id: &MeetingId, auto: Auto, cx: &mut App) {
    let settings = cx.try_global::<Services>().map(|s| (s.settings.refine_after_recording, s.settings.identify_speakers));
    if let Some((refine, identify)) = settings {
        // A model that is not installed yet is not fetched for this: the review then ends at once.
        if let Some(model) = refine.filter(|_| auto.next == Step::Refine)
            && review(lib, id, Work::Refining(model), Some(Auto { next: Step::Speakers, ..auto.clone() }), cx)
        {
            return;
        }
        let unnamed = || lib.segments(id).is_ok_and(|lines| !lines.is_empty() && lines.iter().all(|s| s.speaker.is_none()));
        if identify && auto.next <= Step::Speakers && unnamed() {
            if auto.refined && translation(lib, id, Some(Auto { refined: false, ..auto.clone() }), cx) {
                return;
            }
            if review(lib, id, Work::Separating, Some(Auto { next: Step::Summary, ..auto.clone() }), cx) {
                return;
            }
        }
    }
    super::summary_jobs::saved(lib, id, cx);
    if auto.refined {
        start_translation(lib, id, cx);
    } else if auto.untranslated.is_some() && !cx.default_global::<Jobs>().0.contains_key(id) {
        finish_job(id, auto.untranslated, cx);
    }
}

/// Identifies the speakers of a saved meeting, refines its transcript with Whisper or puts the
/// transcript from before the last review back (`work`). The first two may download a lot first,
/// and can be stopped with `cancel`.
pub(super) fn start_review(lib: &Library, id: &MeetingId, work: Work, cx: &mut App) {
    review(lib, id, work, None, cx);
}

/// `auto`: the meeting was just recorded, and this is how it goes on afterwards. Whether the
/// review started.
fn review(lib: &Library, id: &MeetingId, work: Work, auto: Option<Auto>, cx: &mut App) -> bool {
    if running(id, cx).is_some() || is_finishing(id, cx) || cx.has_global::<Quitting>() {
        return false;
    }
    let Some(services) = cx.try_global::<Services>() else { return false };
    let Ok(m) = lib.meeting(id) else { return false };
    let (locale, _) = languages(&m, services);
    let (lib, id) = (lib.clone(), id.clone());
    let whisper = match work {
        Work::Refining(model) => Some(model),
        _ => None,
    };
    // Nobody asked for this refinement now, so it is not worth a download: speakers have a
    // setting that says how much it fetches.
    let download = !(auto.is_some() && whisper.is_some());
    let done = {
        let (lib, id) = (lib.clone(), id.clone());
        move |result: Result<Option<String>, String>, cancelled: bool, cx: &mut App| {
            let refined = whisper.is_some() && result.is_ok();
            set_reached(&id, None, cx);
            // Whoever cancelled it knows why it stopped, and that a model is not here is no news
            // to whoever did not fetch it.
            let quiet = cancelled || (!download && result.as_ref().is_err_and(|e| e == NOT_INSTALLED));
            let note = match result {
                Ok(unrefined) => {
                    // The names of the speakers change nothing about what was refined.
                    if whisper.is_some() || work == Work::Restoring {
                        set_unrefined(&id, unrefined, cx);
                    }
                    None
                }
                Err(_) if quiet => None,
                // The speakers may follow.
                Err(text) if auto.is_some() && whisper.is_some() => {
                    set_unrefined(&id, Some(text), cx);
                    None
                }
                Err(text) => Some(Note { text, about: About::Transcription }),
            };
            finish_job(&id, note, cx);
            match auto {
                // What was stopped is not followed by more of its kind.
                Some(auto) => go_on(&lib, &id, Auto { next: if cancelled { Step::Summary } else { auto.next }, refined: auto.refined || refined, ..auto }, cx),
                None if refined => start_translation(&lib, &id, cx),
                None => {}
            }
        }
    };
    if work == Work::Restoring {
        set_working(&id, work, cx);
        let (db, key) = (lib.clone(), id.clone());
        cx.spawn(async move |cx| {
            let result = cx.background_spawn(async move { db.restore_previous(&key).map(|()| None).map_err(|e| e.to_string()) }).await;
            cx.update(|cx| done(result, false, cx));
        })
        .detach();
        return true;
    }
    let reviewer = cx.try_global::<ReviewWith>().map_or_else(|| Arc::new(LocalReview) as Arc<dyn Reviewer>, |r| r.0.clone());
    let cancel = Cancel::default();
    cx.default_global::<Jobs>().0.insert(id.clone(), Job::Running(Work::Preparing, Some(cancel.clone())));
    // What the worker is at: whether it is the review itself by now, and how far that is or the
    // download before it.
    let at = Arc::new(Mutex::new((false, None::<Reached>)));
    // A thread of its own: a first run downloads for minutes and a review takes as long.
    let worker = std::thread::spawn({
        let (lib, id, cancel, at) = (lib.clone(), id.clone(), cancel.clone(), at.clone());
        move || {
            let tell = |now| *at.lock().unwrap_or_else(|p| p.into_inner()) = now;
            let root = reviewer.prepare(whisper, download, &cancel, &mut |p| tell((false, Some(Reached::Download(p)))))?;
            tell((true, None));
            // Nothing is no news: some of the work is not counted, and comes first.
            let percent = |p| tell((true, (p > 0).then_some(Reached::Percent(p))));
            reviewer.run(&lib, &id, &root, whisper, &locale, Watch { cancel: &cancel, percent: &percent })
        }
    });
    cx.spawn(async move |cx| {
        let mut preparing = true;
        while !worker.is_finished() {
            cx.background_executor().timer(POLL).await;
            let (reviewing, now) = *at.lock().unwrap_or_else(|p| p.into_inner());
            cx.update(|cx| {
                set_reached(&id, now, cx);
                if reviewing && std::mem::take(&mut preparing) {
                    cx.default_global::<Jobs>().0.insert(id.clone(), Job::Running(work, Some(cancel.clone())));
                }
            });
        }
        let result = worker.join().unwrap_or_else(|_| Err(tr("The review stopped unexpectedly.").into()));
        cx.update(|cx| done(result, cancel.is_cancelled(), cx));
    })
    .detach();
    true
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
        /// How far the review itself says it is before it waits.
        pub percents: Vec<u8>,
        /// Why the download fails, when it does.
        pub broken: Option<String>,
        /// 1: the download may end. 2: the review itself may end, too.
        pub allowed: AtomicU8,
        /// How often a review ran to its end.
        pub reviewed: AtomicU8,
        /// What each download and each review was for: speakers (`None`) or a Whisper model.
        pub asked: Mutex<Vec<Option<Whisper>>>,
        /// Something of it is not installed yet.
        pub missing: bool,
        /// What a refinement could not do.
        pub unrefined: Option<String>,
        /// Whether each `prepare` was allowed to download.
        pub downloads: Mutex<Vec<bool>>,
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
        fn prepare(&self, whisper: Option<Whisper>, download: bool, cancel: &Cancel, progress: &mut dyn FnMut(Progress)) -> Result<PathBuf, String> {
            self.asked.lock().unwrap().push(whisper);
            self.downloads.lock().unwrap().push(download);
            if self.missing && !download {
                return Err(NOT_INSTALLED.into());
            }
            self.reports.iter().for_each(|p| progress(*p));
            self.wait(1, cancel)?;
            self.broken.clone().map_or(Ok(PathBuf::new()), Err)
        }
        fn run(&self, _: &Library, _: &MeetingId, _: &Path, whisper: Option<Whisper>, _: &str, watch: Watch<'_>) -> Result<Option<String>, String> {
            self.asked.lock().unwrap().push(whisper);
            self.percents.iter().for_each(|p| (watch.percent)(*p));
            self.wait(2, watch.cancel)?;
            self.reviewed.fetch_add(1, Ordering::SeqCst);
            Ok(self.unrefined.clone().filter(|_| whisper.is_some()))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use gpui_kit::{TestAppContext, VisualTestContext};
    use tmee_model::live::Speaker;
    use tmee_model::{MeetingId, MeetingStatus};
    use tmee_store::Library;

    use super::super::meeting_view::test_support::{Engines, add_lines, library, meeting, page};
    use super::super::set_finishing;
    use super::super::summary_jobs::test_support::{answers, body, wait, with_ai};
    use super::test_support::FakeReview;
    use super::{About, Note, Quitting, Services, Whisper, Work, cancel, clear_translation_note, finish_job, note, running, set_reviewer, start_review, stop_all};
    use crate::settings::Settings;

    struct T {
        _dir: tempfile::TempDir,
        lib: Library,
        id: MeetingId,
        review: Arc<FakeReview>,
        engines: Arc<Engines>,
    }

    impl T {
        /// What was installed and reviewed so far: speakers (`None`) or a model.
        fn asked(&self) -> Vec<Option<Whisper>> {
            self.review.asked.lock().unwrap().clone()
        }

        fn downloads(&self) -> Vec<bool> {
            self.review.downloads.lock().unwrap().clone()
        }

        fn translators(&self) -> usize {
            self.engines.translators.load(Ordering::SeqCst)
        }

        /// The recording is saved: what the settings want is done with it.
        fn save(&self, cx: &mut VisualTestContext) {
            cx.update(|_, cx| {
                set_finishing(vec![self.id.clone()], &self.lib, cx);
                set_finishing(Vec::new(), &self.lib, cx);
            });
        }

        /// Everything that runs by itself has ended, the summary last.
        fn settle(&self, cx: &mut VisualTestContext) {
            wait(cx, "the summary", |_| body(&self.lib, &self.id).is_some());
            wait(cx, "the jobs to end", |cx| cx.update(|_, cx| running(&self.id, cx)).is_none());
        }
    }

    /// A meeting of `lines` sentences that was just recorded, summarized by itself, with what
    /// reviews it and these settings on top.
    fn recorded(cx: &mut TestAppContext, lines: i64, review: FakeReview, set: impl FnOnce(&mut Settings)) -> (T, &mut VisualTestContext) {
        let (dir, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, lines);
        let (review, engines) = (Arc::new(review), Arc::new(Engines::default()));
        let mut s = with_ai(vec![answers("A summary.")]);
        s.live = engines.clone();
        s.settings.ai.auto_summarize = true;
        set(&mut s.settings);
        cx.update(|cx| {
            cx.set_global(s);
            set_reviewer(review.clone(), cx);
        });
        let (_, cx) = page(cx, &lib, &id, &Arc::default());
        (T { _dir: dir, lib, id, review, engines }, cx)
    }

    /// A review that waits for nothing.
    fn quick() -> FakeReview {
        FakeReview { allowed: 2.into(), ..Default::default() }
    }

    #[gpui_kit::test]
    fn a_new_recording_is_refined_then_its_speakers_are_identified_then_it_is_summarized(cx: &mut TestAppContext) {
        let (t, cx) = recorded(cx, 2, FakeReview { allowed: 1.into(), ..Default::default() }, |s| {
            s.refine_after_recording = Some(Whisper::Turbo);
            s.identify_speakers = true;
        });
        t.save(cx);
        wait(cx, "the refinement", |cx| cx.update(|_, cx| running(&t.id, cx)) == Some(Work::Refining(Whisper::Turbo)));
        // One after the other: neither the speakers nor the summary have started.
        assert_eq!((t.asked(), body(&t.lib, &t.id), t.translators()), (vec![Some(Whisper::Turbo); 2], None, 0));
        t.review.allowed.store(2, Ordering::SeqCst);
        t.settle(cx);
        assert_eq!(t.asked(), [Some(Whisper::Turbo), Some(Whisper::Turbo), None, None]);
        assert_eq!(t.downloads(), [false, true], "no model is fetched for a refinement nobody asked for now");
        assert_eq!(t.review.reviewed.load(Ordering::SeqCst), 2);
        assert_eq!(cx.update(|_, cx| note(&t.id, cx)), None);
        assert_eq!(t.translators(), 1, "a transcript that was written again is translated again");
    }

    /// As `recorded`, with a transcript that was just written again and has no translation, and
    /// these engines.
    fn untranslated(cx: &mut TestAppContext, engines: impl FnOnce(&Arc<FakeReview>) -> Engines) -> (T, &mut VisualTestContext) {
        let (mut t, cx) = recorded(cx, 2, quick(), |s| {
            s.refine_after_recording = Some(Whisper::Turbo);
            s.identify_speakers = true;
        });
        t.engines = Arc::new(engines(&t.review));
        cx.update(|_, cx| cx.global_mut::<Services>().live = t.engines.clone());
        // Last, because the open page translates what it sees missing.
        let mut lines = t.lib.segments(&t.id).unwrap();
        lines.iter_mut().for_each(|s| s.translation = None);
        t.lib.replace_segments(&t.id, &lines).unwrap();
        (t, cx)
    }

    #[gpui_kit::test]
    fn what_was_refined_is_translated_before_the_speakers_are_told_apart(cx: &mut TestAppContext) {
        // From the translation on, a review has to wait again.
        let (t, cx) = untranslated(cx, |review| {
            let review = review.clone();
            Engines { on_translator: Some(Box::new(move || review.allowed.store(1, Ordering::SeqCst))), ..Default::default() }
        });
        t.save(cx);
        wait(cx, "the speakers", |cx| cx.update(|_, cx| running(&t.id, cx)) == Some(Work::Separating));
        assert!(t.lib.segments(&t.id).unwrap().iter().all(|s| s.translation.is_some()), "the translation is there meanwhile");
        assert_eq!(body(&t.lib, &t.id), None, "the summary has the names of the speakers");
        t.review.allowed.store(2, Ordering::SeqCst);
        t.settle(cx);
        assert_eq!((t.asked(), t.translators()), (vec![Some(Whisper::Turbo), Some(Whisper::Turbo), None, None], 1), "translated once");
    }

    #[gpui_kit::test]
    fn why_there_is_no_translation_is_still_said_after_the_speakers(cx: &mut TestAppContext) {
        let (t, cx) = untranslated(cx, |_| Engines { no_translation: true, ..Default::default() });
        t.save(cx);
        t.settle(cx);
        assert_eq!(t.asked().len(), 4, "the speakers are told apart all the same");
        let note = cx.update(|_, cx| note(&t.id, cx)).expect("a note");
        assert_eq!(note.about, About::TranslationLanguage);
    }

    /// Its transcript is written again, to the folder the recordings are in now.
    #[gpui_kit::test]
    fn the_recordings_do_not_move_while_a_meeting_is_worked_on(cx: &mut TestAppContext) {
        use crate::library_location::{Stage, WORKING, test_support::mover_at};

        let (t, cx) = recorded(cx, 2, FakeReview { allowed: 1.into(), ..Default::default() }, |s| {
            s.refine_after_recording = Some(Whisper::Turbo);
            s.ai.auto_summarize = false;
        });
        let (_state, mover) = mover_at(t._dir.path(), t.lib.clone(), cx);
        let asked = |cx: &mut VisualTestContext| {
            mover.update(cx, |m, cx| m.choose(&t._dir.path().join("disk"), cx));
            cx.run_until_parked();
            mover.update(cx, |m, cx| {
                let stage = m.stage().clone();
                m.stop(cx);
                m.dismiss(cx);
                stage
            })
        };
        assert!(!cx.update(|_, cx| super::super::working(cx)));

        t.save(cx);
        wait(cx, "the refinement", |cx| cx.update(|_, cx| running(&t.id, cx)) == Some(Work::Refining(Whisper::Turbo)));
        assert!(cx.update(|_, cx| super::super::working(cx)));
        assert!(matches!(asked(cx), Stage::Stopped(why) if why == WORKING));
        assert!(!t._dir.path().join("disk").exists());

        t.review.allowed.store(2, Ordering::SeqCst);
        wait(cx, "the jobs to end", |cx| !cx.update(|_, cx| super::super::working(cx)));
        assert!(matches!(asked(cx), Stage::Ready(_)));
    }

    #[gpui_kit::test]
    fn a_model_that_is_not_installed_is_not_fetched_for_a_new_recording(cx: &mut TestAppContext) {
        let (t, cx) = recorded(cx, 2, FakeReview { missing: true, ..quick() }, |s| {
            s.refine_after_recording = Some(Whisper::Small);
            s.identify_speakers = true;
        });
        t.save(cx);
        t.settle(cx);
        // Asked once whether it is there. The speakers, whose setting says what it fetches, go on.
        assert_eq!((t.asked(), t.downloads()), (vec![Some(Whisper::Small), None, None], vec![false, true]));
        assert_eq!(cx.update(|_, cx| note(&t.id, cx)), None, "that it is not there is no news");
        assert_eq!((t.review.reviewed.load(Ordering::SeqCst), t.translators()), (1, 0));

        // Asked for on the page, the same model is fetched, and what it wrote is translated.
        cx.update(|_, cx| start_review(&t.lib, &t.id, Work::Refining(Whisper::Small), cx));
        wait(cx, "the refinement", |_| t.review.reviewed.load(Ordering::SeqCst) == 2);
        assert_eq!(t.downloads(), [false, true, true]);
        wait(cx, "the translation", |_| t.translators() == 1);
    }

    #[gpui_kit::test]
    fn a_model_that_is_not_installed_leaves_no_note_on_the_meeting(cx: &mut TestAppContext) {
        // Nothing follows that could take a note away again.
        let (t, cx) = recorded(cx, 2, FakeReview { missing: true, ..quick() }, |s| s.refine_after_recording = Some(Whisper::Turbo));
        t.save(cx);
        t.settle(cx);
        assert_eq!((t.asked(), t.downloads()), (vec![Some(Whisper::Turbo)], vec![false]));
        assert_eq!(cx.update(|_, cx| note(&t.id, cx)), None, "Settings says that it is not there");
        assert_eq!((t.review.reviewed.load(Ordering::SeqCst), t.translators()), (0, 0));
    }

    #[gpui_kit::test]
    fn a_refinement_that_fails_says_so_and_the_summary_is_still_written(cx: &mut TestAppContext) {
        let why = "Local processing failed. Check the recording and language.";
        let (t, cx) = recorded(cx, 2, FakeReview { broken: Some(why.into()), ..quick() }, |s| s.refine_after_recording = Some(Whisper::Turbo));
        t.save(cx);
        t.settle(cx);
        assert_eq!(cx.update(|_, cx| note(&t.id, cx)), Some(Note { text: why.into(), about: About::Transcription }));
        assert_eq!((t.asked(), t.translators()), (vec![Some(Whisper::Turbo)], 0));
    }

    #[gpui_kit::test]
    fn what_a_refinement_could_not_do_is_said_until_the_transcript_is_written_again(cx: &mut TestAppContext) {
        let why = "Your microphone's audio could not be refined. Its part of the transcript was kept as it was.";
        let (t, cx) = recorded(cx, 2, FakeReview { unrefined: Some(why.into()), ..quick() }, |s| {
            s.refine_after_recording = Some(Whisper::Turbo);
            s.identify_speakers = true;
        });
        t.save(cx);
        t.settle(cx);
        assert_eq!((t.asked().len(), t.translators()), (4, 1), "the speakers and the translation follow");
        let told = Some(Note { text: why.into(), about: About::Transcription });
        wait(cx, "the translation", |cx| cx.update(|_, cx| running(&t.id, cx)).is_none());
        assert_eq!(cx.update(|_, cx| note(&t.id, cx)), told);
        cx.update(|_, cx| clear_translation_note(&t.id, cx));
        assert_eq!(cx.update(|_, cx| note(&t.id, cx)), told);

        // There is no transcript from before to restore, so this one stays what it is.
        cx.update(|_, cx| start_review(&t.lib, &t.id, Work::Restoring, cx));
        wait(cx, "the end of it", |cx| cx.update(|_, cx| running(&t.id, cx)).is_none());
        cx.update(|_, cx| finish_job(&t.id, None, cx));
        assert_eq!(cx.update(|_, cx| note(&t.id, cx)), told);
        t.lib.save_review(&t.id, &t.lib.segments(&t.id).unwrap(), &t.lib.segments(&t.id).unwrap()).unwrap();
        cx.update(|_, cx| start_review(&t.lib, &t.id, Work::Restoring, cx));
        wait(cx, "the end of it", |cx| cx.update(|_, cx| running(&t.id, cx)).is_none());
        assert_eq!(cx.update(|_, cx| note(&t.id, cx)), None);
    }

    #[gpui_kit::test]
    fn what_was_stopped_is_not_followed_by_another_review(cx: &mut TestAppContext) {
        let (t, cx) = recorded(cx, 2, FakeReview { allowed: 1.into(), ..Default::default() }, |s| {
            s.refine_after_recording = Some(Whisper::Turbo);
            s.identify_speakers = true;
        });
        t.save(cx);
        wait(cx, "the refinement", |cx| cx.update(|_, cx| running(&t.id, cx)) == Some(Work::Refining(Whisper::Turbo)));
        cx.update(|_, cx| cancel(&t.id, cx));
        t.settle(cx);
        assert_eq!(t.asked(), [Some(Whisper::Turbo); 2], "the speakers were not looked for");
        assert_eq!((t.review.reviewed.load(Ordering::SeqCst), t.translators(), cx.update(|_, cx| note(&t.id, cx))), (0, 0, None));
    }

    #[gpui_kit::test]
    fn no_review_starts_once_tmee_quits(cx: &mut TestAppContext) {
        let (t, cx) = recorded(cx, 2, quick(), |s| {
            s.refine_after_recording = Some(Whisper::Turbo);
            s.identify_speakers = true;
        });
        cx.update(|_, cx| stop_all(cx));
        assert!(cx.update(|_, cx| cx.has_global::<Quitting>()));
        t.save(cx);
        cx.update(|_, cx| start_review(&t.lib, &t.id, Work::Separating, cx));
        t.settle(cx);
        assert_eq!(t.asked(), []);
    }

    #[gpui_kit::test]
    fn only_what_the_settings_want_is_done_with_a_new_recording(cx: &mut TestAppContext) {
        // Nothing but the summary.
        let (t, cx) = recorded(cx, 2, quick(), |_| {});
        t.save(cx);
        t.settle(cx);
        assert_eq!((t.asked(), t.translators()), (Vec::new(), 0));
    }

    #[gpui_kit::test]
    fn speakers_alone_are_identified_as_before(cx: &mut TestAppContext) {
        let (t, cx) = recorded(cx, 2, quick(), |s| s.identify_speakers = true);
        t.save(cx);
        t.settle(cx);
        assert_eq!((t.asked(), t.downloads(), t.translators()), (vec![None, None], vec![true], 0));
    }

    #[gpui_kit::test]
    fn speakers_that_are_known_are_not_looked_for_again(cx: &mut TestAppContext) {
        let (t, cx) = recorded(cx, 2, quick(), |s| s.identify_speakers = true);
        let before = t.lib.segments(&t.id).unwrap();
        let mut after = before.clone();
        after[0].speaker = Some(Speaker { cluster: 1, name: "Priya".into() });
        t.lib.save_speakers(&t.id, &before, &after, &[]).unwrap();
        t.save(cx);
        t.settle(cx);
        assert_eq!(t.asked(), []);
    }

    #[gpui_kit::test]
    fn a_recording_without_a_transcript_is_refined_too(cx: &mut TestAppContext) {
        // Nothing was transcribed live: the refinement is what writes the transcript.
        let (t, cx) = recorded(cx, 0, quick(), |s| {
            s.refine_after_recording = Some(Whisper::Small);
            s.identify_speakers = true;
        });
        t.save(cx);
        wait(cx, "the refinement", |_| t.review.reviewed.load(Ordering::SeqCst) == 1);
        wait(cx, "the jobs to end", |cx| cx.update(|_, cx| running(&t.id, cx)).is_none());
        // This stand-in writes none, so there is nobody to tell apart and nothing to summarize.
        assert_eq!((t.asked(), body(&t.lib, &t.id)), (vec![Some(Whisper::Small); 2], None));
    }
}
