use tmee_core::export::{SrtText, file_name, markdown, plain_citations, srt};
use tmee_model::live::{Segment, SegmentId};
use tmee_model::{AudioPreset, FolderId, MeetingId, MeetingStatus, SummaryId, TrackKind};
use tmee_store::{Meeting, Summary};

fn meeting() -> Meeting {
    Meeting {
        id: MeetingId("m".into()),
        folder: FolderId("f".into()),
        title: "Release sync".into(),
        started_at: 0,
        ended_at: None,
        duration_ms: Some(48 * 60_000),
        status: MeetingStatus::Ready,
        audio_preset: AudioPreset::SystemAndMic,
        has_video: false,
        language: Some("en-US".into()),
        translate_to: Some("zh-Hans".into()),
    }
}

fn seg(track: TrackKind, start_ms: i64, end_ms: i64, text: &str, translation: Option<&str>) -> Segment {
    Segment { speaker: None, id: SegmentId::new(), meeting: MeetingId("m".into()), track, start_ms, end_ms, text: text.into(), translation: translation.map(Into::into) }
}

fn talk() -> Vec<Segment> {
    vec![
        seg(TrackKind::System, 602_000, 605_500, "We moved the release.", Some("我们改了发布时间。")),
        seg(TrackKind::Mic, 3_725_040, 3_725_040, "Okay.", None),
    ]
}

fn summary(body: &str) -> Summary {
    Summary {
        id: SummaryId("s".into()),
        meeting: MeetingId("m".into()),
        created_at: 0,
        provider: "Claude Code".into(),
        model: "opus".into(),
        template_id: "default".into(),
        template_name: "Default".into(),
        prompt_version: 1,
        language: "zh-Hans".into(),
        body: body.into(),
        citations: Vec::new(),
    }
}

#[test]
fn markdown_has_summary_then_transcript() {
    let s = summary("## 决定\n- 改到周一 [10:02](tmee://cite/1)\n");
    assert_eq!(
        markdown(&meeting(), "Dec 21, 10:02 · 48 min", Some(&s), &talk()),
        "# Release sync\n\nDec 21, 10:02 · 48 min\n\n## 决定\n- 改到周一 10:02\n\n## Transcript\n\n\
         **10:02 Others** We moved the release.\n> 我们改了发布时间。\n\n**1:02:05 Me** Okay.\n"
    );
}

#[test]
fn markdown_without_summary_or_translation() {
    let segs = [seg(TrackKind::Mic, 0, 1000, "Hello\nthere.", None)];
    assert_eq!(markdown(&meeting(), "Dec 21", None, &segs), "# Release sync\n\nDec 21\n\n## Transcript\n\n**0:00 Me** Hello there.\n");
}

#[test]
fn srt_times_and_numbering() {
    assert_eq!(
        srt(&talk(), SrtText::Original),
        "1\n00:10:02,000 --> 00:10:05,500\nWe moved the release.\n\n2\n01:02:05,040 --> 01:02:05,540\nOkay.\n\n"
    );
}

#[test]
fn srt_translation_falls_back_to_the_original_line() {
    let only = srt(&talk(), SrtText::Translation);
    assert!(only.contains("\n我们改了发布时间。\n\n2\n") && only.ends_with("\nOkay.\n\n"), "{only}");
    assert!(!only.contains("We moved"));
    let both = srt(&talk(), SrtText::Both);
    assert!(both.contains("\n我们改了发布时间。\nWe moved the release.\n\n2\n") && both.ends_with(",540\nOkay.\n\n"), "{both}");
}

#[test]
fn an_empty_line_never_ends_a_cue() {
    let segs = [seg(TrackKind::Mic, 0, 1000, "one\n\ntwo", None), seg(TrackKind::Mic, 1000, 2000, "  ", None), seg(TrackKind::Mic, 2000, 3000, "three", None)];
    assert_eq!(srt(&segs, SrtText::Original), "1\n00:00:00,000 --> 00:00:01,000\none two\n\n2\n00:00:02,000 --> 00:00:03,000\nthree\n\n");
}

#[test]
fn file_names_are_safe() {
    assert_eq!(file_name("Release sync", "md"), "Release sync.md");
    assert_eq!(file_name("../a/b: c\n", "srt"), "ab c.srt");
    assert_eq!(file_name(" ... ", "md"), "Meeting.md");
    assert_eq!(file_name("", "zh-Hans.srt"), "Meeting.zh-Hans.srt");
    assert_eq!(file_name(&"a".repeat(300), "md").len(), 103);
    let long = file_name(&"会".repeat(300), "zh-Hans.srt");
    assert!(long.len() <= 255 && long.starts_with("会会"), "file systems count bytes: {}", long.len());
}

#[test]
fn citations_become_times() {
    assert_eq!(plain_citations("- moved [10:02](tmee://cite/3) [1:00:05](tmee://cite/40)\n- [x](y)"), "- moved 10:02 1:00:05\n- [x](y)");
    assert_eq!(plain_citations("](tmee://cite/"), "](tmee://cite/");
    assert_eq!(plain_citations(""), "");
}
