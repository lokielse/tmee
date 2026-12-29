//! Turns the line numbers a model cites into links to the sentences.

use tmee_model::AudioPreset;
use tmee_model::live::Segment;
use tmee_store::Citation;

use tmee_model::live::timestamp;

/// Rewrites cited line numbers (`[3]`, `[3, 4]`, `[3-5]`, `【3】`) to `[2:00](tmee://cite/3)` and
/// returns each cited line once, in order of appearance. A range links to its first line; numbers
/// that are not in the transcript are removed. Code and Markdown links stay as they are.
pub fn resolve(body: &str, segments: &[Segment], preset: AudioPreset) -> (String, Vec<Citation>) {
    let mut cited: Vec<Citation> = Vec::new();
    let out = resolve_with(body, segments.len(), &mut |n| {
        let s = &segments[n - 1];
        if cited.iter().all(|c| c.n as usize != n) {
            cited.push(Citation { n: n as u32, start_ms: s.start_ms, speaker: s.speaker_label(preset).into(), text: s.text.clone() });
        }
        timestamp(s.start_ms)
    });
    (out, cited)
}

/// `resolve` for any numbered lines, 1 to `lines`: `label` is asked what the link to a cited line
/// says, for each citation in order of appearance.
pub(crate) fn resolve_with(body: &str, lines: usize, label: &mut dyn FnMut(usize) -> String) -> String {
    let mut out = String::with_capacity(body.len());
    let mut fenced = false;
    for line in body.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            out += line;
        } else if fenced {
            out += line;
        } else {
            resolve_line(line, lines, label, &mut out);
        }
    }
    out
}

/// The answer without what some models put around it: their thoughts, or a code fence.
pub(crate) fn unwrapped(answer: &str) -> &str {
    let mut text = answer.trim();
    if let Some((_, rest)) = text.strip_prefix("<think>").and_then(|t| t.split_once("</think>")) {
        text = rest.trim();
    }
    let fenced = text.strip_prefix("```").and_then(|t| t.split_once('\n')).and_then(|(kind, t)| Some((kind.trim(), t.strip_suffix("```")?)));
    match fenced {
        // A fence inside means that the last one belongs to it.
        Some(("" | "markdown" | "md", inner)) if !inner.contains("```") => inner.trim(),
        _ => text,
    }
}

/// The destination of citation links, before the citation's number.
const CITE: &str = "](tmee://cite/";

/// A resolved body without its citation links.
pub(crate) fn without_citations(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(at) = rest.find(CITE) {
        let (Some(open), Some(end)) = (rest[..at].rfind('['), rest[at..].find(')')) else {
            out.push_str(&rest[..at + CITE.len()]);
            rest = &rest[at + CITE.len()..];
            continue;
        };
        out.push_str(rest[..open].trim_end_matches(' '));
        rest = &rest[at + end + 1..];
    }
    out + rest
}

fn resolve_line(line: &str, lines: usize, label: &mut dyn FnMut(usize) -> String, out: &mut String) {
    let mut rest = line;
    while let Some(at) = rest.find(['`', '[', '【']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.starts_with('`') {
            let ticks = rest.len() - rest.trim_start_matches('`').len();
            let end = rest[ticks..].find(&rest[..ticks]).map_or(ticks, |e| e + 2 * ticks);
            out.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        }
        let (open, close) = if rest.starts_with('[') { ('[', ']') } else { ('【', '】') };
        let inner_at = open.len_utf8();
        let Some(end) = rest.find(close) else {
            out.push_str(&rest[..inner_at]);
            rest = &rest[inner_at..];
            continue;
        };
        let after = end + close.len_utf8();
        if open == '[' && rest[after..].starts_with('(') {
            let stop = rest[after..].find(')').map_or(after, |e| after + e + 1);
            out.push_str(&rest[..stop]);
            rest = &rest[stop..];
            continue;
        }
        let Some(numbers) = numbers(&rest[inner_at..end], lines) else {
            out.push_str(&rest[..inner_at]);
            rest = &rest[inner_at..];
            continue;
        };
        out.truncate(out.trim_end_matches(' ').len());
        for n in numbers {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push(' ');
            }
            out.push_str(&format!("[{}{CITE}{n})", label(n)));
        }
        rest = &rest[after..];
    }
    out.push_str(rest);
}

