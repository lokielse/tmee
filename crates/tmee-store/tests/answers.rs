use rusqlite::Connection;
use tempfile::TempDir;
use tmee_model::{AnswerId, AudioPreset, MeetingId};
use tmee_store::{Answer, Citation, Library, NewMeeting};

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

fn answer(m: &MeetingId, created_at: i64, question: &str) -> Answer {
    Answer {
        id: AnswerId::new(),
        meeting: m.clone(),
        created_at,
        question: question.into(),
        provider: "Claude Code".into(),
        model: "sonnet".into(),
        prompt_version: 1,
        body: "Monday [0:01](tmee://cite/2)".into(),
        citations: vec![Citation { n: 2, start_ms: 1500, speaker: "Others".into(), text: "Ship Monday.".into() }],
    }
}

#[test]
fn answers_come_back_in_the_order_they_were_asked() {
    let (_d, l) = lib();
    let (m, other) = (meeting(&l), meeting(&l));
    // Asked within the same millisecond: the order of saving decides.
    let asked = [answer(&m, 5, "When do we ship?"), answer(&m, 5, "Who owns it?"), answer(&m, 9, "And the tests?")];
    for a in &asked {
        l.save_answer(a).unwrap();
    }
    l.save_answer(&answer(&other, 7, "Elsewhere?")).unwrap();
    assert_eq!(l.answers(&m).unwrap(), asked);
}

#[test]
fn clearing_forgets_the_answers_of_one_meeting() {
    let (_d, l) = lib();
    let (m, other) = (meeting(&l), meeting(&l));
    l.save_answer(&answer(&m, 1, "a")).unwrap();
    l.save_answer(&answer(&m, 2, "b")).unwrap();
    let kept = answer(&other, 3, "c");
    l.save_answer(&kept).unwrap();
    l.clear_answers(&m).unwrap();
    assert!(l.answers(&m).unwrap().is_empty());
    assert_eq!(l.answers(&other).unwrap(), vec![kept]);
}

#[test]
fn answers_are_deleted_with_their_meeting() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("tmee.sqlite");
    let l = Library::open(&db, &d.path().join("Library")).unwrap();
    let m = meeting(&l);
    l.save_answer(&answer(&m, 1, "a")).unwrap();
    l.delete_meeting(&m).unwrap();
    drop(l);
    let left: i64 = Connection::open(&db).unwrap().query_row("SELECT count(*) FROM answers", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0);
}

#[test]
fn a_library_from_before_answers_gains_them() {
    let d = tempfile::tempdir().unwrap();
    let (db, media) = (d.path().join("tmee.sqlite"), d.path().join("Library"));
    let m = meeting(&Library::open(&db, &media).unwrap());
    // As version 0.3.0 left it.
    Connection::open(&db).unwrap().execute_batch("DROP TABLE voiceprints; ALTER TABLE previous_transcripts DROP COLUMN voiceprints; DROP TABLE folder_answers; DROP TABLE answers; ALTER TABLE folders DROP COLUMN meeting_language; PRAGMA user_version = 4;").unwrap();
    let l = Library::open(&db, &media).unwrap();
    assert!(l.answers(&m).unwrap().is_empty());
    let a = answer(&m, 1, "a");
    l.save_answer(&a).unwrap();
    assert_eq!(l.answers(&m).unwrap(), vec![a]);
}
