//! Transcribing and translating a saved meeting in the background, for its page.
//!
//! The jobs belong to the app, not to the page: they go on when the page is left, at most one runs
//! per meeting, and pages observe `Jobs` to reload when one changes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use gpui_kit::*;
use tmee_core::live::translate_missing;
use tmee_core::transcribe::transcribe_meeting;
use tmee_model::MeetingId;
use tmee_model::live::Translator;
use tmee_store::{Library, Meeting};

use crate::app_state::{LiveFactory, translation_target};
use crate::ai::Ai;
use crate::settings::Settings;
use crate::translation;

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
    Refining,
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
    Running(Work),
    Done(Note),
}

/// The jobs running for meetings, and the notes of finished ones.
#[derive(Default)]
pub(super) struct Jobs(HashMap<MeetingId, Job>);

impl Global for Jobs {}

pub(super) fn running(id: &MeetingId, cx: &App) -> Option<Work> {
    match cx.try_global::<Jobs>()?.0.get(id)? {
        Job::Running(w) => Some(*w),
        Job::Done(_) => None,
    }
}

pub(super) fn note(id: &MeetingId, cx: &App) -> Option<Note> {
    match cx.try_global::<Jobs>()?.0.get(id)? {
        Job::Running(_) => None,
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
    cx.default_global::<Jobs>().0.insert(id.clone(), Job::Running(work));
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
    let failed = |e: String| Note { text: format!("Couldn't transcribe this recording: {e}"), about: About::Transcription };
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
                    let text = if kept { "No speech was found, so the current transcript was kept." } else { "No speech was found in this recording." };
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
    let failed = |e: tmee_store::Error| Note { text: format!("Couldn't translate this transcript: {e}"), about: About::Translation };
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
            None => Note { text: "Couldn't translate this transcript.".into(), about: About::Translation },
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

pub(super) fn start_review(lib: &Library, id: &MeetingId, work: Work, automatic: bool, cx: &mut App) {
    if running(id, cx).is_some() || is_finishing(id, cx) {
        return;
    }
    let Some(services) = cx.try_global::<Services>() else { return };
    let Ok(m) = lib.meeting(id) else { return };
    let (locale, _) = languages(&m, services);
    let (lib, id) = (lib.clone(), id.clone());
    let restore = work == Work::Restoring;
    let whisper = work == Work::Refining;
    set_working(&id, if restore { work } else { Work::Preparing }, cx);
    cx.spawn(async move |cx| {
        let (db, key) = (lib.clone(), id.clone());
        let result = if restore {
            cx.background_spawn(async move { db.restore_previous(&key).map_err(|e| e.to_string()) })
                .await
        } else {
            match cx.background_spawn(async move { super::review_models::prepare(whisper) }).await {
                Err(e) => Err(e),
                Ok(root) => {
                    cx.update(|cx| set_working(&id, work, cx));
                    cx.background_spawn(async move { super::review::run(&db, &key, &root, whisper, &locale) })
                        .await
                }
            }
        };
        cx.update(|cx| {
            let translate = whisper && result.is_ok();
            finish_job(
                &id,
                result.err().map(|text| Note {
                    text,
                    about: About::Transcription,
                }),
                cx,
            );
            if automatic {
                super::summary_jobs::saved(&lib, &id, cx);
            }
            if translate {
                start_translation(&lib, &id, cx);
            }
        });
    })
    .detach();
}
