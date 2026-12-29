use rusqlite::Connection;
use tempfile::TempDir;
use tmee_model::live::{Segment, SegmentId};
use tmee_model::{AnswerId, AudioPreset, FolderId, MeetingId, MeetingStatus, TrackKind};
use tmee_store::{FolderAnswer, FolderCitation, Library, NewMeeting};

fn lib() -> (TempDir, Library) {
    let d = tempfile::tempdir().unwrap();
    let l = Library::open(&d.path().join("tmee.sqlite"), &d.path().join("Library")).unwrap();
    (d, l)
}

fn meeting(l: &Library, folder: &FolderId, started_at: i64, status: MeetingStatus, lines: usize) -> MeetingId {
    let id = l.create_meeting(NewMeeting { folder: folder.clone(), title: "m".into(), started_at, audio_preset: AudioPreset::SystemAndMic, video: None }).unwrap().id;
    l.set_status(&id, status).unwrap();
    for n in 0..lines as i64 {
        let line = Segment { speaker: None, id: SegmentId::new(), meeting: id.clone(), track: TrackKind::System, start_ms: n * 1000, end_ms: n * 1000 + 900, text: "Ship Monday.".into(), translation: None };
        l.add_segment(&line).unwrap();
    }
    id
}

fn answer(folder: &FolderId, created_at: i64, question: &str) -> FolderAnswer {
    FolderAnswer {
        id: AnswerId::new(),
        folder: folder.clone(),
        created_at,
        question: question.into(),
        provider: "Claude Code".into(),
        model: "sonnet".into(),
        prompt_version: 1,
        body: "Monday [Dec 18 · 0:01](tmee://cite/2)".into(),
        citations: vec![FolderCitation { n: 2, meeting: MeetingId::new(), title: "Release sync".into(), started_at: 1_797_000_000_000, start_ms: 1500, speaker: "Others".into(), text: "Ship Monday.".into() }],
        meetings_read: 2,
        meetings_total: 5,
    }
}

#[test]
fn answers_come_back_in_the_order_they_were_asked() {
    let (_d, l) = lib();
    let (f, other) = (l.create_folder("Atlas").unwrap(), l.inbox());
    // Asked within the same millisecond: the order of saving decides.
    let asked = [answer(&f, 5, "When do we ship?"), answer(&f, 5, "Who owns it?"), answer(&f, 9, "And the tests?")];
    for a in &asked {
        l.save_folder_answer(a).unwrap();
    }
    l.save_folder_answer(&answer(&other, 7, "Elsewhere?")).unwrap();
    assert_eq!(l.folder_answers(&f).unwrap(), asked);
}

#[test]
fn clearing_forgets_the_answers_of_one_folder() {
    let (_d, l) = lib();
    let (f, other) = (l.create_folder("Atlas").unwrap(), l.inbox());
    l.save_folder_answer(&answer(&f, 1, "a")).unwrap();
    l.save_folder_answer(&answer(&f, 2, "b")).unwrap();
    let kept = answer(&other, 3, "c");
    l.save_folder_answer(&kept).unwrap();
    l.clear_folder_answers(&f).unwrap();
    assert!(l.folder_answers(&f).unwrap().is_empty());
    assert_eq!(l.folder_answers(&other).unwrap(), vec![kept]);
}

#[test]
fn answers_are_deleted_with_their_folder_and_outlive_its_meetings() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("tmee.sqlite");
    let l = Library::open(&db, &d.path().join("Library")).unwrap();
    let f = l.create_folder("Atlas").unwrap();
    let m = meeting(&l, &f, 1, MeetingStatus::Ready, 1);
    let mut a = answer(&f, 1, "a");
    a.citations[0].meeting = m.clone();
    l.save_folder_answer(&a).unwrap();
    // What it cites is a copy: the answer reads on without the meeting.
    l.delete_meeting(&m).unwrap();
    assert_eq!(l.folder_answers(&f).unwrap(), vec![a]);
    l.delete_folder(&f).unwrap();
    drop(l);
    let left: i64 = Connection::open(&db).unwrap().query_row("SELECT count(*) FROM folder_answers", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0);
}

#[test]
fn a_library_from_before_folder_answers_gains_them() {
    let d = tempfile::tempdir().unwrap();
    let (db, media) = (d.path().join("tmee.sqlite"), d.path().join("Library"));
    let f = Library::open(&db, &media).unwrap().create_folder("Atlas").unwrap();
    // As version 0.6.0 left it.
    Connection::open(&db).unwrap().execute_batch("DROP TABLE voiceprints; ALTER TABLE previous_transcripts DROP COLUMN voiceprints; DROP TABLE folder_answers; PRAGMA user_version = 6;").unwrap();
    let l = Library::open(&db, &media).unwrap();
    assert!(l.folder_answers(&f).unwrap().is_empty());
    let a = answer(&f, 1, "a");
    l.save_folder_answer(&a).unwrap();
    assert_eq!(Library::open(&db, &media).unwrap().folder_answers(&f).unwrap(), vec![a]);
}

#[test]
fn the_transcribed_meetings_of_a_folder_are_the_saved_ones_with_lines_newest_first() {
    let (_d, l) = lib();
    let f = l.create_folder("Atlas").unwrap();
    let old = meeting(&l, &f, 10, MeetingStatus::Ready, 2);
    let new = meeting(&l, &f, 30, MeetingStatus::Recovered, 1);
    meeting(&l, &f, 20, MeetingStatus::Ready, 0);
    meeting(&l, &f, 40, MeetingStatus::Recording, 3);
    meeting(&l, &f, 50, MeetingStatus::Finalizing, 3);
    meeting(&l, &l.inbox(), 60, MeetingStatus::Ready, 3);
    let ids: Vec<MeetingId> = l.transcribed_meetings(&f).unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(ids, [new, old]);
}
