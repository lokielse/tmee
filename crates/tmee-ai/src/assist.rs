//! Help while a meeting is going on: what is being talked about, what its terms mean, what could
//! be asked. The wording of the prompt lives in `prompts/assist_v1.md`.
//!
//! The help is for the moment: nothing of it is stored, so the prompt has no version to store
//! with it.

use std::fmt::Write as _;

use tmee_model::live::{Segment, timestamp};
use tmee_model::{AudioPreset, MeetingId};
use tmee_store::{FolderContext, Library, Meeting};

use crate::ask_folder::tokens;
use crate::citations::unwrapped;
use crate::local_time::date_time;
use crate::prompt::inert;
use crate::{AiError, Cancel, Request, TextModel};
use tmee_l10n::tr;

const SYSTEM: &str = include_str!("../prompts/assist_v1.md");
/// Room for models that think first; the help is short.
const MAX_OUTPUT_TOKENS: u32 = 4_000;
/// How much of the transcript is sent, in tokens as `tokens` counts them: about the last two
/// hours of a meeting in English. What was said before that is left out, the oldest first: the
/// help is about now, and it has to come fast.
const BUDGET: usize = 24_000;
/// What a line costs besides its words: its time and who spoke.
const LINE: usize = 6;

/// What the user wants to be helped with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Helper {
    /// What is being talked about, and what one has to know to follow it.
    CatchUp,
    /// The terms that were used, each with what it means here.
    Terms,
    /// Questions the user could ask now.
    Questions,
}

impl Helper {
    pub const ALL: [Helper; 3] = [Helper::CatchUp, Helper::Terms, Helper::Questions];
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssistOptions {
    /// BCP 47 tag of the language the user reads best: the help is in it.
    pub language: String,
    pub user_name: Option<String>,
}

/// What a helper wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Help {
    /// Markdown.
    pub body: String,
    pub provider: String,
    /// The model that wrote it, as the provider names it.
    pub model: String,
    /// Where the transcript ended when it was read, in media milliseconds.
    pub until_ms: i64,
}

/// `spoken`: BCP 47 tag of the language the meeting is held in, when that is known.
fn task(helper: Helper, spoken: Option<&str>) -> String {
    match helper {
        Helper::CatchUp => "Task: say what is being talked about right now, for somebody who lost the thread. Start with one or two sentences on the topic of the last few minutes. Then at most four bullets with what one has to know to follow on: what led to this topic, what was settled so far, what is still disputed and who wants what. Leave out whatever does not help with the next minutes.".into(),
        Helper::Terms => "Task: list the terms of the last few minutes that somebody new to this team or this field may not know: acronyms, names of products and projects, jargon, idioms. At most eight, the most recent first. One bullet each: the term in bold as it was spoken, then in one short sentence what it means here. Take the meaning from the glossary or the project brief where they give it, else from how the term was used. You may explain a term from what you know yourself; end such a bullet with \"(general meaning)\", said in the language you write in. When there is no such term, say so in one sentence.".into(),
        Helper::Questions => format!(
            "Task: suggest at most three questions that the reader could ask now, to clear up what was left vague or to move the meeting on. They are about what is being discussed, not about what was settled. Write each question in the language {}, short, polite and ready to be said aloud, as a bullet in bold. Under it, as a nested bullet, one line in the language of your help that says what the question is after and why it fits now; leave that line out when both languages are the same.",
            // Questions are for saying aloud, so they are in the language of the room.
            spoken.map_or("the meeting is held in".into(), |tag| format!("of the meeting (BCP 47 tag: {tag})"))
        ),
    }
}

fn reader_rule(user_name: Option<&str>, preset: AudioPreset) -> String {
    match (preset, user_name) {
        (AudioPreset::MicOnly, Some(name)) => format!("All speakers are labelled Room, because one microphone records everybody. The reader is {name}; only what was said shows which words are theirs."),
        (AudioPreset::MicOnly, None) => "All speakers are labelled Room, because one microphone records everybody. Nothing shows which of them the reader is.".into(),
        (_, Some(name)) => format!("The reader is {name}, whose own words are labelled Me. Do not explain to them what they said themselves."),
        (_, None) => "The reader's own words are labelled Me. Do not explain to them what they said themselves.".into(),
    }
}

/// The last lines of `segments` that fit `BUDGET`; at least the last one.
fn newest(segments: &[Segment]) -> &[Segment] {
    let mut left = BUDGET;
    let mut from = segments.len();
    for (ix, s) in segments.iter().enumerate().rev() {
        let cost = LINE + tokens(&s.text);
        if cost > left && from < segments.len() {
            break;
        }
        left = left.saturating_sub(cost);
        from = ix;
    }
    &segments[from..]
}

