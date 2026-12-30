//! TranscriptModel: the one transcript the captions panel, the live view and the meeting page show.

use std::time::Instant;

use tmee_app::transcript::{LineKey, LiveStatus, TranscriptModel};
use tmee_core::live::LiveEvent;
use tmee_model::live::{Segment, SegmentId};
use tmee_model::{AudioPreset, MeetingId, TrackKind};

fn seg(track: TrackKind, start_ms: i64, text: &str) -> Segment {
    Segment {
        speaker: None,
        id: SegmentId::new(),
        meeting: MeetingId("m".into()),
        track,
        start_ms,
        end_ms: start_ms + 1000,
        text: text.into(),
        translation: None,
    }
}

fn partial(track: TrackKind, start_ms: i64, text: &str) -> LiveEvent {
    LiveEvent::Partial { track, text: text.into(), start_ms }
}

#[test]
fn final_replaces_partial_of_same_track_only() {
    let mut m = TranscriptModel::new(AudioPreset::SystemAndMic);
    assert!(m.apply(&partial(TrackKind::Mic, 100, "hel")));
    assert!(m.apply(&partial(TrackKind::System, 200, "wor")));
    assert!(m.apply(&partial(TrackKind::Mic, 100, "hello th")), "a newer partial replaces the old one");
    assert_eq!(m.lines().len(), 2, "one partial per track");
    assert_eq!(m.lines()[0].text, "hello th");
    assert_eq!(m.lines()[0].speaker, "Me");
    assert!(m.lines()[0].partial);

    let s = seg(TrackKind::Mic, 100, "Hello there.");
    assert!(m.apply(&LiveEvent::Final(s.clone())));
    let keys: Vec<_> = m.lines().iter().map(|l| l.key.clone()).collect();
    assert_eq!(keys, vec![LineKey::Segment(s.id.clone()), LineKey::Partial(TrackKind::System)], "partials stay after all finals");
    assert!(!m.lines()[0].partial);
    assert_eq!(m.lines()[1].speaker, "Others");
    assert_eq!(m.lines()[1].text, "wor");
}

#[test]
fn a_partial_without_text_is_no_line() {
    let mut m = TranscriptModel::new(AudioPreset::MicOnly);
    assert!(!m.apply(&partial(TrackKind::Mic, 0, "")));
    assert!(m.lines().is_empty());
    assert!(m.apply(&partial(TrackKind::Mic, 0, "Hel")));
    assert!(m.apply(&partial(TrackKind::Mic, 0, " ")));
    assert!(m.lines().is_empty());
}

#[test]
fn finals_sorted_by_start() {
    let mut m = TranscriptModel::new(AudioPreset::MicOnly);
    for (start, text) in [(3000, "c"), (1000, "a"), (2000, "b"), (2000, "b2")] {
        m.apply(&LiveEvent::Final(seg(TrackKind::Mic, start, text)));
    }
    let texts: Vec<_> = m.lines().iter().map(|l| l.text.as_str()).collect();
    assert_eq!(texts, vec!["a", "b", "b2", "c"], "equal starts keep arrival order");
    assert!(m.lines().iter().all(|l| l.speaker == "Room"));

    let segs = [seg(TrackKind::System, 500, "y"), seg(TrackKind::Mic, 100, "x")];
    let loaded = TranscriptModel::from_segments(&segs, AudioPreset::SystemAndMic);
    let texts: Vec<_> = loaded.lines().iter().map(|l| l.text.as_str()).collect();
    assert_eq!(texts, vec!["x", "y"]);
    assert_eq!(loaded.status(), LiveStatus::Idle);
}

