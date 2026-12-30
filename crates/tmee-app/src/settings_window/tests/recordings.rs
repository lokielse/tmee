//! The folder for the recordings on the General tab: what is asked and told there, and that a
//! move goes through the window from the folder that is picked to the copy that is in use.

use std::fs;
use std::path::{Path, PathBuf};

use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, point, px, size};
use tmee_model::MeetingStatus;
use tmee_store::relocate::{Entry, Plan};

use super::super::Tab;
use super::super::recordings::{away_line, left_line, progress_line, question};
use super::{T, window_at, window_saved};
use crate::ai::test_support::FakeAi;
use crate::library_location::{Left, Stage, any_elsewhere};
use crate::library_window::test_support::meeting;
use crate::settings::Settings;

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let b = cx.debug_bounds(selector).unwrap_or_else(|| panic!("no {selector}"));
    cx.simulate_click(b.center(), Modifiers::default());
    cx.run_until_parked();
}

fn shown(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.run_until_parked();
    cx.debug_bounds(selector).is_some()
}

fn plan(copy: &[u64], there: &[u64], meetings: usize, left_out: usize) -> Plan {
    let entries = |sizes: &[u64]| sizes.iter().map(|bytes| Entry { path: "meetings/m/system.m4a".into(), bytes: *bytes }).collect();
    Plan { from: "/old".into(), to: "/Volumes/Disk/Tmee".into(), folders: Vec::new(), copy: entries(copy), there: entries(there), meetings, left_out }
}

#[test]
fn the_question_says_what_is_copied_and_that_the_originals_stay() {
    let (asked, copies) = question(&plan(&[1_500_000, 500_000], &[], 2, 0));
    assert!(copies);
    assert!(asked.starts_with("Copy 2 recordings (2 MB) to /Volumes/Disk/Tmee?"), "{asked}");
    assert!(asked.contains("compares each copy with its original") && asked.contains("The originals stay where they are until you remove them."), "{asked}");
    assert!(asked.ends_with("The main window closes and no recording starts while that runs."), "{asked}");
    assert!(!asked.contains("already") && !asked.contains("not copied"), "{asked}");

    let (asked, _) = question(&plan(&[700], &[5, 6, 7], 1, 2));
    assert!(asked.starts_with("Copy 1 recording (1 KB) to /Volumes/Disk/Tmee?"), "{asked}");
    assert!(asked.contains("3 files are there already; they are compared and not copied again."), "{asked}");
    assert!(asked.ends_with("2 items that are neither files nor folders are not copied."), "{asked}");

    // Nothing to copy: the folder is only taken into use.
    let (asked, copies) = question(&plan(&[], &[5, 6], 2, 0));
    assert!(!copies);
    assert!(asked.starts_with("/Volumes/Disk/Tmee has these recordings already.") && asked.contains("compares them") && asked.contains("stay where they are"), "{asked}");
    assert_eq!(question(&plan(&[], &[], 0, 0)), ("There are no recordings to copy. New ones go to /Volumes/Disk/Tmee.".to_owned(), false));
}

#[test]
fn how_far_a_move_is_is_told_in_what_the_user_counts() {
    assert_eq!(progress_line(false, 5_000_000, 20_000_000), "Copying: 5 MB of 20 MB");
    assert_eq!(progress_line(true, 5_000_000, 20_000_000), "Comparing the copies with the originals: 5 MB of 20 MB");
    assert_eq!(progress_line(false, 30_000_000, 20_000_000), "Copying: 20 MB of 20 MB", "never more than all of it");
}

#[test]
fn only_a_second_copy_is_ever_called_one_to_remove() {
    let folder = Path::new("/Volumes/Disk/Tmee");
    let left = left_line(folder, Left::There).unwrap();
    assert!(left.contains("also still in /Volumes/Disk/Tmee") && left.contains("Remove that folder yourself"), "{left}");
    assert_eq!((left_line(folder, Left::Away), left_line(folder, Left::Nothing)), (None, None));

    // The folder Tmee went on without has the only copy of what is in it.
    let away = away_line(folder, Left::Away).unwrap();
    assert!(away.contains("/Volumes/Disk/Tmee, which Tmee can't find now") && away.contains("Connect its disk"), "{away}");
    let back = away_line(folder, Left::There).unwrap();
    assert!(back.contains("Earlier recordings are in /Volumes/Disk/Tmee.") && back.contains("Choose that folder again"), "{back}");
    for told in [&away, &back] {
        assert!(!told.contains("Remove") && !told.contains("no longer need"), "{told}");
    }
    assert_eq!(away_line(folder, Left::Nothing), None);
}

fn stage(t: &T, cx: &mut VisualTestContext) -> Stage {
    t.deps.mover.read_with(cx, |m, _| m.stage().clone())
}

