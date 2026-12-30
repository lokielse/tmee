use tempfile::TempDir;
use tmee_model::{AudioPreset, FolderId, MeetingStatus, TrackKind, VideoTargetKind};
use tmee_store::{Library, Meeting, NewMeeting, TrackRecord};

fn lib() -> (TempDir, Library) {
    let d = tempfile::tempdir().unwrap();
    let l = Library::open(&d.path().join("tmee.sqlite"), &d.path().join("Library")).unwrap();
    (d, l)
}

fn new_meeting(l: &Library, folder: FolderId, title: &str, at: i64) -> Meeting {
    l.create_meeting(NewMeeting {
        folder,
        title: title.into(),
        started_at: at,
        audio_preset: AudioPreset::SystemAndMic,
        video: None,
    })
    .unwrap()
}

#[test]
fn inbox_exists_and_is_first() {
    let (_d, l) = lib();
    l.create_folder("Alpha").unwrap();
    let f = l.list_folders().unwrap();
    assert_eq!(f[0].name, "Inbox");
    assert_eq!(f[0].id, l.inbox());
    assert_eq!(f[1].name, "Alpha");
}

#[test]
fn delete_folder_moves_meetings_to_inbox() {
    let (_d, l) = lib();
    let f = l.create_folder("Work").unwrap();
    let m = new_meeting(&l, f.clone(), "m", 1);
    l.delete_folder(&f).unwrap();
    assert_eq!(l.list_folders().unwrap().len(), 1);
    let got = l.list_meetings(Some(&l.inbox())).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].id, m.id);
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(l.meeting_dir(&m.id).join("meeting.json")).unwrap()).unwrap();
    assert_eq!(json["meeting"]["folder"], l.inbox().to_string());
}

#[test]
fn inbox_cannot_be_deleted_or_renamed() {
    let (_d, l) = lib();
    assert!(l.delete_folder(&l.inbox()).is_err());
    assert!(l.rename_folder(&l.inbox(), "X").is_err());
    assert_eq!(l.list_folders().unwrap()[0].name, "Inbox");
}

#[test]
fn create_meeting_creates_dir_and_json() {
    let (_d, l) = lib();
    let m = l
        .create_meeting(NewMeeting {
            folder: l.inbox(),
            title: "Standup".into(),
            started_at: 1000,
            audio_preset: AudioPreset::MicOnly,
            video: Some(VideoTargetKind::Window),
        })
        .unwrap();
    assert_eq!(m.status, MeetingStatus::Recording);
    assert!(m.has_video);
    let dir = l.meeting_dir(&m.id);
    assert!(dir.is_dir());
    assert!(dir.ends_with(format!("meetings/{}", m.id)));
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("meeting.json")).unwrap()).unwrap();
    assert_eq!(json["meeting"]["status"], "recording");
    assert_eq!(json["meeting"]["audio_preset"], "mic_only", "same spelling as the database");
    assert_eq!(json["meeting"]["title"], "Standup");
    assert!(json["tracks"].as_array().unwrap().is_empty());
}

#[test]
fn tracks_and_mutations_rewrite_json() {
    let (_d, l) = lib();
    let m = new_meeting(&l, l.inbox(), "a", 1);
    l.add_track(
        &m.id,
        TrackRecord { kind: TrackKind::System, file_name: "system.caf".into(), start_offset_ms: 5, sample_rate: 48000, channels: 2 },
    )
    .unwrap();
    l.rename_meeting(&m.id, "b").unwrap();
    l.finish_meeting(&m.id, 5000, 4000).unwrap();
    l.set_status(&m.id, MeetingStatus::Ready).unwrap();
    let t = l.tracks(&m.id).unwrap();
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].kind, TrackKind::System);
    let got = &l.meetings_with_status(MeetingStatus::Ready).unwrap()[0];
    assert_eq!((got.title.as_str(), got.ended_at, got.duration_ms), ("b", Some(5000), Some(4000)));
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(l.meeting_dir(&m.id).join("meeting.json")).unwrap()).unwrap();
    assert_eq!(json["meeting"]["title"], "b");
    assert_eq!(json["tracks"][0]["file_name"], "system.caf");
}

#[test]
fn update_track_file_renames_one_track() {
    let (_d, l) = lib();
    let m = new_meeting(&l, l.inbox(), "a", 1);
    for (kind, f, ch) in [(TrackKind::System, "system.caf", 2), (TrackKind::Mic, "mic.caf", 1)] {
        l.add_track(&m.id, TrackRecord { kind, file_name: f.into(), start_offset_ms: 7, sample_rate: 48000, channels: ch }).unwrap();
    }
    l.update_track_file(&m.id, TrackKind::Mic, "mic.m4a").unwrap();
    let t = l.tracks(&m.id).unwrap();
    assert_eq!((t[0].file_name.as_str(), t[1].file_name.as_str(), t[1].start_offset_ms), ("system.caf", "mic.m4a", 7));
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(l.meeting_dir(&m.id).join("meeting.json")).unwrap()).unwrap();
    assert_eq!(json["tracks"][1]["file_name"], "mic.m4a");
    assert!(matches!(l.update_track_file(&m.id, TrackKind::Screen, "screen.mp4"), Err(tmee_store::Error::NotFound(_))));
}

