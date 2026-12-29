//! The safety net behind echo cancellation. When the microphone hears the speakers, the mic track
//! repeats what the system track says, and the transcript would give other people's words to "Me".
//!
//! Such a line is told by its time and its words, never by its sound: it lies where the system
//! track speaks, and it says what is said there. A line of the system track is never an echo.

use tmee_model::TrackKind;
use tmee_model::live::Segment;

/// How far the times of the two tracks may be apart for the same sound: its way through the room,
/// and what two recognitions of it disagree about. An answer that repeats a word ("Bye." "Bye.")
/// comes later than this.
const SLACK_MS: i64 = 300;
/// How much of a mic line's time the system track has to speak.
const SAME_TIME: f64 = 0.5;
/// Where a word of a long line was said is only estimated: this far around the mic line its words
/// are looked for.
const REACH_MS: i64 = 2000;
/// How many of a mic line's words the system track has to say there, in their order. An echo is
/// faint: some of its words are missing or misheard.
const SAME_WORDS: f64 = 0.8;

/// Whether `line` is a line of the mic track that only repeats what `others` has from the system
/// track at that time.
pub fn is_echo(line: &Segment, others: &[Segment]) -> bool {
    if line.track != TrackKind::Mic {
        return false;
    }
    let said = words(&line.text);
    if said.is_empty() {
        return false;
    }
    let (start, end) = (line.start_ms, line.end_ms.max(line.start_ms));
    let mut spoken: Vec<&Segment> = others.iter().filter(|s| s.track == TrackKind::System && s.start_ms - SLACK_MS <= end && s.end_ms + SLACK_MS >= start).collect();
    spoken.sort_by_key(|s| s.start_ms);

    // The part of the line's time in which the system track speaks.
    let (mut covered, mut from) = (0, start);
    for s in &spoken {
        let (a, b) = ((s.start_ms - SLACK_MS).max(from), (s.end_ms + SLACK_MS).min(end));
        if b >= a {
            // A line without a length is at one moment: that one counts.
            covered += b - a + i64::from(start == end);
            from = b;
        }
    }
    if (covered as f64) < SAME_TIME * ((end - start).max(1) as f64) {
        return false;
    }

    // What the system track says around that time.
    let mut heard = Vec::new();
    for s in &spoken {
        let all = words(&s.text);
        let (count, length) = (all.len() as i64, s.end_ms.max(s.start_ms) - s.start_ms);
        for (i, word) in all.into_iter().enumerate() {
            let at = s.start_ms + length * (2 * i as i64 + 1) / (2 * count);
            if at >= start - REACH_MS && at <= end + REACH_MS {
                heard.push(word);
            }
        }
    }
    common(&said, &heard) as f64 >= SAME_WORDS * said.len() as f64
}

/// `segments` without the echoes among them.
pub fn without_echoes(segments: Vec<Segment>) -> Vec<Segment> {
    let echoes: Vec<bool> = segments.iter().map(|s| is_echo(s, &segments)).collect();
    segments.into_iter().zip(echoes).filter(|(_, echo)| !echo).map(|(s, _)| s).collect()
}

/// The words of a sentence as they compare: lower case, without punctuation. A script that is
/// written without spaces has a word for each character.
fn words(text: &str) -> Vec<String> {
    let mut all = Vec::new();
    let mut word = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() && !without_spaces(c) {
            word.extend(c.to_lowercase());
            continue;
        }
        if !word.is_empty() {
            all.push(std::mem::take(&mut word));
        }
        if without_spaces(c) {
            all.push(c.to_string());
        }
    }
    if !word.is_empty() {
        all.push(word);
    }
    all
}

/// Chinese, Japanese and Thai.
fn without_spaces(c: char) -> bool {
    matches!(u32::from(c), 0x0E01..=0x0E5B | 0x3041..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F)
}