/// What a helper is asked: the meeting and its folder's brief and glossary, then what was said,
/// one line per sentence with its time.
fn assist_request(helper: Helper, meeting: &Meeting, context: &FolderContext, segments: &[Segment], o: &AssistOptions) -> Request {
    let preset = meeting.audio_preset;
    let user_name = o.user_name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let system = SYSTEM.replace("{{language}}", &o.language).replace("{{task}}", &task(helper, meeting.language.as_deref())).replace("{{reader}}", &reader_rule(user_name, preset));
    let mut user = format!("Meeting: {}\nStarted: {}\n", inert(&meeting.title), date_time(meeting.started_at));
    for (tag, text) in [("project", &context.brief), ("glossary", &context.glossary)] {
        if !text.trim().is_empty() {
            let _ = write!(user, "\n<{tag}>\n{}\n</{tag}>\n", inert(text.trim()));
        }
    }
    let read = newest(segments);
    user += "\n<transcript>\n";
    if read.len() < segments.len() {
        user += "(The meeting has been going on for longer; what was said before is left out.)\n";
    }
    for s in read {
        // One line per sentence, and nothing in it can end the transcript.
        let text = inert(&s.text.split_whitespace().collect::<Vec<_>>().join(" "));
        let _ = writeln!(user, "{} {}: {text}", timestamp(s.start_ms), inert(s.speaker_label(preset)));
    }
    user += "</transcript>\n";
    Request { system, user, max_output_tokens: MAX_OUTPUT_TOKENS }
}

/// Asks the model for `helper`'s help with the meeting as far as it was transcribed. `on_text`
/// gets the raw text as it arrives. Nothing is stored. Blocks.
pub fn assist(lib: &Library, id: &MeetingId, helper: Helper, model: &dyn TextModel, o: &AssistOptions, cancel: &Cancel, on_text: &mut dyn FnMut(&str)) -> Result<Help, AiError> {
    let read = |e: tmee_store::Error| AiError::Failed(trf!("Couldn't read this meeting: {error}", error = e));
    let meeting = lib.meeting(id).map_err(read)?;
    let segments = lib.segments(id).map_err(read)?;
    let Some(last) = segments.last() else {
        return Err(AiError::Failed(tr("Nothing was said yet.").into()));
    };
    let context = lib.folder_context(&meeting.folder).map_err(read)?;
    let request = assist_request(helper, &meeting, &context, &segments, o);
    let answer = model.generate(&request, cancel, on_text)?;
    if cancel.is_cancelled() {
        return Err(AiError::Cancelled);
    }
    let body = unwrapped(&answer.text);
    if body.is_empty() {
        return Err(AiError::Failed(tr("The model returned an empty answer.").into()));
    }
    Ok(Help { body: body.into(), provider: model.name(), model: answer.model, until_ms: last.end_ms })
}

#[cfg(test)]
mod tests {
    use tmee_model::TrackKind;
    use tmee_model::live::SegmentId;

    use super::*;

    fn line(start_ms: i64, text: &str) -> Segment {
        Segment { speaker: None, id: SegmentId::new(), meeting: MeetingId::new(), track: TrackKind::System, start_ms, end_ms: start_ms + 1000, text: text.into(), translation: None }
    }

    #[test]
    fn the_newest_lines_that_fit_are_read() {
        // 100 letters: 25 tokens and 6 for the line.
        let long = "a".repeat(100);
        let lines: Vec<_> = (0..1000).map(|i| line(i * 1000, &long)).collect();
        let read = newest(&lines);
        assert_eq!(read.len(), BUDGET / 31);
        assert_eq!(read.last().unwrap().start_ms, 999_000, "the end is what counts");
        assert_eq!(newest(&lines[..10]).len(), 10);
        // 104 letters make a line of 32, and 750 of them are exactly what is allowed.
        let exact: Vec<_> = (0..800).map(|i| line(i * 1000, &"a".repeat(104))).collect();
        assert_eq!((BUDGET % 32, newest(&exact).len()), (0, BUDGET / 32));
        assert!(newest(&[]).is_empty());
        // One sentence that is longer than everything allowed is still read.
        let endless = [line(0, "short"), line(1000, &"字".repeat(BUDGET + 1))];
        assert_eq!(newest(&endless).len(), 1);
        assert_eq!(newest(&endless)[0].start_ms, 1000);
    }
}
