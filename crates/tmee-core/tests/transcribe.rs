//! Transcribing a finished meeting from its track files with a scripted engine.

use tmee_core::transcribe::transcribe_meeting;
use tmee_model::fake::{FakeStt, FakeTranslator};
use tmee_model::live::{Segment, SegmentId, SttUpdate};
use tmee_model::{AudioPreset, MeetingId, TrackKind};
use tmee_store::{Library, NewMeeting, TrackRecord};

fn upd(text: &str, start_s: f64, end_s: f64) -> SttUpdate {
    SttUpdate { is_final: true, text: text.into(), start_s, end_s }
}

/// A meeting with a system track (offset 0) and a mic track (offset 250 ms), both files present.
fn setup() -> (tempfile::TempDir, Library, MeetingId) {
    let d = tempfile::tempdir().unwrap();
    let l = Library::open(&d.path().join("tmee.sqlite"), &d.path().join("Library")).unwrap();
    let id = l
        .create_meeting(NewMeeting { folder: l.inbox(), title: "t".into(), started_at: 1_000, audio_preset: AudioPreset::SystemAndMic, video: None })
        .unwrap()
        .id;
    let dir = l.meeting_dir(&id);
    std::fs::create_dir_all(&dir).unwrap();
    for (kind, name, off) in [(TrackKind::System, "system.m4a", 0), (TrackKind::Mic, "mic.m4a", 250)] {
        std::fs::write(dir.join(name), b"audio").unwrap();
        l.add_track(&id, TrackRecord { kind, file_name: name.into(), start_offset_ms: off, sample_rate: 48_000, channels: 1 }).unwrap();
    }
    (d, l, id)
}

fn old_segment(id: &MeetingId) -> Segment {
    Segment { speaker: None, id: SegmentId::new(), meeting: id.clone(), track: TrackKind::Mic, start_ms: 5, end_ms: 9, text: "live".into(), translation: None }
}

#[test]
fn offsets_are_applied_per_track() {
    let (_d, l, id) = setup();
    let stt = FakeStt::new()
        .file_result_for("mic.m4a", Ok(vec![upd("hello", 1.0, 2.0)]))
        .file_result_for("system.m4a", Ok(vec![upd("hi", 0.5, 1.5)]));
    assert_eq!(transcribe_meeting(&l, &id, &stt, "en-US", None).unwrap(), 2);
    let segs = l.segments(&id).unwrap();
    let mic = segs.iter().find(|s| s.track == TrackKind::Mic).unwrap();
    assert_eq!((mic.start_ms, mic.end_ms, mic.text.as_str()), (1250, 2250, "hello"));
    let sys = segs.iter().find(|s| s.track == TrackKind::System).unwrap();
    assert_eq!((sys.start_ms, sys.end_ms), (500, 1500));
    assert_eq!(l.meeting(&id).unwrap().language.as_deref(), Some("en-US"));
    assert!(l.meeting_dir(&id).join("transcript.json").exists());
}

#[test]
fn replaces_live_segments() {
    let (_d, l, id) = setup();
    l.add_segment(&old_segment(&id)).unwrap();
    let stt = FakeStt::new().file_result_for("mic.m4a", Ok(vec![upd("new", 0.0, 1.0)])).file_result_for("system.m4a", Ok(vec![]));
    assert_eq!(transcribe_meeting(&l, &id, &stt, "en-US", Some(&FakeTranslator::new())).unwrap(), 1);
    let segs = l.segments(&id).unwrap();
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].text, "new");
    assert_eq!(segs[0].translation.as_deref(), Some("[zh] new"));
}

#[test]
fn one_failing_track_still_saves_the_other() {
    let (_d, l, id) = setup();
    let stt = FakeStt::new().file_result_for("system.m4a", Err("boom".into())).file_result_for("mic.m4a", Ok(vec![upd("kept", 0.0, 1.0)]));
    assert_eq!(transcribe_meeting(&l, &id, &stt, "en-US", None).unwrap(), 1);
    assert_eq!(l.segments(&id).unwrap()[0].text, "kept");
}

#[test]
fn all_tracks_failing_is_an_error_and_keeps_old_segments() {
    let (_d, l, id) = setup();
    l.add_segment(&old_segment(&id)).unwrap();
    let stt = FakeStt::new().file_result_for("system.m4a", Err("no model".into())).file_result_for("mic.m4a", Err("no model".into()));
    assert_eq!(transcribe_meeting(&l, &id, &stt, "en-US", None).unwrap_err(), "no model");
    let segs = l.segments(&id).unwrap();
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].text, "live");
    assert_eq!(l.meeting(&id).unwrap().language, None);
}

fn segment(id: &MeetingId, track: TrackKind, start_ms: i64, text: &str) -> Segment {
    Segment { speaker: None, id: SegmentId::new(), meeting: id.clone(), track, start_ms, end_ms: start_ms + 100, text: text.into(), translation: Some("译".into()) }
}