/// Presses Change… and answers the system's question with `folder`.
fn pick_folder(folder: Option<&Path>, cx: &mut VisualTestContext) {
    assert!(!cx.did_prompt_for_paths());
    click("change-recordings", cx);
    assert!(cx.did_prompt_for_paths(), "the system asks for the folder");
    let folder = folder.map(Path::to_owned);
    cx.simulate_path_prompt_response(move |asked| {
        assert!(asked.directories && !asked.files && !asked.multiple, "a folder, and one");
        folder.map(|f| vec![f])
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn the_recordings_are_moved_from_the_general_tab(cx: &mut TestAppContext) {
    let (t, _view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    let lib = t.deps.state.read_with(cx, |s, _| s.library().clone());
    meeting(&lib, MeetingStatus::Ready);
    let dir = t.dir.path().canonicalize().unwrap();
    let (old, picked) = (dir.join("Library"), dir.join("disk"));
    fs::create_dir(&picked).unwrap();
    assert!(shown("change-recordings", cx));
    assert!(!shown("default-recordings", cx), "they are in the folder a new user has");
    assert!(!shown("move-stage", cx) && !shown("recordings-left", cx) && !shown("recordings-away", cx));

    // The question for the folder is put away: nothing is asked.
    pick_folder(None, cx);
    assert!(matches!(stage(&t, cx), Stage::Idle));
    assert!(!shown("move-stage", cx));

    // A folder: what would happen is said, and nothing happens before the word.
    pick_folder(Some(&picked), cx);
    assert!(matches!(stage(&t, cx), Stage::Ready(plan) if plan.to == picked.join("Tmee")), "{:?}", stage(&t, cx));
    assert!(shown("move-stage", cx) && shown("move-confirm", cx) && shown("move-cancel", cx));
    assert!(!shown("change-recordings", cx) && !shown("move-ok", cx), "one move at a time");
    assert!(fs::read_dir(&picked).unwrap().next().is_none());
    click("move-cancel", cx);
    assert!(matches!(stage(&t, cx), Stage::Idle));
    assert!(!shown("move-stage", cx) && shown("change-recordings", cx));

    pick_folder(Some(&picked), cx);
    click("move-confirm", cx);
    assert!(matches!(stage(&t, cx), Stage::Moved { to, .. } if to == picked.join("Tmee")), "{:?}", stage(&t, cx));
    assert_eq!(lib.media_root(), picked.join("Tmee"));
    assert!(shown("move-ok", cx) && !shown("move-confirm", cx) && !shown("move-cancel", cx));
    assert!(!shown("change-recordings", cx) && !shown("default-recordings", cx), "no other move while this one is told about");
    assert!(shown("recordings-left", cx), "the originals are told about");
    click("move-ok", cx);
    assert!(!shown("move-stage", cx) && shown("change-recordings", cx));
    assert!(shown("default-recordings", cx), "a folder was chosen: there is a way back");
    assert!(shown("recordings-left", cx) && !shown("recordings-away", cx));

    // Back.
    click("default-recordings", cx);
    assert!(matches!(stage(&t, cx), Stage::Ready(plan) if plan.to == old), "{:?}", stage(&t, cx));
    click("move-confirm", cx);
    assert!(matches!(stage(&t, cx), Stage::Moved { to, .. } if to == old), "{:?}", stage(&t, cx));
    click("move-ok", cx);
    assert!(!shown("default-recordings", cx) && shown("recordings-left", cx));
    assert_eq!(Settings::load(&t.dir.path().join("settings.json")).media_left_at, Some(picked.join("Tmee")));
}

/// The question is below the setting, at the end of a list that is longer than a low window.
#[gpui_kit::test]
fn what_is_asked_about_a_move_comes_into_view(cx: &mut TestAppContext) {
    let (t, view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    let picked = t.dir.path().canonicalize().unwrap().join("disk");
    fs::create_dir(&picked).unwrap();
    // As low as the button for the folder needs it, and no higher.
    cx.simulate_resize(size(px(560.0), px(2000.0)));
    cx.run_until_parked();
    let change = cx.debug_bounds("change-recordings").unwrap();
    cx.simulate_resize(size(px(560.0), change.bottom() + px(4.0)));
    cx.run_until_parked();
    let list = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| (v.scroll.bounds(), v.scroll.offset().y));
    assert_eq!(list(cx).1, px(0.0));
    pick_folder(Some(&picked), cx);
    let (seen, at) = list(cx);
    let confirm = cx.debug_bounds("move-confirm").unwrap();
    assert!(confirm.bottom() <= seen.bottom() && confirm.top() >= seen.top(), "{confirm:?} in {seen:?}");
    assert!(at < px(0.0));

    // Once: the user may scroll away from it.
    view.update(cx, |v, cx| {
        v.scroll.set_offset(point(px(0.0), px(0.0)));
        cx.notify();
    });
    t.deps.mover.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert_eq!(list(cx).1, px(0.0));
}

#[gpui_kit::test]
fn a_move_that_is_refused_says_why_until_it_is_put_away(cx: &mut TestAppContext) {
    let (t, _view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    let old = t.dir.path().canonicalize().unwrap().join("Library");
    pick_folder(Some(&old.join("meetings")), cx);
    assert!(matches!(stage(&t, cx), Stage::Stopped(_)), "{:?}", stage(&t, cx));
    assert!(shown("move-stage", cx) && shown("move-ok", cx) && !shown("move-confirm", cx) && !shown("change-recordings", cx));
    click("move-ok", cx);
    assert!(matches!(stage(&t, cx), Stage::Idle));
    assert!(!shown("move-stage", cx) && shown("change-recordings", cx));
}

/// The settings a test finds: a folder Tmee went on without, and one a move left.
fn remembered(away: &'static str, left: &'static str) -> impl Fn(&Path) -> Settings {
    move |dir| {
        let at = |name: &str| (!name.is_empty()).then(|| dir.join(name));
        Settings { media_away_at: at(away), media_left_at: at(left), ..Settings::default() }
    }
}

fn with_meeting(dir: &Path, name: &str) -> PathBuf {
    let folder = dir.join(name);
    fs::create_dir_all(folder.join("meetings/m1")).unwrap();
    folder
}

#[gpui_kit::test]
fn a_folder_tmee_went_on_without_is_told_about_while_it_is_away_and_when_it_is_back(cx: &mut TestAppContext) {
    let (t, view, cx) = window_saved(cx, FakeAi::default(), Tab::General, Some(&remembered("disk/Tmee", "")));
    assert!(shown("recordings-away", cx), "away: where the earlier recordings are");
    assert!(!shown("recordings-left", cx));
    with_meeting(t.dir.path(), "disk/Tmee");
    view.update(cx, |_, cx| cx.notify());
    assert!(shown("recordings-away", cx), "back: how to have them again");
    // Nothing of Tmee is in it any more: nothing to tell.
    fs::remove_dir_all(t.dir.path().join("disk/Tmee/meetings")).unwrap();
    view.update(cx, |_, cx| cx.notify());
    assert!(!shown("recordings-away", cx));
}

#[gpui_kit::test]
fn a_second_copy_is_told_about_only_while_it_is_there_and_never_for_the_folder_in_use(cx: &mut TestAppContext) {
    let (t, view, cx) = window_saved(cx, FakeAi::default(), Tab::General, Some(&remembered("", "before")));
    assert!(!shown("recordings-left", cx), "its disk is away: nothing to remove");
    with_meeting(t.dir.path(), "before");
    view.update(cx, |_, cx| cx.notify());
    assert!(shown("recordings-left", cx) && !shown("recordings-away", cx));
}

#[gpui_kit::test]
fn the_folder_in_use_is_never_called_a_copy_to_remove(cx: &mut TestAppContext) {
    // Settings that say so, written by hand or by an older state of things.
    let (t, view, cx) = window_saved(cx, FakeAi::default(), Tab::General, Some(&remembered("Library", "Library")));
    with_meeting(t.dir.path(), "Library");
    view.update(cx, |_, cx| cx.notify());
    assert!(shown("change-recordings", cx));
    assert!(!shown("recordings-left", cx) && !shown("recordings-away", cx));
}

#[gpui_kit::test]
fn settings_that_were_lost_are_told_about_until_the_folder_is_chosen_again(cx: &mut TestAppContext) {
    let lost = |_: &Path| Settings { media_unknown: true, ..Settings::default() };
    let (t, _view, cx) = window_saved(cx, FakeAi::default(), Tab::General, Some(&lost));
    let lib = t.deps.state.read_with(cx, |s, _| s.library().clone());
    let id = meeting(&lib, MeetingStatus::Ready);
    assert!(!any_elsewhere(&lib));
    // Its files are in the folder that was forgotten.
    let forgotten = t.dir.path().canonicalize().unwrap().join("disk/Tmee");
    fs::create_dir_all(forgotten.join("meetings")).unwrap();
    fs::rename(lib.meeting_dir(&id), forgotten.join("meetings").join(&id.0)).unwrap();
    assert!(any_elsewhere(&lib));
    assert!(shown("recordings-unknown", cx));
    pick_folder(Some(&forgotten), cx);
    click("move-confirm", cx);
    assert!(!shown("recordings-unknown", cx) && !any_elsewhere(&lib));
    assert!(!Settings::load(&t.dir.path().join("settings.json")).media_unknown);
}
