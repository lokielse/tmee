use rusqlite::Connection;
use tempfile::TempDir;
use tmee_model::live::{Segment, SegmentId};
use tmee_model::{AudioPreset, MeetingId, TrackKind};
use tmee_store::{Library, NewMeeting};

fn lib() -> (TempDir, Library) {
    let d = tempfile::tempdir().unwrap();
    let l = Library::open(&d.path().join("tmee.sqlite"), &d.path().join("Library")).unwrap();
    (d, l)
}

fn meeting(l: &Library) -> MeetingId {
    l.create_meeting(NewMeeting {
        folder: l.inbox(),
        title: "m".into(),
        started_at: 1,
        audio_preset: AudioPreset::SystemAndMic,
        video: None,
    })
    .unwrap()
    .id
}

fn seg(m: &MeetingId, track: TrackKind, start: i64, text: &str) -> Segment {
    Segment {
        speaker: None,
        id: SegmentId::new(),
        meeting: m.clone(),
        track,
        start_ms: start,
        end_ms: start + 500,
        text: text.into(),
        translation: None,
    }
}

#[test]
fn v1_database_migrates() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("tmee.sqlite");
    {
        let c = Connection::open(&db).unwrap();
        c.execute_batch(
            "CREATE TABLE folders (id TEXT PRIMARY KEY, name TEXT NOT NULL, created_at INTEGER NOT NULL, is_inbox INTEGER NOT NULL DEFAULT 0);
             CREATE UNIQUE INDEX folders_one_inbox ON folders(is_inbox) WHERE is_inbox = 1;
             CREATE TABLE meetings (id TEXT PRIMARY KEY, folder_id TEXT NOT NULL REFERENCES folders(id), title TEXT NOT NULL,
                started_at INTEGER NOT NULL, ended_at INTEGER, duration_ms INTEGER, status TEXT NOT NULL, audio_preset TEXT NOT NULL, video TEXT);
             CREATE TABLE tracks (meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE, kind TEXT NOT NULL, file_name TEXT NOT NULL,
                start_offset_ms INTEGER NOT NULL, sample_rate INTEGER NOT NULL, channels INTEGER NOT NULL, PRIMARY KEY (meeting_id, kind));
             INSERT INTO folders VALUES ('00000000-0000-0000-0000-000000000001', 'Inbox', 1, 1);
             INSERT INTO meetings VALUES ('00000000-0000-0000-0000-000000000002', '00000000-0000-0000-0000-000000000001', 'old', 5, NULL, NULL, 'ready', 'mic_only', NULL);
             PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    let l = Library::open(&db, &d.path().join("Library")).unwrap();
    let c = Connection::open(&db).unwrap();
    assert_eq!(c.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)).unwrap(), 8);
    let m = l.meeting(&"00000000-0000-0000-0000-000000000002".parse().unwrap()).unwrap();
    assert_eq!(m.language, None);
    assert_eq!(m.translate_to, None);
}

#[test]
fn segments_roundtrip_in_time_order() {
    let (_d, l) = lib();
    let m = meeting(&l);
    let (c, a, b) = (seg(&m, TrackKind::Mic, 3000, "c"), seg(&m, TrackKind::System, 1000, "a"), seg(&m, TrackKind::Mic, 2000, "b"));
    for s in [&c, &a, &b] {
        l.add_segment(s).unwrap();
    }
    assert_eq!(l.segments(&m).unwrap(), vec![a, b, c]);
}

#[test]
fn set_translation_updates_one_segment() {
    let (_d, l) = lib();
    let m = meeting(&l);
    let (a, b) = (seg(&m, TrackKind::Mic, 1, "a"), seg(&m, TrackKind::Mic, 2, "b"));
    l.add_segment(&a).unwrap();
    l.add_segment(&b).unwrap();
    l.set_translation(&a.id, "甲").unwrap();
    let got = l.segments(&m).unwrap();
    assert_eq!(got[0].translation.as_deref(), Some("甲"));
    assert_eq!(got[1].translation, None);
    assert!(l.set_translation(&SegmentId::new(), "x").is_err());
}

#[test]
fn replace_segments_is_atomic() {
    let (_d, l) = lib();
    let m = meeting(&l);
    let old = seg(&m, TrackKind::Mic, 1, "old");
    l.add_segment(&old).unwrap();
    let dup = seg(&m, TrackKind::Mic, 2, "dup");
    assert!(l.replace_segments(&m, &[dup.clone(), dup]).is_err());
    assert_eq!(l.segments(&m).unwrap(), vec![old]);
    let new = seg(&m, TrackKind::Mic, 5, "new");
    l.replace_segments(&m, std::slice::from_ref(&new)).unwrap();
    assert_eq!(l.segments(&m).unwrap(), vec![new]);
}

