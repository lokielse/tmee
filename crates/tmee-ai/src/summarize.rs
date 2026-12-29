//! A meeting in, its stored summary out.

use std::time::{SystemTime, UNIX_EPOCH};

use tmee_model::{MeetingId, SummaryId, TemplateId};
use tmee_store::{Library, Summary, Template};

use crate::citations::unwrapped;
use crate::local_time::date_time;
use crate::prompt::SECTIONS;
use crate::{AiError, Cancel, PROMPT_VERSION, SummaryInput, TextModel, resolve, summary_request};
use tmee_l10n::tr;

/// The template id of summaries made with the built-in sections.
pub const BUILT_IN_TEMPLATE: &str = "default";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryOptions {
    /// BCP 47 tag of the language to write in.
    pub language: String,
    pub user_name: Option<String>,
    /// `None`: the folder's. `BUILT_IN_TEMPLATE`: the built-in one, also when the folder has its own.
    pub template: Option<TemplateId>,
}

/// The built-in template, to look at and to copy.
pub fn built_in_template() -> Template {
    Template { id: TemplateId(BUILT_IN_TEMPLATE.into()), name: "Default".into(), instructions: SECTIONS.into() }
}

/// Summarizes the meeting's transcript and stores the result in place of the last one made with the
/// same template. `on_text` gets the raw text as it arrives. On any error nothing is stored. Blocks.
pub fn summarize(
    lib: &Library,
    id: &MeetingId,
    model: &dyn TextModel,
    o: &SummaryOptions,
    cancel: &Cancel,
    on_text: &mut dyn FnMut(&str),
) -> Result<Summary, AiError> {
    let read = |e: tmee_store::Error| AiError::Failed(trf!("Couldn't read this meeting: {error}", error = e));
    let meeting = lib.meeting(id).map_err(read)?;
    let segments = lib.segments(id).map_err(read)?;
    if segments.is_empty() {
        return Err(AiError::Failed(tr("This meeting has no transcript yet.").into()));
    }
    let context = lib.folder_context(&meeting.folder).map_err(read)?;
    let wanted = o.template.as_ref().or(context.template.as_ref());
    // One that was deleted falls back to the built-in one, which is not in the list either.
    let template = lib.templates().map_err(read)?.into_iter().find(|t| Some(&t.id) == wanted);

    let request = summary_request(&SummaryInput {
        title: &meeting.title,
        started_at: &date_time(meeting.started_at),
        language: &o.language,
        user_name: o.user_name.as_deref(),
        context: &context,
        template: template.as_ref(),
        segments: &segments,
        preset: meeting.audio_preset,
    });
    let answer = model.generate(&request, cancel, on_text)?;
    if cancel.is_cancelled() {
        return Err(AiError::Cancelled);
    }
    let text = unwrapped(&answer.text);
    if text.is_empty() {
        return Err(AiError::Failed(tr("The model returned an empty answer.").into()));
    }
    let (body, citations) = resolve(text, &segments, meeting.audio_preset);
    let template = template.unwrap_or_else(built_in_template);
    let summary = Summary {
        id: SummaryId::new(),
        meeting: id.clone(),
        created_at: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64),
        provider: model.name(),
        model: answer.model,
        template_id: template.id.0,
        template_name: template.name,
        prompt_version: PROMPT_VERSION,
        language: o.language.clone(),
        body,
        citations,
    };
    lib.save_summary(&summary).map_err(|e| AiError::Failed(trf!("Couldn't save the summary: {error}", error = e)))?;
    Ok(summary)
}