fn texts(l: &Library, id: &MeetingId) -> Vec<String> {
    l.segments(id).unwrap().into_iter().map(|s| s.text).collect()
}

#[test]
fn a_failed_track_keeps_its_old_segments() {
    let (_d, l, id) = setup();
    let kept = segment(&id, TrackKind::System, 5000, "old system");
    l.add_segment(&kept).unwrap();
    l.add_segment(&segment(&id, TrackKind::Mic, 100, "old mic")).unwrap();
    let stt = FakeStt::new().file_result_for("system.m4a", Err("boom".into())).file_result_for("mic.m4a", Ok(vec![upd("new mic", 0.0, 1.0)]));
    assert_eq!(transcribe_meeting(&l, &id, &stt, "en-US", None).unwrap(), 1);
    assert_eq!(texts(&l, &id), ["new mic", "old system"]);
    assert_eq!(l.segments(&id).unwrap()[1], kept, "translation and id included");
    let json = std::fs::read_to_string(l.meeting_dir(&id).join("transcript.json")).unwrap();
    assert!(json.contains("old system") && json.contains("new mic"));
}

/// Its file is gone, so nothing better can be said about that track.
#[test]
fn a_track_without_a_file_keeps_its_old_segments() {
    let (_d, l, id) = setup();
    l.add_segment(&segment(&id, TrackKind::System, 0, "old system")).unwrap();
    std::fs::remove_file(l.meeting_dir(&id).join("system.m4a")).unwrap();
    let stt = FakeStt::new().file_result(vec![upd("new mic", 0.0, 1.0)]);
    assert_eq!(transcribe_meeting(&l, &id, &stt, "en-US", None).unwrap(), 1);
    assert_eq!(texts(&l, &id), ["old system", "new mic"]);
}

#[test]
fn a_result_without_text_keeps_the_old_transcript() {
    let (_d, l, id) = setup();
    l.add_segment(&segment(&id, TrackKind::System, 0, "old system")).unwrap();
    l.add_segment(&segment(&id, TrackKind::Mic, 100, "old mic")).unwrap();
    for stt in [FakeStt::new(), FakeStt::new().file_result(vec![upd(" \n", 0.0, 1.0)]), FakeStt::new().file_result_for("mic.m4a", Err("boom".into()))] {
        assert_eq!(transcribe_meeting(&l, &id, &stt, "en-US", None).unwrap(), 0);
        assert_eq!(texts(&l, &id), ["old system", "old mic"]);
    }
}

#[test]
fn text_is_trimmed_and_blank_finals_are_dropped() {
    let (_d, l, id) = setup();
    let stt = FakeStt::new().file_result_for("system.m4a", Ok(vec![upd(" Hello. ", 0.0, 1.0), upd("  ", 1.0, 2.0), upd("", 2.0, 3.0)]));
    assert_eq!(transcribe_meeting(&l, &id, &stt, "en-US", None).unwrap(), 1);
    assert_eq!(texts(&l, &id), ["Hello."]);
}

#[test]
fn a_track_without_text_keeps_its_old_segments_when_the_other_has_text() {
    let (_d, l, id) = setup();
    l.replace_segments(&id, &[segment(&id, TrackKind::System, 100, "old system"), segment(&id, TrackKind::Mic, 200, "old mic")]).unwrap();
    for nothing in [vec![], vec![upd("  ", 0.0, 1.0)]] {
        let stt = FakeStt::new().file_result_for("system.m4a", Ok(nothing)).file_result_for("mic.m4a", Ok(vec![upd("new mic", 1.0, 2.0)]));
        assert_eq!(transcribe_meeting(&l, &id, &stt, "en-US", None), Ok(1));
        assert_eq!(texts(&l, &id), ["old system", "new mic"]);
    }
}

/// The microphone's file has what it heard of the speakers.
#[test]
fn what_the_mic_repeats_of_the_system_track_is_left_out() {
    let (_d, l, id) = setup();
    let stt = FakeStt::new()
        .file_result_for("system.m4a", Ok(vec![upd("So the plan is to ship on Friday.", 1.0, 3.0)]))
        // The mic track starts 250 ms later.
        .file_result_for("mic.m4a", Ok(vec![upd("the plan is to ship on Friday", 1.0, 2.6), upd("Sounds good to me.", 3.5, 4.5)]));
    assert_eq!(transcribe_meeting(&l, &id, &stt, "en-US", None).unwrap(), 3, "what was heard");
    let texts: Vec<_> = l.segments(&id).unwrap().into_iter().map(|s| (s.track, s.text)).collect();
    assert_eq!(texts, [(TrackKind::System, "So the plan is to ship on Friday.".to_owned()), (TrackKind::Mic, "Sounds good to me.".to_owned())]);
    let saved = std::fs::read_to_string(l.meeting_dir(&id).join("transcript.json")).unwrap();
    assert!(!saved.contains("\"the plan is to ship on Friday\""), "{saved}");
}