#[test]
fn delete_meeting_removes_segments() {
    let (d, l) = lib();
    let m = meeting(&l);
    l.add_segment(&seg(&m, TrackKind::Mic, 1, "a")).unwrap();
    l.delete_meeting(&m).unwrap();
    let c = Connection::open(d.path().join("tmee.sqlite")).unwrap();
    assert_eq!(c.query_row("SELECT COUNT(*) FROM segments", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[test]
fn transcript_json_matches_rows() {
    let (_d, l) = lib();
    let m = meeting(&l);
    l.set_meeting_languages(&m, "en-US", Some("zh-Hans")).unwrap();
    let mut a = seg(&m, TrackKind::System, 10, "hello");
    a.translation = Some("你好".into());
    l.add_segment(&a).unwrap();
    l.write_transcript_json(&m).unwrap();
    let dir = l.meeting_dir(&m);
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("transcript.json")).unwrap()).unwrap();
    assert_eq!(v["language"], "en-US");
    assert_eq!(v["translate_to"], "zh-Hans");
    let segs: Vec<Segment> = serde_json::from_value(v["segments"].clone()).unwrap();
    assert_eq!(segs, vec![a]);
    assert!(!dir.join("transcript.json.tmp").exists());
}

#[test]
fn search_is_literal_and_follows_translation_and_deletion() {
    let (_d, l) = lib();
    let a = meeting(&l);
    let b = meeting(&l);
    let s = seg(&a, TrackKind::System, 700, "Launch \"beta\"");
    l.add_segment(&s).unwrap();
    l.add_segment(&seg(&b, TrackKind::Mic, 1, "launch")).unwrap();
    assert_eq!(l.search("LAUNCH").unwrap().len(), 2);
    assert_eq!(l.search("\"beta\"").unwrap()[0].start_ms, 700);
    l.set_translation(&s.id, "周一发布").unwrap();
    for q in ["发布", "一发布"] {
        assert_eq!(l.search(q).unwrap()[0].excerpt, "周一发布");
    }
    l.delete_meeting(&a).unwrap();
    assert!(l.search("一发布").unwrap().is_empty());
}

#[test]
fn restore_preserves_renames_and_translation_without_affecting_other_meetings() {
    let (_d, l) = lib();
    let a = meeting(&l);
    let b = meeting(&l);
    for m in [&a, &b] {
        let mut line = seg(m, TrackKind::System, 20, "old");
        line.speaker = Some(tmee_model::live::Speaker {
            cluster: 1,
            name: "Speaker 1".into(),
        });
        line.translation = Some("旧".into());
        l.add_segment(&line).unwrap();
    }
    l.rename_speaker(&a, 1, "Jane").unwrap();
    let before = l.segments(&a).unwrap();
    assert_eq!(before[0].speaker.as_ref().unwrap().name, "Jane");
    assert_eq!(l.recent_speakers(&["Speaker {number}"]).unwrap(), ["Jane"]);
    assert_eq!(l.segments(&b).unwrap()[0].speaker.as_ref().unwrap().name, "Speaker 1");
    l.save_review(&a, &before, &[seg(&a, TrackKind::System, 30, "new")]).unwrap();
    assert!(l.has_previous(&a).unwrap());
    assert!(l.save_review(&a, &before, &before).is_err());
    l.restore_previous(&a).unwrap();
    assert_eq!(l.segments(&a).unwrap(), before);
    assert!(l.search("new").unwrap().is_empty());
}

#[test]
fn recent_names_are_the_ones_speakers_were_given_newest_first() {
    let (_d, l) = lib();
    // A meeting that started at `started_at`, with a line of each speaker.
    let spoken = |l: &Library, started_at: i64, speakers: &[(i64, &str)]| {
        let m = l.create_meeting(NewMeeting { folder: l.inbox(), title: "m".into(), started_at, audio_preset: AudioPreset::SystemAndMic, video: None }).unwrap().id;
        for (i, &(cluster, name)) in speakers.iter().enumerate() {
            let mut line = seg(&m, TrackKind::System, i as i64 * 1000, "hi");
            line.speaker = Some(tmee_model::live::Speaker { cluster, name: name.into() });
            l.add_segment(&line).unwrap();
        }
    };
    let defaults = ["Speaker {number}", "说话人 {number}"];
    assert!(l.recent_speakers(&defaults).unwrap().is_empty());
    // Told apart while Tmee spoke English, and while it spoke Chinese; two of them were named.
    spoken(&l, 100, &[(1, "Speaker 1"), (2, "Jane"), (3, "Speaker 3")]);
    spoken(&l, 300, &[(1, "说话人 1"), (2, "Priya"), (3, "说话人 3"), (12, "说话人 12")]);
    spoken(&l, 200, &[(1, "Jane"), (2, "Omar")]);
    assert_eq!(l.recent_speakers(&defaults).unwrap(), ["Priya", "Jane", "Omar"], "the newest meeting's first, each once");
    assert_eq!(l.recent_speakers(&["Speaker {number}"]).unwrap(), ["Priya", "说话人 1", "说话人 12", "说话人 3", "Jane", "Omar"]);
    // A name like a default one is a name when it is not that speaker's number.
    spoken(&l, 400, &[(1, "Speaker 2"), (2, "说话人 1")]);
    assert_eq!(l.recent_speakers(&defaults).unwrap(), ["Speaker 2", "说话人 1", "Priya", "Jane", "Omar"]);
    // Eight at most.
    spoken(&l, 500, &[(1, "A"), (2, "B"), (3, "C"), (4, "D"), (5, "E"), (6, "F"), (7, "G")]);
    assert_eq!(l.recent_speakers(&defaults).unwrap(), ["A", "B", "C", "D", "E", "F", "G", "Speaker 2"]);

    // A name that was given stays one when a later meeting has a speaker of that number whom
    // nobody named.
    let (_d, l) = lib();
    spoken(&l, 100, &[(3, "Speaker 1")]);
    spoken(&l, 200, &[(1, "Speaker 1")]);
    assert_eq!(l.recent_speakers(&defaults).unwrap(), ["Speaker 1"]);
}

#[test]
fn segments_can_be_added_after_a_meeting_with_segments_was_deleted() {
    let (d, l) = lib();
    let a = meeting(&l);
    for i in 0..3 {
        l.add_segment(&seg(&a, TrackKind::System, i, "Launch on Monday")).unwrap();
    }
    l.delete_meeting(&a).unwrap();
    let c = Connection::open(d.path().join("tmee.sqlite")).unwrap();
    assert_eq!(c.query_row("SELECT COUNT(*) FROM transcript_index", [], |r| r.get::<_, i64>(0)).unwrap(), 0, "the index keeps no rows of deleted segments");
    // New segments reuse the row ids of the deleted ones.
    let b = meeting(&l);
    l.add_segment(&seg(&b, TrackKind::Mic, 5, "Ship on Friday")).unwrap();
    assert!(l.search("Monday").unwrap().is_empty());
    assert_eq!(l.search("Friday").unwrap().len(), 1);
}

#[test]
fn restoring_without_an_earlier_transcript_says_so() {
    let (_d, l) = lib();
    let m = meeting(&l);
    l.add_segment(&seg(&m, TrackKind::System, 1, "only")).unwrap();
    assert!(!l.has_previous(&m).unwrap());
    assert_eq!(l.restore_previous(&m).unwrap_err().to_string(), "There is no earlier transcript to restore.");
    assert_eq!(l.segments(&m).unwrap().len(), 1);
}

#[test]
fn a_refused_review_says_why_in_a_sentence_of_its_own() {
    let (_d, l) = lib();
    let m = meeting(&l);
    let mut line = seg(&m, TrackKind::System, 1, "old");
    line.speaker = Some(tmee_model::live::Speaker { cluster: 1, name: "Speaker 1".into() });
    l.add_segment(&line).unwrap();
    let before = l.segments(&m).unwrap();

    // Nothing to replace the transcript with.
    assert_eq!(l.save_review(&m, &before, &[]).unwrap_err().to_string(), "The new transcript is empty, so the current one was kept.");
    // The transcript is not the one the work started from.
    let stale = [seg(&m, TrackKind::System, 1, "something else")];
    assert_eq!(l.save_review(&m, &stale, &before).unwrap_err().to_string(), "Transcript changed. Please try again.");
    assert_eq!(l.rename_speaker(&m, 1, " ").unwrap_err().to_string(), "Use a name of 1–60 characters on one line.");
    assert_eq!(l.segments(&m).unwrap(), before);
    assert!(!l.has_previous(&m).unwrap());
}

#[test]
fn a_removed_segment_is_gone_from_the_transcript_and_the_search() {
    let (_d, l) = lib();
    let m = meeting(&l);
    let (kept, echo) = (seg(&m, TrackKind::System, 0, "ship on Friday"), seg(&m, TrackKind::Mic, 100, "ship on Friday"));
    l.add_segment(&kept).unwrap();
    l.add_segment(&echo).unwrap();
    assert_eq!(l.search("Friday").unwrap().len(), 2);
    l.remove_segment(&echo.id).unwrap();
    assert_eq!(l.segments(&m).unwrap(), [kept]);
    assert_eq!(l.search("Friday").unwrap().len(), 1);
    // Twice is as good as once.
    l.remove_segment(&echo.id).unwrap();
    assert_eq!(l.segments(&m).unwrap().len(), 1);
}