#[test]
fn translated_fills_line() {
    let mut m = TranscriptModel::new(AudioPreset::SystemAndMic);
    let a = seg(TrackKind::System, 0, "Hi");
    let b = seg(TrackKind::Mic, 1000, "Bye");
    m.apply(&LiveEvent::Final(a.clone()));
    m.apply(&LiveEvent::Final(b.clone()));
    assert!(m.apply(&LiveEvent::Translated { id: a.id.clone(), text: "你好".into() }));
    assert_eq!(m.lines()[0].translation.as_deref(), Some("你好"));
    assert_eq!(m.lines()[1].translation, None);
    assert!(!m.apply(&LiveEvent::Translated { id: SegmentId::new(), text: "?".into() }), "unknown ids change nothing");

    let mut done = b.clone();
    done.translation = Some("再见".into());
    let loaded = TranscriptModel::from_segments(&[done], AudioPreset::SystemAndMic);
    assert_eq!(loaded.lines()[0].translation.as_deref(), Some("再见"));

    assert_eq!(m.translation_hint(), None);
    assert!(m.apply(&LiveEvent::TranslationUnavailable("Download Chinese".into())));
    let hint = |by_provider| Some(tmee_app::transcript::TranslationHint { text: "Download Chinese".into(), by_provider });
    assert_eq!(m.translation_hint(), hint(false), "macOS translates: its settings have the download");
    // It works after all.
    assert!(m.apply(&LiveEvent::Translated { id: b.id.clone(), text: "再见".into() }));
    assert_eq!(m.translation_hint(), None);

    let mut by_provider = TranscriptModel::new(AudioPreset::SystemAndMic).translated_by_provider(true);
    assert!(by_provider.apply(&LiveEvent::TranslationUnavailable("OpenAI didn't accept the API key.".into())));
    assert!(by_provider.translation_hint().is_some_and(|h| h.by_provider), "Tmee's own settings fix a provider");
}

#[test]
fn status_follows_pipeline_events() {
    let mut m = TranscriptModel::new(AudioPreset::SystemAndMic);
    assert_eq!(m.status(), LiveStatus::Idle);
    assert!(m.apply(&LiveEvent::Preparing));
    assert_eq!(m.status(), LiveStatus::Preparing);
    assert!(m.apply(&LiveEvent::Listening));
    assert_eq!(m.status(), LiveStatus::Listening);
    m.apply(&partial(TrackKind::Mic, 0, "x"));
    // One track failing leaves the other one listening; its partial goes away.
    assert!(m.apply(&LiveEvent::SttFailed { track: Some(TrackKind::Mic), reason: "died".into() }));
    assert_eq!(m.status(), LiveStatus::Listening);
    assert!(m.lines().is_empty());
    assert!(m.apply(&LiveEvent::SttFailed { track: None, reason: "no model".into() }));
    assert_eq!(m.status(), LiveStatus::Failed("no model".into()));
}

#[test]
fn line_at_picks_last_started() {
    let mut m = TranscriptModel::new(AudioPreset::SystemAndMic);
    assert_eq!(m.line_at(0), None);
    for start in [1000, 2000, 3000] {
        m.apply(&LiveEvent::Final(seg(TrackKind::Mic, start, "x")));
    }
    m.apply(&partial(TrackKind::System, 3500, "p"));
    assert_eq!(m.line_at(999), None);
    assert_eq!(m.line_at(1000), Some(0));
    assert_eq!(m.line_at(2999), Some(1));
    assert_eq!(m.line_at(3000), Some(2));
    assert_eq!(m.line_at(9000), Some(2), "partials are never picked");
}

#[test]
fn model_handles_20k_lines_quickly() {
    // Deterministic shuffle (LCG) of 20 000 start times.
    let mut starts: Vec<i64> = (0..20_000).map(|i| i * 1000).collect();
    let mut x: u64 = 42;
    for i in (1..starts.len()).rev() {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        starts.swap(i, (x >> 33) as usize % (i + 1));
    }
    let events: Vec<_> = starts.iter().map(|&s| LiveEvent::Final(seg(TrackKind::System, s, "words words words"))).collect();

    let mut m = TranscriptModel::new(AudioPreset::SystemAndMic);
    let t = Instant::now();
    for ev in &events {
        m.apply(ev);
    }
    let took = t.elapsed();
    assert!(took.as_secs_f64() < 1.0, "20k finals took {took:?}");
    assert_eq!(m.lines().len(), 20_000);
    assert!(m.lines().windows(2).all(|w| w[0].start_ms <= w[1].start_ms));
    assert_eq!(m.line_at(12_345_678), Some(12_345));
}

