//! A question about a meeting in, its stored answer out. The wording of the prompt lives in
//! `prompts/ask_v1.md`; raise `ASK_PROMPT_VERSION` with it.

use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use tmee_model::{AnswerId, AudioPreset, MeetingId};
use tmee_store::{Answer, Library};

use crate::citations::{unwrapped, without_citations};
use crate::local_time::date_time;
use crate::prompt::{Material, inert, material};
use crate::{AiError, Cancel, Request, TextModel, resolve};
use tmee_l10n::tr;

/// Stored with each answer.
pub const ASK_PROMPT_VERSION: u32 = 1;
const SYSTEM: &str = include_str!("../prompts/ask_v1.md");
/// Room for models that think first; answers are short.
const MAX_OUTPUT_TOKENS: u32 = 8_000;
/// How many earlier exchanges a question is sent with, so that a follow-up can be understood.
const EARLIER: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskOptions {
    /// BCP 47 tag of the language to answer in when the question's own cannot be told.
    pub language: String,
    pub user_name: Option<String>,
}

fn asker_rule(user_name: Option<&str>, preset: AudioPreset) -> String {
    match (preset, user_name) {
        (AudioPreset::MicOnly, Some(name)) => {
            format!("All speakers are labelled Room, because one microphone recorded everybody. The person asking is {name}; only what was said shows which words are theirs.")
        }
        (AudioPreset::MicOnly, None) => {
            "All speakers are labelled Room, because one microphone recorded everybody. Nothing shows which of them the person asking is.".into()
        }
        (_, Some(name)) => format!("The person asking is {name}, whose own words are labelled Me."),
        (_, None) => "The own words of the person asking are labelled Me.".into(),
    }
}

/// The request for an answer: the meeting, then the last exchanges, then the question.
fn ask_request(m: &Material, o: &AskOptions, earlier: &[Answer], question: &str) -> Request {
    let user_name = o.user_name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let system = SYSTEM.replace("{{language}}", &o.language).replace("{{asker}}", &asker_rule(user_name, m.preset));
    let mut user = material(m);
    if !earlier.is_empty() {
        user += "\n<earlier>\n";
        for a in earlier {
            // Without its citations: their numbers may be another transcript's, and a time would be copied.
            let _ = write!(user, "Question: {}\nAnswer: {}\n\n", inert(&a.question), inert(without_citations(&a.body).trim()));
        }
        user.truncate(user.trim_end().len());
        user += "\n</earlier>\n";
    }
    let _ = write!(user, "\n<question>\n{}\n</question>\n", inert(question));
    Request { system, user, max_output_tokens: MAX_OUTPUT_TOKENS }
}

/// Asks the model about the meeting's transcript and stores its answer after the earlier ones.
/// `on_text` gets the raw text as it arrives. On any error nothing is stored. Blocks.
pub fn ask(
    lib: &Library,
    id: &MeetingId,
    question: &str,
    model: &dyn TextModel,
    o: &AskOptions,
    cancel: &Cancel,
    on_text: &mut dyn FnMut(&str),
) -> Result<Answer, AiError> {
    let question = question.trim();
    if question.is_empty() {
        return Err(AiError::Failed(tr("Type a question first.").into()));
    }
    let read = |e: tmee_store::Error| AiError::Failed(trf!("Couldn't read this meeting: {error}", error = e));
    let meeting = lib.meeting(id).map_err(read)?;
    let segments = lib.segments(id).map_err(read)?;
    if segments.is_empty() {
        return Err(AiError::Failed(tr("This meeting has no transcript yet.").into()));
    }
    let context = lib.folder_context(&meeting.folder).map_err(read)?;
    let asked = lib.answers(id).map_err(read)?;
    let earlier = &asked[asked.len().saturating_sub(EARLIER)..];

    let material = Material { title: &meeting.title, started_at: &date_time(meeting.started_at), context: &context, segments: &segments, preset: meeting.audio_preset };
    let answer = model.generate(&ask_request(&material, o, earlier, question), cancel, on_text)?;
    if cancel.is_cancelled() {
        return Err(AiError::Cancelled);
    }
    let text = unwrapped(&answer.text);
    if text.is_empty() {
        return Err(AiError::Failed(tr("The model returned an empty answer.").into()));
    }
    let (body, citations) = resolve(text, &segments, meeting.audio_preset);
    let answer = Answer {
        id: AnswerId::new(),
        meeting: id.clone(),
        created_at: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64),
        question: question.into(),
        provider: model.name(),
        model: answer.model,
        prompt_version: ASK_PROMPT_VERSION,
        body,
        citations,
    };
    lib.save_answer(&answer).map_err(|e| AiError::Failed(trf!("Couldn't save the answer: {error}", error = e)))?;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use tmee_model::TrackKind;
    use tmee_model::live::{Segment, SegmentId};
    use tmee_store::FolderContext;

    use super::*;

    fn request(preset: AudioPreset, user_name: Option<&str>) -> Request {
        let line = Segment { speaker: None, id: SegmentId::new(), meeting: MeetingId::new(), track: TrackKind::Mic, start_ms: 0, end_ms: 1000, text: "hi".into(), translation: Some("翻译".into()) };
        let m = Material { title: "Release sync", started_at: "Dec 18, 10:02", context: &FolderContext::default(), segments: &[line], preset };
        ask_request(&m, &AskOptions { language: "zh-Hans".into(), user_name: user_name.map(Into::into) }, &[], "Who spoke?")
    }

    #[test]
    fn the_prompt_says_who_is_asking() {
        let r = request(AudioPreset::SystemAndMic, Some(" Alex "));
        assert!(r.system.contains("The person asking is Alex, whose own words are labelled Me."));
        assert!(r.user.contains("[1] 0:00 Me: hi") && !r.user.contains("翻译"));
        assert!(request(AudioPreset::SystemAndMic, Some(" ")).system.contains("The own words of the person asking are labelled Me."));
        let room = request(AudioPreset::MicOnly, None);
        assert!(room.user.contains("[1] 0:00 Room: hi"));
        assert!(room.system.contains("Room") && !room.system.contains("labelled Me"));
        assert!(request(AudioPreset::MicOnly, Some("Alex")).system.contains("The person asking is Alex;"));
        assert_eq!(r.max_output_tokens, 8_000);
    }
}
