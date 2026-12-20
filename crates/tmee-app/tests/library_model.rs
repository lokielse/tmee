use tmee_app::library_window::{LibraryModel, duration_label, started_at_label_at_offset};
use tmee_model::{AudioPreset, MeetingStatus, VideoTargetKind};
use tmee_store::{Library, NewMeeting};

fn library(dir: &tempfile::TempDir) -> Library {
    Library::open(&dir.path().join("tmee.sqlite"), &dir.path().join("Library")).unwrap()
}

#[test]
fn durations_format() {
    assert_eq!(duration_label(Some(59_000)), "1 min");
    assert_eq!(duration_label(Some(2_940_000)), "49 min");
    assert_eq!(duration_label(Some(3_900_000)), "1 h 05 min");
    assert_eq!(duration_label(None), "—");
    // Nearest minute: 59 min 29 s stays 59, 59 min 30 s becomes an hour.
    assert_eq!(duration_label(Some(3_569_000)), "59 min");
    assert_eq!(duration_label(Some(3_570_000)), "1 h 00 min");
    assert_eq!(duration_label(Some(0)), "1 min");
}

#[test]
fn started_at_formats_in_the_given_offset() {
    // 2025-12-18 10:02:00 UTC.
    let t = 1_766_052_120_000;
    assert_eq!(started_at_label_at_offset(t, 0), "Dec 18, 10:02");
    assert_eq!(started_at_label_at_offset(t, 8 * 3600), "Dec 18, 18:02");
    assert_eq!(started_at_label_at_offset(t, -11 * 3600), "Dec 17, 23:02");
    // Leap day and year boundary.
    assert_eq!(started_at_label_at_offset(1_709_164_800_000, 0), "Feb 29, 00:00");
    assert_eq!(started_at_label_at_offset(1_767_225_599_000, 0), "Dec 31, 23:59");
}

#[test]
fn is_empty_until_a_meeting_exists() {
    let dir = tempfile::tempdir().unwrap();
    let lib = library(&dir);
    lib.create_folder("Atlas").unwrap();
    assert!(LibraryModel::load(&lib).unwrap().is_empty());
    lib.create_meeting(NewMeeting {
        folder: lib.inbox(),
        title: "First".into(),
        started_at: 1_766_052_120_000,
        audio_preset: AudioPreset::MicOnly,
        video: None,
    })
    .unwrap();
    assert!(!LibraryModel::load(&lib).unwrap().is_empty());
}

#[test]
fn sections_inbox_first_then_alpha() {
    let dir = tempfile::tempdir().unwrap();
    let lib = library(&dir);
    let nova = lib.create_folder("Nova").unwrap();
    lib.create_folder("atlas").unwrap();
    lib.create_folder("Beta").unwrap();
    let m = lib
        .create_meeting(NewMeeting {
            folder: nova.clone(),
            title: "Dec 18 Sync".into(),
            started_at: 1_766_052_120_000,
            audio_preset: AudioPreset::SystemAndMic,
            video: Some(VideoTargetKind::Display),
        })
        .unwrap();
    lib.finish_meeting(&m.id, 1_766_055_000_000, 2_880_000).unwrap();

    let model = LibraryModel::load(&lib).unwrap();
    let names: Vec<&str> = model.sections().iter().map(|s| s.folder.name.as_str()).collect();
    assert_eq!(names, ["Inbox", "atlas", "Beta", "Nova"]);
    assert_eq!(model.sections()[0].folder.id, lib.inbox());

    let nova_section = model.sections().iter().find(|s| s.folder.id == nova).unwrap();
    assert_eq!(nova_section.meetings.len(), 1);
    let row = &nova_section.meetings[0];
    assert_eq!(row.id, m.id);
    assert_eq!(row.title, "Dec 18 Sync");
    assert_eq!(row.duration_label, "48 min");
    assert!(row.has_video);
    assert!(!row.started_at_label.is_empty());
    assert!(model.sections()[0].meetings.is_empty());
}

#[test]
fn recovered_status_passes_through() {
    let dir = tempfile::tempdir().unwrap();
    let lib = library(&dir);
    let m = lib
        .create_meeting(NewMeeting {
            folder: lib.inbox(),
            title: "Interrupted".into(),
            started_at: 1_766_052_120_000,
            audio_preset: AudioPreset::MicOnly,
            video: None,
        })
        .unwrap();
    lib.set_status(&m.id, MeetingStatus::Recovered).unwrap();

    let model = LibraryModel::load(&lib).unwrap();
    let row = &model.sections()[0].meetings[0];
    assert_eq!(row.status, MeetingStatus::Recovered);
    assert!(!row.has_video);
}