fn failed(track: TrackKind, reason: &str) -> LiveEvent {
    LiveEvent::SttFailed { track: Some(track), reason: reason.into() }
}

#[test]
fn the_only_track_failing_is_a_failure() {
    let mut m = TranscriptModel::new(AudioPreset::MicOnly);
    m.apply(&LiveEvent::Listening);
    assert!(m.apply(&failed(TrackKind::Mic, "died")));
    assert_eq!(m.status(), LiveStatus::Failed("died".into()));
}

#[test]
fn both_tracks_failing_is_a_failure() {
    let mut m = TranscriptModel::new(AudioPreset::SystemAndMic);
    m.apply(&LiveEvent::Listening);
    m.apply(&failed(TrackKind::System, "first"));
    m.apply(&failed(TrackKind::System, "first again"));
    assert_eq!(m.status(), LiveStatus::Listening, "the microphone is still transcribed");
    assert!(m.apply(&failed(TrackKind::Mic, "second")));
    assert_eq!(m.status(), LiveStatus::Failed("second".into()));
}

/// A track can fail before the pipeline says it is listening.
#[test]
fn listening_after_every_track_failed_is_ignored() {
    let mut m = TranscriptModel::new(AudioPreset::MicOnly);
    m.apply(&failed(TrackKind::Mic, "died"));
    assert!(!m.apply(&LiveEvent::Listening));
    assert_eq!(m.status(), LiveStatus::Failed("died".into()));
}

/// The microphone heard the speakers: what it repeated is no line.
#[test]
fn an_echo_takes_its_line_or_its_partial_away() {
    let mut m = TranscriptModel::new(AudioPreset::SystemAndMic);
    let (mine, echo, theirs) = (seg(TrackKind::Mic, 100, "Wait."), seg(TrackKind::Mic, 1200, "the plan is"), seg(TrackKind::System, 1000, "So the plan is to ship."));
    for s in [&mine, &echo] {
        m.apply(&LiveEvent::Final(s.clone()));
    }
    m.apply(&partial(TrackKind::Mic, 2500, "to ship"));
    m.apply(&partial(TrackKind::System, 1000, "So the plan"));

    // The final that came before the sentence it repeats. The partials are other speech.
    assert!(m.apply(&LiveEvent::Echo { id: Some(echo.id.clone()) }));
    let keys = |m: &TranscriptModel| m.lines().iter().map(|l| l.key.clone()).collect::<Vec<_>>();
    assert_eq!(keys(&m), [LineKey::Segment(mine.id.clone()), LineKey::Partial(TrackKind::Mic), LineKey::Partial(TrackKind::System)]);
    assert!(!m.apply(&LiveEvent::Echo { id: Some(echo.id.clone()) }), "nothing to take away twice");

    // Finals still go where they belong, before the partials.
    assert!(m.apply(&LiveEvent::Final(theirs.clone())));
    assert_eq!(keys(&m), [LineKey::Segment(mine.id.clone()), LineKey::Segment(theirs.id.clone()), LineKey::Partial(TrackKind::Mic)]);
    assert_eq!(m.line_at(5_000), Some(1));

    // A partial of the microphone that ends as an echo, without a final.
    assert!(m.apply(&LiveEvent::Echo { id: None }));
    assert_eq!(keys(&m), [LineKey::Segment(mine.id.clone()), LineKey::Segment(theirs.id.clone())]);
    assert!(!m.apply(&LiveEvent::Echo { id: None }));
    // A translation that is late for a line that is gone changes nothing.
    assert!(!m.apply(&LiveEvent::Translated { id: echo.id, text: "计划是".into() }));
}