/// The known lines (1 to `len`) in "3", "3, 4" or "3-5"; `None` when it is something else.
fn numbers(s: &str, len: usize) -> Option<Vec<usize>> {
    let number = |s: &str| {
        let s = s.trim();
        // Too large to parse is a number all the same, just not a known one.
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<usize>().unwrap_or(usize::MAX))
    };
    let mut found = Vec::new();
    for part in s.split([',', '，', '、']) {
        let n = match part.split_once(['-', '–', '—']) {
            Some((a, b)) => {
                number(b)?;
                number(a)?
            }
            None => number(part)?,
        };
        if (1..=len).contains(&n) && !found.contains(&n) {
            found.push(n);
        }
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use tmee_model::live::SegmentId;
    use tmee_model::{MeetingId, TrackKind};

    use super::*;

    fn segments() -> Vec<Segment> {
        (0..20)
            .map(|i| Segment {
                speaker: None,
                id: SegmentId::new(),
                meeting: MeetingId::new(),
                track: TrackKind::System,
                start_ms: i * 60_000,
                end_ms: i * 60_000 + 1000,
                text: format!("line {}", i + 1),
                translation: None,
            })
            .collect()
    }

    fn body(s: &str) -> String {
        resolve(s, &segments(), AudioPreset::SystemAndMic).0
    }

    #[test]
    fn citations_become_timed_links() {
        let (text, cited) = resolve("- Ship Monday [3]\n- Again [3][12]", &segments(), AudioPreset::SystemAndMic);
        assert_eq!(text, "- Ship Monday [2:00](tmee://cite/3)\n- Again [2:00](tmee://cite/3) [11:00](tmee://cite/12)");
        assert_eq!(
            cited,
            vec![
                Citation { n: 3, start_ms: 120_000, speaker: "Others".into(), text: "line 3".into() },
                Citation { n: 12, start_ms: 660_000, speaker: "Others".into(), text: "line 12".into() },
            ]
        );
    }

    #[test]
    fn unknown_citations_are_dropped() {
        assert_eq!(body("Ship Monday [99]."), "Ship Monday.");
        assert_eq!(body("Ship Monday [0] [99999999999999]"), "Ship Monday");
        assert_eq!(body("Ship [99][3]"), "Ship [2:00](tmee://cite/3)");
    }

    #[test]
    fn ranges_and_lists_resolve() {
        assert_eq!(body("a [3, 4]"), "a [2:00](tmee://cite/3) [3:00](tmee://cite/4)");
        assert_eq!(body("a [3-5]"), "a [2:00](tmee://cite/3)");
        assert_eq!(body("a [3–5, 7]"), "a [2:00](tmee://cite/3) [6:00](tmee://cite/7)");
        assert_eq!(body("决定【3】"), "决定 [2:00](tmee://cite/3)");
    }

    #[test]
    fn links_and_code_are_left_alone() {
        for s in ["see [3](https://a.b)", "see [a 3](https://a.b/[3])", "`x[3]`", "```\nx[3]\n```", "- [ ] task", "[note]"] {
            assert_eq!(body(s), s);
        }
        assert_eq!(body("`a` [3]"), "`a` [2:00](tmee://cite/3)");
        assert_eq!(body("it's 5` tall [3]"), "it's 5` tall [2:00](tmee://cite/3)");
    }

    #[test]
    fn citations_can_be_taken_out_again() {
        for text in ["- Ship Monday [3]\n- Again [3][12], then [4].", "[3] first", "none", "a [link](https://a.b) stays [3]"] {
            let resolved = body(text);
            let plain = text.replace(" [3][12]", "").replace(" [3]", "").replace("[3] ", " ").replace(" [4]", "");
            assert_eq!(without_citations(&resolved), plain, "{resolved}");
        }
        assert_eq!(without_citations("broken ](tmee://cite/3"), "broken ](tmee://cite/3");
    }

    #[test]
    fn wrapping_around_the_answer_is_removed() {
        for (answer, text) in [
            ("```markdown\n## A\n- x [1]\n```", "## A\n- x [1]"),
            ("```\n- x\n```\n", "- x"),
            ("<think>\nLine [3]?\n</think>\n\n## A", "## A"),
            ("<think>a</think>```md\n- x\n```", "- x"),
            // Part of the answer.
            ("## A\n```\ncode\n```", "## A\n```\ncode\n```"),
            ("```\na\n```\ntext\n```\nb\n```", "```\na\n```\ntext\n```\nb\n```"),
            ("```rust\nfn a() {}\n```", "```rust\nfn a() {}\n```"),
            ("<think> never closed", "<think> never closed"),
        ] {
            assert_eq!(unwrapped(answer), text, "{answer}");
        }
    }
}
