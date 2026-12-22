use rusqlite::Connection;
use tempfile::TempDir;
use tmee_model::live::{Segment, SegmentId};
use tmee_model::{AudioPreset, MeetingId, SummaryId, TemplateId, TrackKind};
use tmee_store::{Citation, FolderContext, Library, NewMeeting, Summary, Template};

fn lib() -> (TempDir, Library) {
    let d = tempfile::tempdir().unwrap();
    let l = Library::open(&d.path().join("tmee.sqlite"), &d.path().join("Library")).unwrap();
    (d, l)
}

fn meeting(l: &Library) -> MeetingId {
    l.create_meeting(NewMeeting { folder: l.inbox(), title: "m".into(), started_at: 1, audio_preset: AudioPreset::SystemAndMic, video: None })
        .unwrap()
        .id
}

fn summary(m: &MeetingId, template: &str, created_at: i64, body: &str) -> Summary {
    Summary {
        id: SummaryId::new(),
        meeting: m.clone(),
        created_at,
        provider: "Claude Code".into(),
        model: "sonnet".into(),
        template_id: template.into(),
        template_name: "Default".into(),
        prompt_version: 1,
        language: "zh-Hans".into(),
        body: body.into(),
        citations: vec![Citation { n: 2, start_ms: 1500, speaker: "Others".into(), text: "Ship Monday.".into() }],
    }
}

#[test]
fn v2_library_migrates_and_keeps_meetings() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("tmee.sqlite");
    let (folder, meeting) = ("00000000-0000-0000-0000-000000000003", "00000000-0000-0000-0000-000000000002");
    Connection::open(&db)
        .unwrap()
        .execute_batch(&format!(
            "CREATE TABLE folders (id TEXT PRIMARY KEY, name TEXT NOT NULL, created_at INTEGER NOT NULL, is_inbox INTEGER NOT NULL DEFAULT 0);
             CREATE UNIQUE INDEX folders_one_inbox ON folders(is_inbox) WHERE is_inbox = 1;
             CREATE TABLE meetings (id TEXT PRIMARY KEY, folder_id TEXT NOT NULL REFERENCES folders(id), title TEXT NOT NULL,
                started_at INTEGER NOT NULL, ended_at INTEGER, duration_ms INTEGER, status TEXT NOT NULL, audio_preset TEXT NOT NULL, video TEXT,
                language TEXT, translate_to TEXT);
             CREATE TABLE tracks (meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE, kind TEXT NOT NULL, file_name TEXT NOT NULL,
                start_offset_ms INTEGER NOT NULL, sample_rate INTEGER NOT NULL, channels INTEGER NOT NULL, PRIMARY KEY (meeting_id, kind));
             CREATE TABLE segments (id TEXT PRIMARY KEY, meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
                track TEXT NOT NULL, start_ms INTEGER NOT NULL, end_ms INTEGER NOT NULL, text TEXT NOT NULL, translation TEXT);
             INSERT INTO folders VALUES ('00000000-0000-0000-0000-000000000001', 'Inbox', 1, 1), ('{folder}', 'Atlas', 2, 0);
             INSERT INTO meetings VALUES ('{meeting}', '{folder}', 'old', 5, NULL, NULL, 'ready', 'mic_only', NULL, 'en-US', 'zh-Hans');
             INSERT INTO segments VALUES ('00000000-0000-0000-0000-000000000004', '{meeting}', 'mic', 0, 500, 'hello', '你好');
             PRAGMA user_version = 2;"
        ))
        .unwrap();
    let l = Library::open(&db, &d.path().join("Library")).unwrap();
    let id = meeting.parse().unwrap();
    assert_eq!(l.meeting(&id).unwrap().title, "old");
    assert_eq!(l.segments(&id).unwrap()[0].translation.as_deref(), Some("你好"));
    assert_eq!(l.folder_context(&folder.parse().unwrap()).unwrap(), FolderContext::default());
    assert_eq!(l.folder_context(&l.inbox()).unwrap(), FolderContext::default());
    assert!(l.summaries(&id).unwrap().is_empty());
    assert!(l.templates().unwrap().is_empty());
}

#[test]
fn a_second_summary_with_the_same_template_replaces_the_first() {
    let (_d, l) = lib();
    let m = meeting(&l);
    l.save_summary(&summary(&m, "default", 1, "old")).unwrap();
    let new = summary(&m, "default", 2, "new");
    l.save_summary(&new).unwrap();
    assert_eq!(l.summaries(&m).unwrap(), vec![new]);
}

#[test]
fn summaries_with_two_templates_are_both_kept_newest_first() {
    let (_d, l) = lib();
    let m = meeting(&l);
    let (a, b) = (summary(&m, "default", 1, "a"), summary(&m, "other", 2, "b"));
    l.save_summary(&a).unwrap();
    l.save_summary(&b).unwrap();
    assert_eq!(l.summaries(&m).unwrap(), vec![b, a]);
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(l.meeting_dir(&m).join("summary.json")).unwrap()).unwrap();
    assert_eq!(v["summaries"].as_array().unwrap().len(), 2);
    assert_eq!(v["summaries"][0]["body"], "b");
}

#[test]
fn a_summary_keeps_its_quotes_when_segments_are_replaced() {
    let (_d, l) = lib();
    let m = meeting(&l);
    l.add_segment(&Segment {
        speaker: None,
        id: SegmentId::new(),
        meeting: m.clone(),
        track: TrackKind::System,
        start_ms: 1500,
        end_ms: 2000,
        text: "Ship Monday.".into(),
        translation: None,
    })
    .unwrap();
    let s = summary(&m, "default", 1, "x");
    l.save_summary(&s).unwrap();
    l.replace_segments(&m, &[]).unwrap();
    let got = l.summaries(&m).unwrap();
    assert_eq!(got[0].citations, s.citations);
}

#[test]
fn templates_are_saved_updated_and_sorted_by_name() {
    let (_d, l) = lib();
    let mut b = Template { id: TemplateId::new(), name: "b".into(), instructions: "1".into() };
    let a = Template { id: TemplateId::new(), name: "A".into(), instructions: "2".into() };
    l.save_template(&b).unwrap();
    l.save_template(&a).unwrap();
    b.instructions = "3".into();
    l.save_template(&b).unwrap();
    assert_eq!(l.templates().unwrap(), vec![a, b]);
}

#[test]
fn deleting_a_template_clears_it_from_folders() {
    let (_d, l) = lib();
    let t = Template { id: TemplateId::new(), name: "t".into(), instructions: "i".into() };
    l.save_template(&t).unwrap();
    let context = FolderContext { brief: "Billing".into(), glossary: "Priya".into(), template: Some(t.id.clone()) };
    l.set_folder_context(&l.inbox(), &context).unwrap();
    assert_eq!(l.folder_context(&l.inbox()).unwrap(), context);
    l.delete_template(&t.id).unwrap();
    assert_eq!(l.folder_context(&l.inbox()).unwrap(), FolderContext { template: None, ..context });
    assert!(l.templates().unwrap().is_empty());
}

#[test]
fn deleting_a_meeting_deletes_its_summaries() {
    let (d, l) = lib();
    let m = meeting(&l);
    l.save_summary(&summary(&m, "default", 1, "a")).unwrap();
    l.delete_meeting(&m).unwrap();
    let c = Connection::open(d.path().join("tmee.sqlite")).unwrap();
    assert_eq!(c.query_row("SELECT COUNT(*) FROM summaries", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    assert!(l.save_summary(&summary(&m, "default", 2, "b")).is_err());
}
