use tmee_app::library_window::{LibraryModel, MeetingRow, Route, duration_label, route_for_row, started_at_label_at_offset};
use tmee_model::{AudioPreset, MeetingId, MeetingStatus, VideoTargetKind};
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
    assert_eq!(model.folder_of(&m.id), Some(&nova));
    assert_eq!(model.folder_of(&MeetingId("missing".into())), None);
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

fn meeting_row(id: &str, status: MeetingStatus) -> MeetingRow {
    MeetingRow {
        id: MeetingId(id.into()),
        title: id.into(),
        started_at_label: "Dec 18, 10:02".into(),
        duration_label: "—".into(),
        status,
        has_video: false,
    }
}

#[test]
fn recording_row_routes_to_live() {
    let rec = meeting_row("rec", MeetingStatus::Recording);
    assert_eq!(route_for_row(&rec, Some(&rec.id)), Route::Live);
}

#[test]
fn other_rows_route_to_meeting() {
    let rec = MeetingId("rec".into());
    let done = meeting_row("done", MeetingStatus::Ready);
    assert_eq!(route_for_row(&done, Some(&rec)), Route::Meeting(done.id.clone()));
    assert_eq!(route_for_row(&done, None), Route::Meeting(done.id.clone()));
    // Still marked recording in the store, but not the current recording (e.g. it just stopped).
    let stale = meeting_row("stale", MeetingStatus::Recording);
    assert_eq!(route_for_row(&stale, Some(&rec)), Route::Meeting(stale.id.clone()));
    assert_eq!(route_for_row(&stale, None), Route::Meeting(stale.id.clone()));
}

#[test]
fn routes_settle_when_the_library_or_the_recording_changes() {
    let dir = tempfile::tempdir().unwrap();
    let lib = library(&dir);
    let inbox = lib.inbox();
    let nova = lib.create_folder("Nova").unwrap();
    let m = lib
        .create_meeting(NewMeeting {
            folder: nova.clone(),
            title: "Sync".into(),
            started_at: 1_766_052_120_000,
            audio_preset: AudioPreset::MicOnly,
            video: None,
        })
        .unwrap()
        .id;
    let model = LibraryModel::load(&lib).unwrap();
    let page = (Route::Meeting(m.clone()), nova.clone());

    // Live stays while recording, then goes on to the meeting that ended (or back to the folder).
    assert_eq!(model.settle(Route::Live, &inbox, &inbox, true, None), (Route::Live, inbox.clone()));
    assert_eq!(model.settle(Route::Live, &inbox, &inbox, false, Some(&m)), page);
    assert_eq!(model.settle(Route::Live, &nova, &inbox, false, None), (Route::Folder(nova.clone()), nova.clone()));
    // Other routes stay when a recording ends; a meeting makes its folder current.
    let other = MeetingId("other".into());
    assert_eq!(model.settle(Route::Folder(nova.clone()), &inbox, &inbox, false, Some(&m)), (Route::Folder(nova.clone()), nova.clone()));
    assert_eq!(model.settle(Route::Meeting(m.clone()), &inbox, &inbox, false, Some(&other)), page);

    // A deleted meeting falls back to the current folder.
    lib.finish_meeting(&m, 1_766_052_180_000, 60_000).unwrap();
    lib.delete_meeting(&m).unwrap();
    let model = LibraryModel::load(&lib).unwrap();
    assert_eq!(model.settle(Route::Meeting(m), &nova, &inbox, false, None), (Route::Folder(nova.clone()), nova.clone()));
    // A deleted folder falls back to the Inbox.
    lib.delete_folder(&nova).unwrap();
    let model = LibraryModel::load(&lib).unwrap();
    assert_eq!(model.settle(Route::Folder(nova.clone()), &nova, &inbox, false, None), (Route::Folder(inbox.clone()), inbox.clone()));
    assert_eq!(model.settle(Route::Live, &nova, &inbox, true, None), (Route::Live, inbox));
}