#[test]
fn remove_track_unregisters_one_track() {
    let (_d, l) = lib();
    let m = new_meeting(&l, l.inbox(), "a", 1);
    l.add_track(&m.id, TrackRecord { kind: TrackKind::Mic, file_name: "mic.caf".into(), start_offset_ms: 0, sample_rate: 48000, channels: 1 }).unwrap();
    l.add_track(&m.id, TrackRecord { kind: TrackKind::Screen, file_name: "screen.mp4".into(), start_offset_ms: 9, sample_rate: 0, channels: 0 }).unwrap();
    l.remove_track(&m.id, TrackKind::Screen).unwrap();
    let kinds: Vec<_> = l.tracks(&m.id).unwrap().into_iter().map(|t| t.kind).collect();
    assert_eq!(kinds, vec![TrackKind::Mic]);
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(l.meeting_dir(&m.id).join("meeting.json")).unwrap()).unwrap();
    assert_eq!(json["tracks"].as_array().unwrap().len(), 1);
    assert!(matches!(l.remove_track(&m.id, TrackKind::Screen), Err(tmee_store::Error::NotFound(_))));
}

#[test]
fn update_track_file_rolls_back_when_json_cannot_be_written() {
    use std::os::unix::fs::PermissionsExt;
    let (_d, l) = lib();
    let m = new_meeting(&l, l.inbox(), "a", 1);
    l.add_track(&m.id, TrackRecord { kind: TrackKind::Mic, file_name: "mic.caf".into(), start_offset_ms: 0, sample_rate: 48000, channels: 1 }).unwrap();
    let dir = l.meeting_dir(&m.id);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap(); // like a full disk
    let r = l.update_track_file(&m.id, TrackKind::Mic, "mic.m4a");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(r.is_err());
    assert_eq!(l.tracks(&m.id).unwrap()[0].file_name, "mic.caf", "database unchanged when meeting.json failed");
}

#[test]
fn delete_meeting_removes_dir_and_rows() {
    let (_d, l) = lib();
    let m = new_meeting(&l, l.inbox(), "a", 1);
    l.add_track(
        &m.id,
        TrackRecord { kind: TrackKind::Mic, file_name: "mic.caf".into(), start_offset_ms: 0, sample_rate: 48000, channels: 1 },
    )
    .unwrap();
    l.delete_meeting(&m.id).unwrap();
    assert!(!l.meeting_dir(&m.id).exists());
    assert!(l.list_meetings(None).unwrap().is_empty());
    assert!(l.tracks(&m.id).unwrap().is_empty());
}

#[test]
fn reopen_preserves_data() {
    let d = tempfile::tempdir().unwrap();
    let (db, root) = (d.path().join("t.sqlite"), d.path().join("Library"));
    let (inbox, f, m) = {
        let l = Library::open(&db, &root).unwrap();
        let f = l.create_folder("Keep").unwrap();
        let m = new_meeting(&l, f.clone(), "x", 7);
        (l.inbox(), f, m)
    };
    let l = Library::open(&db, &root).unwrap();
    assert_eq!(l.inbox(), inbox);
    assert_eq!(l.list_folders().unwrap().len(), 2);
    assert_eq!(l.list_meetings(Some(&f)).unwrap(), vec![m]);
}

#[test]
fn list_meetings_newest_first() {
    let (_d, l) = lib();
    let a = new_meeting(&l, l.inbox(), "old", 100);
    let b = new_meeting(&l, l.inbox(), "new", 200);
    let ids: Vec<_> = l.list_meetings(None).unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(ids, vec![b.id, a.id]);
}

#[test]
fn library_is_clone_send_sync() {
    fn check<T: Clone + Send + Sync>() {}
    check::<Library>();
}

