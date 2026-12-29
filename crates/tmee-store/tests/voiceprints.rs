//! What speakers sound like: kept with the transcript they belong to.

use rusqlite::Connection;
use tmee_model::live::{Segment, SegmentId, Speaker};
use tmee_model::{AudioPreset, MeetingId, TrackKind};
use tmee_store::{Library, NewMeeting, Voiceprint};

fn lib() -> (tempfile::TempDir, Library) {
    let d = tempfile::tempdir().unwrap();
    let l = Library::open(&d.path().join("tmee.sqlite"), &d.path().join("Library")).unwrap();
    (d, l)
}

fn meeting(l: &Library, started_at: i64) -> MeetingId {
    l.create_meeting(NewMeeting { folder: l.inbox(), title: "Sync".into(), started_at, audio_preset: AudioPreset::SystemAndMic, video: None }).unwrap().id
}

/// A line of each of `clusters`, a second apart, named "Speaker n".
fn lines(m: &MeetingId, clusters: &[i64]) -> Vec<Segment> {
    clusters
        .iter()
        .enumerate()
        .map(|(i, &cluster)| Segment {
            speaker: Some(Speaker { cluster, name: format!("Speaker {cluster}") }),
            id: SegmentId::new(),
            meeting: m.clone(),
            track: TrackKind::System,
            start_ms: i as i64 * 1000,
            end_ms: i as i64 * 1000 + 900,
            text: format!("line {i}"),
            translation: None,
        })
        .collect()
}

fn print(cluster: i64, first: f32) -> Voiceprint {
    Voiceprint { cluster, name: None, model: "voices-1".into(), embedding: vec![first, 0.5, -0.25] }
}

/// A meeting whose speakers were told apart: `clusters`, each with a voiceprint.
fn told_apart(l: &Library, started_at: i64, clusters: &[i64]) -> MeetingId {
    let m = meeting(l, started_at);
    let prints: Vec<_> = clusters.iter().map(|&c| print(c, c as f32)).collect();
    l.save_speakers(&m, &[], &lines(&m, clusters), &prints).unwrap();
    m
}

fn names(l: &Library, m: &MeetingId) -> Vec<(i64, Option<String>, f32)> {
    l.voiceprints(m).unwrap().into_iter().map(|p| (p.cluster, p.name, p.embedding[0])).collect()
}

#[test]
fn voices_are_kept_by_speaker_and_named_with_them() {
    let (_d, l) = lib();
    let a = told_apart(&l, 1000, &[2, 1]);
    let b = told_apart(&l, 900, &[2]);
    assert_eq!(l.voiceprints(&a).unwrap(), [print(1, 1.0), print(2, 2.0)], "by their number, as they were given");
    assert!(l.known_voices(&meeting(&l, 0)).unwrap().is_empty(), "nobody was named yet");

    l.rename_speaker(&a, 2, " Priya ").unwrap();
    assert_eq!(names(&l, &a), [(1, None, 1.0), (2, Some("Priya".into()), 2.0)]);
    assert_eq!(names(&l, &b), [(2, None, 2.0)], "the second speaker of another meeting is somebody else");
    let other = meeting(&l, 0);
    let known = l.known_voices(&other).unwrap();
    assert_eq!(known.iter().map(|k| (k.name.as_str(), k.model.as_str(), k.embedding.as_slice())).collect::<Vec<_>>(), [("Priya", "voices-1", [2.0, 0.5, -0.25].as_slice())]);
    assert!(l.known_voices(&a).unwrap().is_empty(), "a meeting's own speakers are not what it is compared with");

    // A name that is refused names nobody.
    assert!(l.rename_speaker(&a, 1, " ").is_err());
    assert_eq!(names(&l, &a)[0], (1, None, 1.0));
}

#[test]
fn the_voices_of_the_newest_meetings_come_first() {
    let (_d, l) = lib();
    let old = told_apart(&l, 1000, &[1]);
    let new = told_apart(&l, 2000, &[1, 2]);
    l.rename_speaker(&old, 1, "Jane").unwrap();
    l.rename_speaker(&new, 2, "Priya").unwrap();
    l.rename_speaker(&new, 1, "Jane").unwrap();
    let known = l.known_voices(&meeting(&l, 0)).unwrap();
    assert_eq!(known.iter().map(|k| (k.name.as_str(), k.embedding[0])).collect::<Vec<_>>(), [("Jane", 1.0), ("Priya", 2.0), ("Jane", 1.0)]);
    assert_eq!(l.known_voices(&new).unwrap().len(), 1);
}

