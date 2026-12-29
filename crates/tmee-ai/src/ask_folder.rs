//! A question about the meetings of a folder in, its stored answer out. The wording of the prompt
//! lives in `prompts/ask_folder_v1.md`; raise `ASK_FOLDER_PROMPT_VERSION` with it.
//!
//! The model reads whole transcripts, the newest meetings first and as many as `BUDGET` allows:
//! what was said last is what counts, and the answer tells how many meetings it rests on. The
//! lines are numbered through all of them, so a citation is one number, as for one meeting.

use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use tmee_model::live::{Segment, timestamp};
use tmee_model::{AnswerId, FolderId};
use tmee_store::{FolderAnswer, FolderCitation, FolderContext, Library, Meeting};

use crate::ask::AskOptions;
use crate::citations::{resolve_with, unwrapped, without_citations};
use crate::local_time::{date_time, day};
use crate::prompt::inert;
use crate::{AiError, Cancel, Request, TextModel};
use tmee_l10n::tr;

/// Stored with each answer.
pub const ASK_FOLDER_PROMPT_VERSION: u32 = 1;
const SYSTEM: &str = include_str!("../prompts/ask_folder_v1.md");
/// Room for models that think first; answers are short.
const MAX_OUTPUT_TOKENS: u32 = 8_000;
/// How many earlier exchanges a question is sent with, so that a follow-up can be understood.
const EARLIER: usize = 3;
/// How much of the transcripts is sent, in tokens as `tokens` counts them: six or seven meetings
/// of an hour. With the rules and the answer it stays below the 128,000 tokens that the smaller
/// hosted models read, also when the count is a third off.
const BUDGET: usize = 80_000;
/// What a line costs besides its words: its number, its time and who spoke.
const LINE: usize = 8;
/// A model that says the transcripts are too long gets this fraction of the meetings next.
const FEWER: usize = 4;

/// Roughly how many tokens a model counts for `text`: one for four letters of Latin script, one
/// for a character of any other.
pub(crate) fn tokens(text: &str) -> usize {
    let ascii = text.bytes().filter(u8::is_ascii).count();
    ascii.div_ceil(4) + text.chars().filter(|c| !c.is_ascii()).count()
}

fn cost(segments: &[Segment]) -> usize {
    segments.iter().map(|s| LINE + tokens(&s.text)).sum()
}

fn asker_rule(user_name: Option<&str>) -> String {
    match user_name {
        Some(name) => format!(
            "The person asking is {name}. In most meetings their own words are labelled Me. Where all speakers are labelled Room, one microphone recorded everybody, and only what was said shows which words are theirs."
        ),
        None => "In most meetings the own words of the person asking are labelled Me. Where all speakers are labelled Room, one microphone recorded everybody, and nothing shows which of them the person asking is.".into(),
    }
}

/// A meeting that is sent, and its lines.
struct Read<'a> {
    meeting: &'a Meeting,
    segments: &'a [Segment],
}

/// The request for an answer: the meetings from the oldest to the newest, then the last
/// exchanges, then the question. `total`: how many meetings of the folder have a transcript.
fn folder_request(name: Option<&str>, context: &FolderContext, read: &[Read], total: usize, o: &AskOptions, earlier: &[FolderAnswer], question: &str) -> Request {
    let user_name = o.user_name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let system = SYSTEM.replace("{{language}}", &o.language).replace("{{asker}}", &asker_rule(user_name));
    let mut user = if read.len() == total {
        format!("Meetings: all {total} of this folder that have a transcript.\n")
    } else {
        format!("Meetings: the {} newest of the {total} of this folder that have a transcript.\n", read.len())
    };
    if let Some(name) = name {
        let _ = writeln!(user, "Folder: {}", inert(name));
    }
    for (tag, text) in [("project", &context.brief), ("glossary", &context.glossary)] {
        if !text.trim().is_empty() {
            let _ = write!(user, "\n<{tag}>\n{}\n</{tag}>\n", text.trim());
        }
    }
    let mut n = 0;
    for r in read {
        let _ = write!(user, "\n<meeting>\nTitle: {}\nStarted: {}\n", inert(&r.meeting.title), date_time(r.meeting.started_at));
        for s in r.segments {
            n += 1;
            // One line per sentence, and nothing in it can end the meeting.
            let text = inert(&s.text.split_whitespace().collect::<Vec<_>>().join(" "));
            let _ = writeln!(user, "[{n}] {} {}: {text}", timestamp(s.start_ms), inert(s.speaker_label(r.meeting.audio_preset)));
        }
        user += "</meeting>\n";
    }
    if !earlier.is_empty() {
        user += "\n<earlier>\n";
        for a in earlier {
            // Without its citations: their numbers were those of another question.
            let _ = write!(user, "Question: {}\nAnswer: {}\n\n", inert(&a.question), inert(without_citations(&a.body).trim()));
        }
        user.truncate(user.trim_end().len());
        user += "\n</earlier>\n";
    }
    let _ = write!(user, "\n<question>\n{}\n</question>\n", inert(question));
    Request { system, user, max_output_tokens: MAX_OUTPUT_TOKENS }
}