#[test]
fn concurrent_mutations_keep_json_consistent() {
    let (_d, l) = lib();
    let m = new_meeting(&l, l.inbox(), "start", 1);
    let handles: Vec<_> = (0..2)
        .map(|t| {
            let (l, id) = (l.clone(), m.id.clone());
            std::thread::spawn(move || {
                for i in 0..200 {
                    l.rename_meeting(&id, &format!("t{t}-{i}")).unwrap();
                    let s = if i % 2 == 0 { MeetingStatus::Finalizing } else { MeetingStatus::Ready };
                    l.set_status(&id, s).unwrap();
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let db = l.meeting(&m.id).unwrap();
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(l.meeting_dir(&m.id).join("meeting.json")).unwrap()).unwrap();
    let file: Meeting = serde_json::from_value(json["meeting"].clone()).unwrap();
    assert_eq!(file, db);
    assert!(!l.meeting_dir(&m.id).join("meeting.json.tmp").exists());
}

#[test]
fn only_one_inbox_row_allowed() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("t.sqlite");
    Library::open(&db, &d.path().join("L")).unwrap();
    let c = rusqlite::Connection::open(&db).unwrap();
    assert!(c.execute("INSERT INTO folders (id, name, created_at, is_inbox) VALUES ('x','Inbox2',0,1)", []).is_err());
}

#[test]
fn another_folder_for_the_recordings_is_used_by_every_handle_and_nothing_is_made_there() {
    let (d, l) = lib();
    let (other, m) = (l.clone(), new_meeting(&l, l.inbox(), "m", 1));
    assert_eq!(other.media_root(), d.path().join("Library"));
    assert_eq!(other.meeting_dir(&m.id), d.path().join("Library/meetings").join(&m.id.0));

    let new = d.path().join("on a disk");
    l.set_media_root(&new);
    for handle in [&l, &other, &l.clone()] {
        assert_eq!(handle.media_root(), new);
        assert_eq!(handle.meeting_dir(&m.id), new.join("meetings").join(&m.id.0));
    }
    assert!(!new.exists(), "what is put there is the caller's to put");
    // What the database knows does not depend on the folder.
    assert_eq!(other.meeting(&m.id).unwrap().title, "m");
}

#[test]
fn read_only_open_reads_and_refuses_writes() {
    let (d, l) = lib();
    let f = l.create_folder("Work").unwrap();
    new_meeting(&l, f.clone(), "m", 1);
    let ro = Library::open_read_only(&d.path().join("tmee.sqlite"), &d.path().join("Library")).unwrap();
    assert_eq!(ro.inbox(), l.inbox());
    assert_eq!(ro.list_folders().unwrap().len(), 2);
    assert_eq!(ro.list_meetings(Some(&f)).unwrap().len(), 1);
    assert!(ro.create_folder("Nope").is_err());
    assert_eq!(l.list_folders().unwrap().len(), 2);
}

#[test]
fn read_only_open_of_a_missing_library_creates_nothing() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("data/tmee.sqlite");
    assert!(Library::open_read_only(&db, &d.path().join("data/Library")).is_err());
    assert!(!d.path().join("data").exists());
}

#[test]
fn a_folder_keeps_the_language_of_its_meetings() {
    let (_d, l) = lib();
    let f = l.create_folder("Kunden").unwrap();
    assert_eq!(l.folder_language(&f).unwrap(), None);

    l.set_folder_language(&f, Some("de-DE")).unwrap();
    assert_eq!(l.folder_language(&f).unwrap().as_deref(), Some("de-DE"));
    assert_eq!(l.folder_language(&l.inbox()).unwrap(), None, "only that folder");
    // What else the folder knows is saved apart from it.
    l.set_folder_context(&f, &tmee_store::FolderContext { brief: "Atlas".into(), ..Default::default() }).unwrap();
    assert_eq!(l.folder_language(&f).unwrap().as_deref(), Some("de-DE"));
    l.rename_folder(&f, "Clients").unwrap();
    assert_eq!(l.folder_language(&f).unwrap().as_deref(), Some("de-DE"));

    l.set_folder_language(&l.inbox(), Some("fr-FR")).unwrap();
    assert_eq!(l.folder_language(&l.inbox()).unwrap().as_deref(), Some("fr-FR"));

    l.set_folder_language(&f, None).unwrap();
    assert_eq!(l.folder_language(&f).unwrap(), None);
    l.set_folder_language(&l.inbox(), Some("")).unwrap();
    assert_eq!(l.folder_language(&l.inbox()).unwrap(), None, "no language is none");
}

#[test]
fn a_folder_that_is_gone_has_no_language() {
    let (_d, l) = lib();
    let f = l.create_folder("Gone").unwrap();
    l.delete_folder(&f).unwrap();
    assert!(matches!(l.folder_language(&f), Err(tmee_store::Error::NotFound(_))));
    assert!(matches!(l.set_folder_language(&f, Some("de-DE")), Err(tmee_store::Error::NotFound(_))));
}

#[test]
fn a_library_from_before_folder_languages_gains_them() {
    let d = tempfile::tempdir().unwrap();
    let (db, media) = (d.path().join("tmee.sqlite"), d.path().join("Library"));
    let f = Library::open(&db, &media).unwrap().create_folder("Kunden").unwrap();
    // As version 0.4.0 left it.
    rusqlite::Connection::open(&db).unwrap().execute_batch("DROP TABLE voiceprints; ALTER TABLE previous_transcripts DROP COLUMN voiceprints; DROP TABLE folder_answers; ALTER TABLE folders DROP COLUMN meeting_language; PRAGMA user_version = 5;").unwrap();
    let l = Library::open(&db, &media).unwrap();
    assert_eq!(l.folder_language(&f).unwrap(), None);
    l.set_folder_language(&f, Some("de-DE")).unwrap();
    assert_eq!(Library::open(&db, &media).unwrap().folder_language(&f).unwrap().as_deref(), Some("de-DE"));
}