#[test]
fn a_review_that_keeps_the_speakers_keeps_their_voices() {
    let (_d, l) = lib();
    let m = told_apart(&l, 1000, &[1, 2]);
    l.rename_speaker(&m, 1, "Jane").unwrap();
    let before = l.segments(&m).unwrap();
    // Written again from the audio: nobody is heard as speaker 2 any more.
    let mut after = lines(&m, &[1]);
    after[0].speaker = before[0].speaker.clone();
    l.save_review(&m, &before, &after).unwrap();
    assert_eq!(names(&l, &m), [(1, Some("Jane".into()), 1.0)], "a speaker without a line has no voice here");

    l.restore_previous(&m).unwrap();
    assert_eq!(l.segments(&m).unwrap(), before);
    assert_eq!(names(&l, &m), [(1, Some("Jane".into()), 1.0), (2, None, 2.0)], "back with the transcript they belong to");
}

#[test]
fn telling_the_speakers_apart_again_replaces_their_voices_until_it_is_undone() {
    let (_d, l) = lib();
    let m = told_apart(&l, 1000, &[1, 2]);
    l.rename_speaker(&m, 1, "Jane").unwrap();
    let first = l.segments(&m).unwrap();
    // This time the other one spoke first, so the numbers are the other way round.
    let second = lines(&m, &[1, 2]);
    l.save_speakers(&m, &first, &second, &[print(1, 20.0), print(2, 10.0)]).unwrap();
    assert_eq!(names(&l, &m), [(1, None, 20.0), (2, None, 10.0)]);
    assert!(l.known_voices(&meeting(&l, 0)).unwrap().is_empty(), "Jane's name went with the speakers it was given to");

    l.restore_previous(&m).unwrap();
    assert_eq!(l.segments(&m).unwrap(), first);
    assert_eq!(names(&l, &m), [(1, Some("Jane".into()), 1.0), (2, None, 2.0)]);
    l.restore_previous(&m).unwrap();
    assert_eq!(l.segments(&m).unwrap(), second);
    assert_eq!(names(&l, &m), [(1, None, 20.0), (2, None, 10.0)]);
}

#[test]
fn a_new_transcript_without_speakers_forgets_their_voices() {
    let (_d, l) = lib();
    let m = told_apart(&l, 1000, &[1, 2]);
    l.rename_speaker(&m, 1, "Jane").unwrap();
    let mut plain = lines(&m, &[1]);
    plain[0].speaker = None;
    l.replace_segments(&m, &plain).unwrap();
    assert!(l.voiceprints(&m).unwrap().is_empty());
    assert!(l.known_voices(&meeting(&l, 0)).unwrap().is_empty());
}

#[test]
fn a_voice_without_a_speaker_is_not_kept() {
    let (_d, l) = lib();
    let m = meeting(&l, 1000);
    l.save_speakers(&m, &[], &lines(&m, &[1]), &[print(1, 1.0), print(7, 7.0)]).unwrap();
    assert_eq!(names(&l, &m), [(1, None, 1.0)]);
}

#[test]
fn voices_go_with_their_meeting() {
    let (d, l) = lib();
    let m = told_apart(&l, 1000, &[1]);
    l.rename_speaker(&m, 1, "Jane").unwrap();
    l.delete_meeting(&m).unwrap();
    assert!(l.known_voices(&meeting(&l, 0)).unwrap().is_empty());
    let c = Connection::open(d.path().join("tmee.sqlite")).unwrap();
    assert_eq!(c.query_row("SELECT COUNT(*) FROM voiceprints", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[test]
fn a_library_from_before_voices_gains_them_and_restores_what_it_kept() {
    let d = tempfile::tempdir().unwrap();
    let (db, media) = (d.path().join("tmee.sqlite"), d.path().join("Library"));
    let (m, first) = {
        let l = Library::open(&db, &media).unwrap();
        let m = meeting(&l, 1000);
        let first = lines(&m, &[1]);
        l.save_speakers(&m, &[], &first, &[]).unwrap();
        l.save_review(&m, &first, &lines(&m, &[1, 2])).unwrap();
        (m, first)
    };
    // As the version before left it: a kept transcript, and nothing about voices.
    Connection::open(&db).unwrap().execute_batch("DROP TABLE voiceprints; ALTER TABLE previous_transcripts DROP COLUMN voiceprints; PRAGMA user_version = 7;").unwrap();
    let l = Library::open(&db, &media).unwrap();
    assert!(l.voiceprints(&m).unwrap().is_empty());
    // The transcript that the earlier version kept comes back, without voices.
    l.restore_previous(&m).unwrap();
    assert_eq!(l.segments(&m).unwrap(), first);
    assert!(l.voiceprints(&m).unwrap().is_empty());

    // From now on voices are kept with their transcript and put back with it.
    l.save_speakers(&m, &first, &lines(&m, &[1, 2]), &[print(1, 1.0), print(2, 2.0)]).unwrap();
    assert_eq!(l.voiceprints(&m).unwrap().len(), 2);
    l.restore_previous(&m).unwrap();
    assert!(l.voiceprints(&m).unwrap().is_empty());
    l.restore_previous(&m).unwrap();
    assert_eq!(l.voiceprints(&m).unwrap().len(), 2);
}
