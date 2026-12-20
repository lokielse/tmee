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
fn v1_database_migrates_to_v2() {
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
    assert_eq!(c.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)).unwrap(), 2);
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