/// Asks the model about the transcripts of the folder's meetings and stores its answer after the
/// earlier ones. `on_text` gets the raw text as it arrives. On any error nothing is stored. Blocks.
pub fn ask_folder(
    lib: &Library,
    folder: &FolderId,
    question: &str,
    model: &dyn TextModel,
    o: &AskOptions,
    cancel: &Cancel,
    on_text: &mut dyn FnMut(&str),
) -> Result<FolderAnswer, AiError> {
    let question = question.trim();
    if question.is_empty() {
        return Err(AiError::Failed(tr("Type a question first.").into()));
    }
    let read = |e: tmee_store::Error| AiError::Failed(trf!("Couldn't read this folder: {error}", error = e));
    let context = lib.folder_context(folder).map_err(read)?;
    // The Inbox is no project: its name says nothing about its meetings.
    let name = lib.list_folders().map_err(read)?.into_iter().find(|f| f.id == *folder && *folder != lib.inbox()).map(|f| f.name);
    // Newest first.
    let meetings = lib.transcribed_meetings(folder).map_err(read)?;
    if meetings.is_empty() {
        return Err(AiError::Failed(tr("No meeting in this folder has a transcript yet.").into()));
    }
    let asked = lib.folder_answers(folder).map_err(read)?;
    let earlier = &asked[asked.len().saturating_sub(EARLIER)..];

    // As many of the newest as the budget allows, and the newest in any case.
    let mut transcripts: Vec<Vec<Segment>> = Vec::new();
    let mut left = BUDGET;
    for m in &meetings {
        let segments = lib.segments(&m.id).map_err(read)?;
        let cost = cost(&segments);
        if !transcripts.is_empty() && cost > left {
            break;
        }
        left = left.saturating_sub(cost);
        transcripts.push(segments);
    }

    let mut count = transcripts.len();
    let (answer, read) = loop {
        // In the order in which they took place.
        let read: Vec<Read> = meetings[..count].iter().zip(&transcripts[..count]).rev().map(|(meeting, segments)| Read { meeting, segments }).collect();
        let request = folder_request(name.as_deref(), &context, &read, meetings.len(), o, earlier, question);
        let mut written = false;
        let answer = model.generate(&request, cancel, &mut |text| {
            written = true;
            on_text(text);
        });
        match answer {
            // Nothing of an answer was shown yet, so the same question can go out with less.
            Err(AiError::TooLong(_)) if !written && count > 1 && !cancel.is_cancelled() => count = (count / FEWER).max(1),
            answer => break (answer?, read),
        }
    };
    if cancel.is_cancelled() {
        return Err(AiError::Cancelled);
    }
    let text = unwrapped(&answer.text);
    if text.is_empty() {
        return Err(AiError::Failed(tr("The model returned an empty answer.").into()));
    }
    let lines: Vec<(&Meeting, &Segment)> = read.iter().flat_map(|r| r.segments.iter().map(|s| (r.meeting, s))).collect();
    let mut citations: Vec<FolderCitation> = Vec::new();
    let body = resolve_with(text, lines.len(), &mut |n| {
        let (m, s) = lines[n - 1];
        if citations.iter().all(|c| c.n as usize != n) {
            citations.push(FolderCitation {
                n: n as u32,
                meeting: m.id.clone(),
                title: m.title.clone(),
                started_at: m.started_at,
                start_ms: s.start_ms,
                speaker: s.speaker_label(m.audio_preset).into(),
                text: s.text.clone(),
            });
        }
        format!("{} · {}", day(m.started_at), timestamp(s.start_ms))
    });
    let answer = FolderAnswer {
        id: AnswerId::new(),
        folder: folder.clone(),
        created_at: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64),
        question: question.into(),
        provider: model.name(),
        model: answer.model,
        prompt_version: ASK_FOLDER_PROMPT_VERSION,
        body,
        citations,
        meetings_read: read.len() as u32,
        meetings_total: meetings.len() as u32,
    };
    lib.save_folder_answer(&answer).map_err(|e| AiError::Failed(trf!("Couldn't save the answer: {error}", error = e)))?;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_counted_by_script() {
        assert_eq!(tokens(""), 0);
        assert_eq!(tokens("We ship on Monday."), 5);
        assert_eq!(tokens("我们周一发布。"), 7);
        assert_eq!(tokens("发布 Atlas"), 2 + 2);
    }

    #[test]
    fn the_prompt_says_who_is_asking() {
        let o = |name: Option<&str>| AskOptions { language: "zh-Hans".into(), user_name: name.map(Into::into) };
        let r = folder_request(Some("Atlas"), &FolderContext::default(), &[], 0, &o(Some(" Alex ")), &[], "Who?");
        assert!(r.system.contains("The person asking is Alex.") && r.system.contains("zh-Hans") && !r.system.contains("{{"));
        let r = folder_request(None, &FolderContext::default(), &[], 0, &o(Some(" ")), &[], "Who?");
        assert!(r.system.contains("nothing shows which of them the person asking is") && !r.user.contains("Folder:"));
        assert_eq!(r.max_output_tokens, 8_000);
    }
}
