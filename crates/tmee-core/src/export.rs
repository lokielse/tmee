//! Meetings as text files.

use tmee_model::live::{Segment, live_speaker, timestamp};
use tmee_store::{Meeting, Summary};

/// A cue is shown at least this long.
const MIN_CUE_MS: i64 = 500;

/// The meeting as Markdown: title, `meta` (when, how long, languages), summary, transcript.
pub fn markdown(m: &Meeting, meta: &str, summary: Option<&Summary>, segs: &[Segment]) -> String {
    let mut out = format!("# {}\n\n{meta}\n\n", one_line(&m.title));
    if let Some(s) = summary {
        out += &format!("{}\n\n", plain_citations(s.body.trim()));
    }
    out += "## Transcript\n";
    for s in segs {
        out += &format!("\n**{} {}** {}\n", timestamp(s.start_ms), live_speaker(s.track, m.audio_preset), one_line(&s.text));
        if let Some(t) = &s.translation {
            out += &format!("> {}\n", one_line(t));
        }
    }
    out
}

/// Which text subtitles show. A line without a translation shows the original.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SrtText {
    Original,
    Translation,
    /// The translation, the original below it.
    Both,
}

/// SubRip subtitles, timed like the recording.
pub fn srt(segs: &[Segment], text: SrtText) -> String {
    let time = |ms: i64| {
        let ms = ms.max(0);
        format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
    };
    let mut out = String::new();
    let cues = segs.iter().filter_map(|s| {
        let original = one_line(&s.text);
        let translation = s.translation.as_deref().map(one_line).filter(|t| !t.is_empty());
        let line = match (text, translation) {
            (SrtText::Original, _) | (_, None) => original,
            (SrtText::Translation, Some(t)) => t,
            (SrtText::Both, Some(t)) => format!("{t}\n{original}"),
        };
        (!line.is_empty()).then_some((s, line))
    });
    for (i, (s, line)) in cues.enumerate() {
        let end = s.end_ms.max(s.start_ms + MIN_CUE_MS);
        out += &format!("{}\n{} --> {}\n{line}\n\n", i + 1, time(s.start_ms), time(end));
    }
    out
}

/// A file name for a meeting's title. File systems allow 255 bytes.
pub fn file_name(title: &str, ext: &str) -> String {
    let safe: String = title.chars().filter(|c| !c.is_control() && !matches!(c, '/' | ':')).collect();
    let mut name: String = safe.trim_start_matches(|c: char| c == '.' || c.is_whitespace()).chars().take(100).collect();
    while name.len() + ext.len() + 1 > 255 {
        name.pop();
    }
    let name = name.trim_end();
    format!("{}.{ext}", if name.is_empty() { "Meeting" } else { name })
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A summary's Markdown with its citation links as plain times: `[10:02](tmee://cite/3)` is
/// `10:02`.
pub fn plain_citations(body: &str) -> String {
    const LINK: &str = "](tmee://cite/";
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(at) = rest.find(LINK) {
        let end = rest[at..].find(')').map(|e| at + e + 1);
        let (Some(open), Some(end)) = (rest[..at].rfind('['), end) else {
            out.push_str(&rest[..at + LINK.len()]);
            rest = &rest[at + LINK.len()..];
            continue;
        };
        out.push_str(&rest[..open]);
        out.push_str(&rest[open + 1..at]);
        rest = &rest[end..];
    }
    out + rest
}