/// How many words of `a` are in `b` in the same order (the longest common subsequence).
fn common(a: &[String], b: &[String]) -> usize {
    let mut row = vec![0; b.len() + 1];
    for x in a {
        let mut diagonal = 0;
        for (j, y) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if x == y { diagonal + 1 } else { above.max(row[j]) };
            diagonal = above;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use tmee_model::MeetingId;
    use tmee_model::live::SegmentId;

    use super::*;

    fn line(track: TrackKind, start_ms: i64, end_ms: i64, text: &str) -> Segment {
        Segment { speaker: None, id: SegmentId::new(), meeting: MeetingId("m".into()), track, start_ms, end_ms, text: text.into(), translation: None }
    }

    fn others(start_ms: i64, end_ms: i64, text: &str) -> Segment {
        line(TrackKind::System, start_ms, end_ms, text)
    }

    fn me(start_ms: i64, end_ms: i64, text: &str) -> Segment {
        line(TrackKind::Mic, start_ms, end_ms, text)
    }

    #[test]
    fn words_compare_without_case_and_punctuation() {
        assert_eq!(words("So — the plan: ship on Friday, OK?"), ["so", "the", "plan", "ship", "on", "friday", "ok"]);
        assert_eq!(words("Größe 42!"), ["größe", "42"]);
        assert_eq!(words("好的，我们周五发布 v2。"), ["好", "的", "我", "们", "周", "五", "发", "布", "v2"]);
        assert_eq!(words("…"), Vec::<String>::new());
        let w = |text: &str| words(text);
        assert_eq!((common(&w("a b c d"), &w("x a b y d")), common(&w("b a"), &w("a b")), common(&w("a"), &[])), (3, 1, 0));
        // A word that was said once is there once, however often the line has it.
        assert_eq!((common(&w("yeah yeah yeah"), &w("yeah")), common(&w("a b a b"), &w("b a"))), (1, 2));
    }

    #[test]
    fn a_mic_line_that_repeats_the_system_track_at_that_time_is_an_echo() {
        let said = [others(5_000, 12_000, "So the plan is to ship on Friday, and then we do the retro on Monday.")];
        // Faint, a little later, in pieces, with a word misheard and words missing.
        assert!(is_echo(&me(6_100, 8_300, "the plan is to ship on Friday"), &said));
        assert!(is_echo(&me(8_900, 11_900, "then we do the metro Monday"), &said));
        // A line of the system track is never one, whatever the mic has.
        let mic = [me(5_000, 12_000, "So the plan is to ship on Friday, and then we do the retro on Monday.")];
        assert!(!is_echo(&said[0], &mic));
        assert!(!is_echo(&said[0], &said));
    }

    #[test]
    fn what_the_user_says_is_kept() {
        let said = [others(5_000, 12_000, "So the plan is to ship on Friday, and then we do the retro on Monday.")];
        // Other words at the same time.
        assert!(!is_echo(&me(6_000, 8_000, "Sorry, can you say that again?"), &said));
        // The same words later: they are repeated, not echoed.
        assert!(!is_echo(&me(12_400, 14_000, "The retro on Monday?"), &said));
        // Words of theirs that are said at another time of a long line.
        assert!(!is_echo(&me(5_100, 5_600, "Monday."), &said));
        assert!(!is_echo(&me(11_500, 12_100, "Monday, Monday, Monday!"), &said), "they said it once");
        // Half of it is theirs: it is still a sentence of the user.
        assert!(!is_echo(&me(9_000, 12_000, "Then we do the retro without me, I am out on Monday"), &said));
        assert!(!is_echo(&me(6_000, 8_000, "…"), &said), "nothing to compare");
        assert!(!is_echo(&me(6_000, 8_000, "the plan is to ship on Friday"), &[]), "nobody else spoke");
    }

    #[test]
    fn an_answer_with_the_same_word_is_no_echo() {
        let bye = [others(8_000, 10_400, "Okay, thanks everyone. Bye.")];
        assert!(is_echo(&me(10_200, 10_600, "Bye."), &bye), "at the same time, as an echo is");
        assert!(is_echo(&me(10_450, 10_650, "Bye."), &bye), "or a moment late: the sound has a way to go");
        assert!(!is_echo(&me(10_900, 11_300, "Bye."), &bye), "after it, as an answer is");
        // Said again at length: most of it is after they spoke.
        assert!(!is_echo(&me(10_500, 12_500, "Thanks everyone, bye!"), &bye));
        // A line without a length is where it starts.
        assert!(is_echo(&me(10_300, 10_300, "Bye."), &bye));
        assert!(!is_echo(&me(11_000, 11_000, "Bye."), &bye));
    }

    #[test]
    fn an_echo_may_span_several_lines_of_the_system_track() {
        let said = [others(1_000, 3_000, "Let's start with the numbers."), others(3_200, 6_000, "Revenue is up eight percent.")];
        assert!(is_echo(&me(2_000, 5_500, "with the numbers revenue is up eight percent"), &said));
        // Where two of their lines are close, the time between them counts once: most of this
        // line is said while nobody else speaks.
        let said = [others(1_000, 3_000, "Let's start with the numbers."), others(3_200, 3_400, "Okay.")];
        assert!(!is_echo(&me(2_900, 4_700, "the numbers, okay"), &said));
        assert!(is_echo(&me(2_900, 3_600, "the numbers, okay"), &said));
        // Languages without spaces compare by their characters.
        let said = [others(1_000, 4_000, "好的，我们周五发布新版本。")];
        assert!(is_echo(&me(1_300, 3_900, "我们周五发布新版"), &said));
        assert!(!is_echo(&me(1_300, 3_900, "周五我不在公司"), &said));
    }

    #[test]
    fn a_transcript_loses_its_echoes_and_nothing_else() {
        let all = vec![
            others(5_000, 12_000, "So the plan is to ship on Friday, and then we do the retro on Monday."),
            me(6_100, 8_300, "the plan is to ship on Friday"),
            me(12_500, 13_500, "Sounds good to me."),
            line(TrackKind::Screen, 6_100, 8_300, "the plan is to ship on Friday"),
        ];
        let kept = without_echoes(all.clone());
        assert_eq!(kept, [all[0].clone(), all[2].clone(), all[3].clone()]);
        // Without a system track there is nothing to repeat.
        let room = vec![me(0, 2_000, "Hello."), me(0, 2_000, "Hello.")];
        assert_eq!(without_echoes(room.clone()), room);
    }
}
